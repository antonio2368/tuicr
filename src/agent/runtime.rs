//! The registered instance: the name, the registry file, the socket server
//! and the snapshot that the main loop publishes.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};

use super::place::{self, Identity};
use super::registry::{self, RegistryEntry};
use super::server::{self, Context, ServerHandle, Snapshot};
use crate::app::App;

/// What the panic hook removes: `(base, pid, name)`.
static PANIC_CLEANUP: Mutex<Option<(PathBuf, u32, String)>> = Mutex::new(None);

/// Remove the socket, the registry file and the name of this process. For
/// the panic hook, which runs before the stack (and the [`Agent`]) unwinds.
pub fn cleanup_after_panic() {
    let Ok(mut guard) = PANIC_CLEANUP.try_lock() else {
        return;
    };
    if let Some((base, pid, name)) = guard.take() {
        remove_files(&base, pid, &name);
    }
}

fn remove_files(base: &Path, pid: u32, name: &str) {
    registry::remove_instance_files(base, pid);
    registry::release_name(base, name, pid);
}

/// The session fields that `App::session_slug` is made of.
type SlugKey = (
    Option<crate::forge::traits::PrSessionKey>,
    PathBuf,
    Option<String>,
    String,
    crate::model::SessionDiffSource,
    Option<Vec<String>>,
);

/// `App::session_slug`, computed again only when its session fields change:
/// it opens the repository (a libgit2 discover) to find the remote, and
/// [`Agent::publish`] runs after each redraw.
#[derive(Default)]
struct SlugCache(Option<(SlugKey, String)>);

impl SlugCache {
    fn get(&mut self, app: &App) -> String {
        let s = &app.session;
        let key = (
            s.pr_session_key.clone(),
            s.repo_path.clone(),
            s.branch_name.clone(),
            s.base_commit.clone(),
            s.diff_source,
            s.commit_range.clone(),
        );
        if let Some((cached, slug)) = &self.0
            && *cached == key
        {
            return slug.clone();
        }
        let slug = app.session_slug().unwrap_or_default();
        self.0 = Some((key, slug.clone()));
        slug
    }
}

struct Runtime {
    base: PathBuf,
    pid: u32,
    name: String,
    cwd: PathBuf,
    started: String,
    snapshot: Arc<Mutex<Snapshot>>,
    driver_rx: Receiver<u32>,
    server: ServerHandle,
    /// The identity in the registry file now.
    written: Identity,
    slug: SlugCache,
}

impl Runtime {
    fn registry_entry(&self, identity: &Identity) -> RegistryEntry {
        RegistryEntry {
            pid: self.pid,
            name: self.name.clone(),
            cwd: identity.cwd.clone(),
            repo_root: identity.repo_root.clone(),
            target: identity.target.clone(),
            slug: identity.slug.clone(),
            started: self.started.clone(),
        }
    }
}

fn build_snapshot(app: &App, identity: Identity) -> Snapshot {
    let place = place::place(app);
    let mode = place::mode_name(app);
    let text = place::readable_text(&identity, place.as_ref(), mode);
    Snapshot {
        identity,
        mode: mode.to_string(),
        place,
        text,
    }
}

/// The registered tuicr instance of the interactive TUI. Dropping it
/// removes the socket, the registry file and the name.
pub struct Agent {
    runtime: Option<Runtime>,
}

impl Agent {
    /// An instance that does nothing (registration failed or is off).
    pub fn disabled() -> Agent {
        Agent { runtime: None }
    }

    /// Register in the tuicr base directory and serve the socket.
    pub fn start(app: &mut App) -> Result<Agent, String> {
        let base = registry::base_dir().ok_or("no $XDG_RUNTIME_DIR and no $HOME")?;
        Self::start_in(app, &base, registry::bridge_dir())
    }

    /// [`Agent::start`] with explicit directories.
    pub fn start_in(
        app: &mut App,
        base: &Path,
        bridge_dir: Option<PathBuf>,
    ) -> Result<Agent, String> {
        let pid = std::process::id();
        registry::ensure_private_dir(base).map_err(|e| format!("{}: {e}", base.display()))?;
        registry::remove_stale_instances(base);

        // The socket first: while it listens, the other instances see that
        // our name (claimed next) is in use.
        let cwd = std::env::current_dir().unwrap_or_default();
        let mut slug = SlugCache::default();
        let snapshot = Arc::new(Mutex::new(build_snapshot(
            app,
            Identity::new(app, "", pid, &cwd, slug.get(app)),
        )));
        let (driver_tx, driver_rx) = mpsc::channel();
        let socket = registry::socket_path(base, pid);
        let mut server = server::spawn(
            &socket,
            Context {
                snapshot: Arc::clone(&snapshot),
                bridge_dir,
                driver_tx,
            },
        )
        .map_err(|e| format!("{}: {e}", socket.display()))?;
        let name = match registry::claim_name(base, pid, registry::random_start()) {
            Ok(name) => name,
            Err(e) => {
                server.stop();
                return Err(format!("cannot claim a tuicr ID: {e}"));
            }
        };
        let identity = Identity::new(app, &name, pid, &cwd, slug.get(app));
        *snapshot.lock().unwrap_or_else(|e| e.into_inner()) = build_snapshot(app, identity.clone());
        let runtime = Runtime {
            base: base.to_path_buf(),
            pid,
            name: name.clone(),
            cwd,
            started: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            snapshot,
            driver_rx,
            server,
            written: identity.clone(),
            slug,
        };
        if let Err(e) = registry::write_registry(base, &runtime.registry_entry(&identity)) {
            drop(runtime.server);
            remove_files(base, pid, &name);
            return Err(format!("cannot write the registry: {e}"));
        }
        if let Ok(mut guard) = PANIC_CLEANUP.lock() {
            *guard = Some((base.to_path_buf(), pid, name.clone()));
        }
        app.agent.name = Some(name);
        Ok(Agent {
            runtime: Some(runtime),
        })
    }

    /// Take the driver pids that the server got. Returns true when the
    /// driver changed.
    pub fn poll(&mut self, app: &mut App) -> bool {
        let Some(runtime) = &self.runtime else {
            return false;
        };
        let mut changed = false;
        while let Ok(pid) = runtime.driver_rx.try_recv() {
            changed |= app.agent.set_driver(pid);
        }
        changed
    }

    /// Publish the snapshot for the server, and rewrite the registry file
    /// when the target, the slug or the checkout changed.
    pub fn publish(&mut self, app: &App) {
        let Some(runtime) = &mut self.runtime else {
            return;
        };
        let slug = runtime.slug.get(app);
        let identity = Identity::new(app, &runtime.name, runtime.pid, &runtime.cwd, slug);
        if identity != runtime.written {
            let entry = runtime.registry_entry(&identity);
            if registry::write_registry(&runtime.base, &entry).is_ok() {
                runtime.written = identity.clone();
            }
        }
        let snapshot = build_snapshot(app, identity);
        *runtime.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = snapshot;
    }

    /// Stop the server and remove the socket, the registry file and the name.
    pub fn shutdown(&mut self) {
        let Some(mut runtime) = self.runtime.take() else {
            return;
        };
        runtime.server.stop();
        remove_files(&runtime.base, runtime.pid, &runtime.name);
        if let Ok(mut guard) = PANIC_CLEANUP.lock()
            && guard
                .as_ref()
                .is_some_and(|(base, _, _)| *base == runtime.base)
        {
            *guard = None;
        }
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::place::tests::app_with_lines;
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn start_publish_poll_and_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("tuicr");
        let bridges = dir.path().join("pi");
        std::fs::create_dir_all(&bridges).unwrap();
        let mut app = app_with_lines();

        let mut agent = Agent::start_in(&mut app, &base, Some(bridges.clone())).unwrap();
        let name = app.agent.name.clone().unwrap();
        let pid = std::process::id();
        let socket = registry::socket_path(&base, pid);
        let entry = registry::read_registry(&registry::registry_path(&base, pid)).unwrap();
        assert_eq!(entry.name, name);
        assert_eq!(entry.target, "working tree");
        assert!(socket.exists());
        assert!(registry::names_dir(&base).join(&name).exists());

        let ping =
            server::request(&socket, &json!({"cmd": "ping"}), Duration::from_secs(3)).unwrap();
        assert_eq!(ping["name"], name.as_str());

        // The cursor moves to a diff line: the next publish shows it.
        app.diff_state.cursor_line = app
            .line_annotations
            .iter()
            .position(|a| matches!(a, crate::app::AnnotatedLine::DiffLine { .. }))
            .unwrap();
        agent.publish(&app);
        std::fs::write(bridges.join("31337.json"), "{}").unwrap();
        let answer = server::request(
            &socket,
            &json!({"cmd": "where", "pi": 31337}),
            Duration::from_secs(3),
        )
        .unwrap();
        assert_eq!(answer["place"]["file"], "src/lib.rs");

        // The driver arrives over the channel.
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !agent.poll(&mut app) {
            assert!(std::time::Instant::now() < deadline, "no driver");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(app.agent.driver.map(|d| d.pid), Some(31337));

        // A new target rewrites the registry.
        app.diff_source = crate::app::DiffSource::Unstaged;
        agent.publish(&app);
        let entry = registry::read_registry(&registry::registry_path(&base, pid)).unwrap();
        assert_eq!(entry.target, "unstaged changes");

        // The slug is computed again only when its session fields change.
        let runtime = agent.runtime.as_mut().unwrap();
        let key = runtime.slug.0.as_ref().unwrap().0.clone();
        runtime.slug.0 = Some((key, "cached/slug".to_string()));
        app.diff_state.cursor_line = 0;
        agent.publish(&app);
        let entry = registry::read_registry(&registry::registry_path(&base, pid)).unwrap();
        assert_eq!(entry.slug, "cached/slug");
        app.session.branch_name = Some("other".to_string());
        agent.publish(&app);
        let entry = registry::read_registry(&registry::registry_path(&base, pid)).unwrap();
        assert_eq!(entry.slug, app.session_slug().unwrap_or_default());
        assert_ne!(entry.slug, "cached/slug");

        agent.shutdown();
        assert!(!socket.exists());
        assert!(!registry::registry_path(&base, pid).exists());
        assert!(!registry::names_dir(&base).join(&name).exists());
    }
}
