//! `tuicr where` and `tuicr attach` (docs/AGENT_ASK.md section 4).

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use super::registry::{self, RegistryEntry};
use super::server;
use crate::cli::AgentCommand;

pub const EXIT_OK: i32 = 0;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_AMBIGUOUS: i32 = 3;
pub const EXIT_NOT_RUNNING: i32 = 4;
pub const EXIT_SOCKET: i32 = 5;

const SOCKET_TIMEOUT: Duration = Duration::from_secs(3);

/// Why no instance was chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChoiceError {
    /// No tuicr runs.
    NoneRunning,
    /// The given ID is not a live instance.
    NotLive(String),
    /// More than one instance matches; the candidates are the live ones.
    Ambiguous(Vec<RegistryEntry>),
    /// The base directory cannot be read or is not private.
    Directory(String),
}

impl ChoiceError {
    pub fn exit_code(&self) -> i32 {
        match self {
            ChoiceError::NoneRunning | ChoiceError::NotLive(_) => EXIT_NOT_RUNNING,
            ChoiceError::Ambiguous(_) => EXIT_AMBIGUOUS,
            ChoiceError::Directory(_) => EXIT_USAGE,
        }
    }

    pub fn message(&self) -> String {
        match self {
            ChoiceError::NoneRunning => "tuicr: no tuicr runs".to_string(),
            ChoiceError::NotLive(id) => format!("tuicr: no live tuicr has the ID {id}"),
            ChoiceError::Directory(error) => format!("tuicr: {error}"),
            ChoiceError::Ambiguous(live) => {
                let mut out =
                    "tuicr: more than one tuicr runs; give the ID (`tuicr attach ID` or `--id ID`):"
                        .to_string();
                for entry in live {
                    out.push_str(&format!(
                        "\n{}  {}  {}",
                        entry.name, entry.cwd, entry.target
                    ));
                }
                out.push_str(
                    "\nAsk the user for the ID (<leader>i in tuicr copies `Use tuicr <ID>.`).",
                );
                out
            }
        }
    }
}

/// Choose one instance among the `live` ones (docs/AGENT_ASK.md section 4):
/// the given ID; else the pinned pid; else the only live instance; else the
/// instances whose `repo_root` or `cwd` contains `cwd`, the longest one when
/// it is unique.
pub fn choose_instance(
    live: &[RegistryEntry],
    id: Option<&str>,
    pin: Option<u32>,
    cwd: &Path,
) -> Result<RegistryEntry, ChoiceError> {
    if let Some(id) = id {
        return live
            .iter()
            .find(|entry| entry.name == id)
            .cloned()
            .ok_or_else(|| ChoiceError::NotLive(id.to_string()));
    }
    if let Some(pid) = pin
        && let Some(entry) = live.iter().find(|entry| entry.pid == pid)
    {
        return Ok(entry.clone());
    }
    match live {
        [] => return Err(ChoiceError::NoneRunning),
        [only] => return Ok(only.clone()),
        _ => {}
    }
    // The length (in components) of the longest path of `entry` that
    // contains `cwd`.
    let containing = |entry: &RegistryEntry| {
        [&entry.repo_root, &entry.cwd]
            .into_iter()
            .filter(|path| !path.is_empty())
            .map(Path::new)
            .filter(|path| cwd.starts_with(path))
            .map(|path| path.components().count())
            .max()
    };
    let scored: Vec<(usize, &RegistryEntry)> = live
        .iter()
        .filter_map(|entry| containing(entry).map(|len| (len, entry)))
        .collect();
    let Some(best) = scored.iter().map(|(len, _)| *len).max() else {
        return Err(ChoiceError::Ambiguous(live.to_vec()));
    };
    let mut winners = scored.iter().filter(|(len, _)| *len == best);
    match (winners.next(), winners.next()) {
        (Some((_, entry)), None) => Ok((*entry).clone()),
        _ => Err(ChoiceError::Ambiguous(live.to_vec())),
    }
}

/// [`choose_instance`] over the registry in `base`.
pub fn find_instance(
    base: &Path,
    id: Option<&str>,
    cwd: &Path,
) -> Result<RegistryEntry, ChoiceError> {
    let live = registry::live_instances(base).map_err(|e| ChoiceError::Directory(e.to_string()))?;
    choose_instance(&live, id, registry::read_pin(base, cwd), cwd)
}

/// What a command prints and its exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Outcome {
    fn ok(stdout: String) -> Self {
        Self {
            code: EXIT_OK,
            stdout,
            stderr: String::new(),
        }
    }

    fn fail(code: i32, stderr: String) -> Self {
        Self {
            code,
            stdout: String::new(),
            stderr,
        }
    }
}

fn choice_failure(error: ChoiceError) -> Outcome {
    Outcome::fail(error.exit_code(), error.message())
}

/// `tuicr where`: send `where` (with the driver pid `pi`) and print the text,
/// or the whole answer with `json`.
pub fn run_where(
    base: &Path,
    id: Option<&str>,
    json_out: bool,
    pi: Option<u32>,
    cwd: &Path,
) -> Outcome {
    let entry = match find_instance(base, id, cwd) {
        Ok(entry) => entry,
        Err(e) => return choice_failure(e),
    };
    let mut request = json!({"cmd": "where"});
    if let Some(pid) = pi {
        request["pi"] = json!(pid);
    }
    let socket = registry::socket_path(base, entry.pid);
    let answer = match server::request(&socket, &request, SOCKET_TIMEOUT) {
        Ok(answer) => answer,
        // An answer that is not JSON is a bad answer (2), not a socket
        // failure.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            return Outcome::fail(
                EXIT_USAGE,
                format!("tuicr {}: a bad answer: {e}", entry.name),
            );
        }
        Err(e) => {
            return Outcome::fail(
                EXIT_SOCKET,
                format!("tuicr: the socket of tuicr {} failed: {e}", entry.name),
            );
        }
    };
    if answer.get("ok") != Some(&Value::Bool(true)) {
        let error = answer
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("a bad answer");
        return Outcome::fail(EXIT_USAGE, format!("tuicr {}: {error}", entry.name));
    }
    if json_out {
        return Outcome::ok(format!("{answer}\n"));
    }
    match answer.get("text").and_then(Value::as_str) {
        Some(text) => {
            let mut text = text.to_string();
            if !text.ends_with('\n') {
                text.push('\n');
            }
            Outcome::ok(text)
        }
        None => Outcome::fail(
            EXIT_USAGE,
            format!("tuicr {}: the answer has no text", entry.name),
        ),
    }
}

/// `tuicr attach`: pin the chosen instance for `cwd`.
pub fn run_attach(base: &Path, id: Option<&str>, cwd: &Path) -> Outcome {
    let entry = match find_instance(base, id, cwd) {
        Ok(entry) => entry,
        Err(e) => return choice_failure(e),
    };
    if let Err(e) = registry::write_pin(base, cwd, entry.pid) {
        return Outcome::fail(EXIT_USAGE, format!("tuicr: cannot write the pin: {e}"));
    }
    Outcome::ok(format!(
        "attached to tuicr {} ({}, {})\n",
        entry.name, entry.cwd, entry.target
    ))
}

/// `$NVTOUR_PI` when it is a number.
fn driver_from_env() -> Option<u32> {
    std::env::var("NVTOUR_PI").ok()?.trim().parse().ok()
}

fn current_dir() -> Option<PathBuf> {
    std::env::current_dir().ok()
}

/// Run `tuicr where` / `tuicr attach`: print and return the exit code.
pub fn run(command: AgentCommand) -> i32 {
    let Some(base) = registry::base_dir() else {
        eprintln!("tuicr: no $XDG_RUNTIME_DIR and no $HOME");
        return EXIT_USAGE;
    };
    let Some(cwd) = current_dir() else {
        eprintln!("tuicr: cannot read the current directory");
        return EXIT_USAGE;
    };
    let outcome = match command {
        AgentCommand::Where(args) => run_where(
            &base,
            args.id.as_deref(),
            args.json,
            driver_from_env(),
            &cwd,
        ),
        AgentCommand::Attach(args) => run_attach(&base, args.id.as_deref(), &cwd),
    };
    print!("{}", outcome.stdout);
    if !outcome.stderr.is_empty() {
        eprintln!("{}", outcome.stderr);
    }
    outcome.code
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex, mpsc};

    use crate::agent::place::Identity;
    use crate::agent::server::{Context, Snapshot};

    fn entry(pid: u32, name: &str, cwd: &str, repo_root: &str) -> RegistryEntry {
        RegistryEntry {
            pid,
            name: name.to_string(),
            cwd: cwd.to_string(),
            repo_root: repo_root.to_string(),
            target: "unstaged changes".to_string(),
            slug: String::new(),
            started: String::new(),
        }
    }

    fn live() -> Vec<RegistryEntry> {
        vec![
            entry(10, "dunlin", "/home/u/a", "/home/u/a"),
            entry(11, "smew", "/home/u", ""),
            entry(12, "coot", "/home/u/b", "/home/u/b"),
        ]
    }

    #[test]
    fn the_id_wins() {
        let chosen = choose_instance(&live(), Some("coot"), Some(10), Path::new("/x")).unwrap();
        assert_eq!(chosen.name, "coot");
        assert_eq!(
            choose_instance(&live(), Some("loon"), None, Path::new("/x")),
            Err(ChoiceError::NotLive("loon".to_string()))
        );
    }

    #[test]
    fn a_live_pin_comes_next_and_a_dead_one_is_ignored() {
        let chosen = choose_instance(&live(), None, Some(12), Path::new("/home/u/a")).unwrap();
        assert_eq!(chosen.name, "coot");
        let chosen = choose_instance(&live(), None, Some(99), Path::new("/home/u/a/src")).unwrap();
        assert_eq!(chosen.name, "dunlin");
    }

    #[test]
    fn the_only_instance_is_chosen_anywhere() {
        let only = vec![entry(10, "dunlin", "/home/u/a", "")];
        let chosen = choose_instance(&only, None, None, Path::new("/elsewhere")).unwrap();
        assert_eq!(chosen.name, "dunlin");
        assert_eq!(
            choose_instance(&[], None, None, Path::new("/x")),
            Err(ChoiceError::NoneRunning)
        );
    }

    #[test]
    fn the_longest_path_that_contains_the_cwd_wins() {
        let chosen = choose_instance(&live(), None, None, Path::new("/home/u/b/src")).unwrap();
        assert_eq!(chosen.name, "coot");
        let chosen = choose_instance(&live(), None, None, Path::new("/home/u/c")).unwrap();
        assert_eq!(chosen.name, "smew");
        // `/home/u/ab` is not in `/home/u/a`.
        let chosen = choose_instance(&live(), None, None, Path::new("/home/u/ab")).unwrap();
        assert_eq!(chosen.name, "smew");
    }

    #[test]
    fn no_match_or_a_tie_is_ambiguous_with_exit_3() {
        let err = choose_instance(&live(), None, None, Path::new("/srv")).unwrap_err();
        assert_eq!(err.exit_code(), 3);
        let message = err.message();
        assert!(
            message.contains("dunlin  /home/u/a  unstaged changes"),
            "{message}"
        );

        let tie = vec![
            entry(10, "dunlin", "/home/u/a", ""),
            entry(11, "smew", "/home/u/a", ""),
        ];
        let err = choose_instance(&tie, None, None, Path::new("/home/u/a")).unwrap_err();
        assert_eq!(err.exit_code(), 3);
    }

    /// A temp dir with mode 700 (a base directory must be private).
    fn private_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        registry::ensure_private_dir(dir.path()).unwrap();
        dir
    }

    fn running_instance(base: &Path) -> (server::ServerHandle, mpsc::Receiver<u32>) {
        let pid = std::process::id();
        let socket = registry::socket_path(base, pid);
        let identity = Identity {
            name: "dunlin".to_string(),
            pid,
            cwd: "/w".to_string(),
            repo_root: "/w".to_string(),
            target: "working tree".to_string(),
            slug: String::new(),
            target_detail: String::new(),
        };
        let (tx, rx) = mpsc::channel();
        let ctx = Context {
            snapshot: Arc::new(Mutex::new(Snapshot {
                identity,
                mode: "normal".to_string(),
                place: None,
                text: "tuicr dunlin · /w · working tree\nPlace: none (normal)".to_string(),
            })),
            bridge_dir: None,
            driver_tx: tx,
        };
        let handle = server::spawn(&socket, ctx).unwrap();
        let mut e = entry(pid, "dunlin", "/w", "");
        e.target = "working tree".to_string();
        registry::write_registry(base, &e).unwrap();
        (handle, rx)
    }

    #[test]
    fn where_prints_the_text_and_attach_writes_the_pin() {
        let dir = private_dir();
        let base = dir.path();
        // A `socket` field of an old registry file is not used: the socket
        // is `<base>/<pid>.sock`.
        let pid = std::process::id();
        let old = serde_json::json!({"pid": pid, "name": "dunlin", "cwd": "/w",
            "target": "working tree", "socket": "/tmp/elsewhere.sock"});
        let none = run_where(base, None, false, None, Path::new("/w"));
        assert_eq!(none.code, 4);

        let (_server, _rx) = running_instance(base);
        std::fs::write(registry::registry_path(base, pid), old.to_string()).unwrap();
        let out = run_where(base, None, false, Some(1), Path::new("/w"));
        assert_eq!(out.code, 0, "{out:?}");
        assert_eq!(
            out.stdout,
            "tuicr dunlin · /w · working tree\nPlace: none (normal)\n"
        );
        let json_out = run_where(base, Some("dunlin"), true, None, Path::new("/w"));
        let answer: Value = serde_json::from_str(&json_out.stdout).unwrap();
        assert_eq!(answer["mode"], "normal");
        assert_eq!(
            run_where(base, Some("loon"), false, None, Path::new("/w")).code,
            4
        );

        let attached = run_attach(base, None, Path::new("/w/sub"));
        assert_eq!(
            attached.stdout,
            "attached to tuicr dunlin (/w, working tree)\n"
        );
        assert_eq!(
            registry::read_pin(base, Path::new("/w/sub")),
            Some(std::process::id())
        );
    }

    #[test]
    fn a_ghost_with_a_reused_pid_is_not_running() {
        let dir = private_dir();
        let base = dir.path();
        // A killed tuicr left its files, and its pid now belongs to a live
        // process (ours): the socket refuses, so no tuicr runs.
        let pid = std::process::id();
        drop(std::os::unix::net::UnixListener::bind(registry::socket_path(base, pid)).unwrap());
        registry::write_registry(base, &entry(pid, "dunlin", "/w", "")).unwrap();
        let out = run_where(base, None, false, None, Path::new("/w"));
        assert_eq!(out.code, 4, "{out:?}");
        assert_eq!(
            run_where(base, Some("dunlin"), false, None, Path::new("/w")).code,
            4
        );
    }

    #[test]
    fn an_answer_that_is_not_json_exits_2_and_no_answer_exits_5() {
        use std::io::{BufRead, BufReader, Write};
        let dir = private_dir();
        let base = dir.path().to_path_buf();
        let pid = std::process::id();
        let listener =
            std::os::unix::net::UnixListener::bind(registry::socket_path(&base, pid)).unwrap();
        registry::write_registry(&base, &entry(pid, "dunlin", "/w", "")).unwrap();
        let server = std::thread::spawn(move || {
            for answer in ["not json\n", ""] {
                // The probe of the CLI, then the request.
                drop(listener.accept().unwrap());
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                stream.write_all(answer.as_bytes()).unwrap();
            }
        });
        let out = run_where(&base, None, false, None, Path::new("/w"));
        assert_eq!(out.code, 2, "{out:?}");
        let out = run_where(&base, None, false, None, Path::new("/w"));
        assert_eq!(out.code, 5, "{out:?}");
        server.join().unwrap();
    }

    #[test]
    fn a_base_directory_that_is_not_private_exits_2() {
        use std::os::unix::fs::PermissionsExt;
        let dir = private_dir();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let out = run_where(dir.path(), None, false, None, Path::new("/w"));
        assert_eq!(out.code, 2, "{out:?}");
        assert!(out.stderr.contains("not a private directory"), "{out:?}");
    }
}
