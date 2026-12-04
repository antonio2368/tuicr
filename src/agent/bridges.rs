//! The pi bridges (docs/AGENT_ASK.md section 5): the live pi sessions in the
//! bridge directory, and the choice of the one that gets a question.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{Driver, Pinned};

/// `<bridge dir>/<pid>.json` of one pi session (written by
/// `nvtour-bridge.ts`). Fields that tuicr does not use are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Bridge {
    pub pid: u32,
    /// The star of the session (`vega`).
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub cwd: String,
    pub socket: String,
}

impl Bridge {
    /// The name, or `pi <pid>` when the file has none.
    pub fn display_name(&self) -> String {
        if self.name.is_empty() {
            format!("pi {}", self.pid)
        } else {
            self.name.clone()
        }
    }
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    super::registry::pid_alive(pid)
}

#[cfg(not(unix))]
fn pid_alive(_pid: u32) -> bool {
    false
}

/// The live bridges in `dir`: a `*.json` file that parses, whose pid is
/// alive and whose socket exists. Sorted by pid.
pub fn live_bridges(dir: &Path) -> Vec<Bridge> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut live: Vec<Bridge> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("json"))
        .filter_map(|path| {
            let content = fs::read_to_string(&path).ok()?;
            serde_json::from_str::<Bridge>(&content).ok()
        })
        .filter(|bridge| pid_alive(bridge.pid) && Path::new(&bridge.socket).exists())
        .collect();
    live.sort_by_key(|bridge| bridge.pid);
    live.dedup_by_key(|bridge| bridge.pid);
    live
}

/// The result of [`choose`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    Bridge(Bridge),
    /// The user must pick one of these (sorted by pid).
    Ambiguous(Vec<Bridge>),
    /// No pi session runs.
    None,
}

/// Choose the bridge for a question (docs/AGENT_ASK.md section 5):
/// 1. the driver and the pinned bridge, the later choice first (a pid whose
///    bridge is not live is ignored);
/// 2. the only bridge;
/// 3. the bridge whose `cwd` contains `file`, the longest `cwd` when it is
///    unique;
/// 4. else [`Choice::Ambiguous`].
pub fn choose(
    live: &[Bridge],
    driver: Option<Driver>,
    pinned: Option<Pinned>,
    file: Option<&Path>,
) -> Choice {
    let mut chosen: Vec<(u64, u32)> = Vec::new();
    if let Some(driver) = driver {
        chosen.push((driver.seq, driver.pid));
    }
    if let Some(pinned) = pinned {
        chosen.push((pinned.seq, pinned.pid));
    }
    chosen.sort_by_key(|(seq, _)| std::cmp::Reverse(*seq));
    for (_, pid) in chosen {
        if let Some(bridge) = live.iter().find(|bridge| bridge.pid == pid) {
            return Choice::Bridge(bridge.clone());
        }
    }
    match live {
        [] => return Choice::None,
        [only] => return Choice::Bridge(only.clone()),
        _ => {}
    }
    let mut sorted = live.to_vec();
    sorted.sort_by_key(|bridge| bridge.pid);
    let Some(file) = file else {
        return Choice::Ambiguous(sorted);
    };
    let scored: Vec<(usize, &Bridge)> = live
        .iter()
        .filter(|bridge| !bridge.cwd.is_empty())
        .filter(|bridge| file.starts_with(Path::new(&bridge.cwd)))
        .map(|bridge| (Path::new(&bridge.cwd).components().count(), bridge))
        .collect();
    let Some(best) = scored.iter().map(|(len, _)| *len).max() else {
        return Choice::Ambiguous(sorted);
    };
    let mut winners = scored.iter().filter(|(len, _)| *len == best);
    match (winners.next(), winners.next()) {
        (Some((_, bridge)), None) => Choice::Bridge((*bridge).clone()),
        _ => Choice::Ambiguous(sorted),
    }
}

/// The absolute path of the file of a place: `checkout` (the repo root)
/// joined with `file`, else `cwd` joined with it.
pub fn place_file_path(checkout: Option<&str>, cwd: &Path, file: &str) -> PathBuf {
    match checkout.filter(|c| !c.is_empty()) {
        Some(root) => Path::new(root).join(file),
        None => cwd.join(file),
    }
}

/// `path` with the home directory written as `~`.
pub fn tilde(path: &str) -> String {
    let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) else {
        return path.to_string();
    };
    let home = home.to_string_lossy().trim_end_matches('/').to_string();
    if home.is_empty() {
        return path.to_string();
    }
    if path == home {
        "~".to_string()
    } else if let Some(rest) = path.strip_prefix(&format!("{home}/")) {
        format!("~/{rest}")
    } else {
        path.to_string()
    }
}

#[cfg(all(test, unix))]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// A pid that is surely dead: a child that has exited and was reaped.
    fn dead_pid() -> u32 {
        let mut child = std::process::Command::new("true").spawn().expect("spawn");
        let pid = child.id();
        child.wait().expect("wait");
        pid
    }

    fn bridge(pid: u32, name: &str, cwd: &str) -> Bridge {
        Bridge {
            pid,
            name: name.to_string(),
            session_id: String::new(),
            cwd: cwd.to_string(),
            socket: format!("/nowhere/{pid}.sock"),
        }
    }

    /// Write `<dir>/<pid>.json` for a bridge with the socket `socket`.
    pub(crate) fn write_bridge(dir: &Path, pid: u32, name: &str, cwd: &str, socket: &Path) {
        let json = serde_json::json!({
            "pid": pid,
            "name": name,
            "session_id": "s1",
            "cwd": cwd,
            "socket": socket.to_string_lossy(),
            "started": "2026-01-01T00:00:00.000Z",
        });
        fs::write(dir.join(format!("{pid}.json")), json.to_string()).unwrap();
    }

    #[test]
    fn only_live_bridges_with_a_socket_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        let live_pid = std::process::id();
        let socket = dir.path().join("live.sock");
        let _listener = UnixListener::bind(&socket).unwrap();
        write_bridge(dir.path(), live_pid, "vega", "/w", &socket);
        // A dead pid with a socket.
        let dead = dead_pid();
        write_bridge(dir.path(), dead, "rigel", "/w", &socket);
        // A live pid (the parent of the test) without a socket.
        let parent = std::os::unix::process::parent_id();
        write_bridge(
            dir.path(),
            parent,
            "deneb",
            "/w",
            &dir.path().join("missing.sock"),
        );
        // Garbage and files that are not bridges.
        fs::write(dir.path().join("1.json"), "not json").unwrap();
        fs::write(dir.path().join("2.json"), "{\"name\": \"no pid\"}").unwrap();
        fs::write(dir.path().join("notes.txt"), "{}").unwrap();
        fs::create_dir(dir.path().join("names")).unwrap();

        let live = live_bridges(dir.path());
        assert_eq!(live.len(), 1, "{live:?}");
        assert_eq!(live[0].pid, live_pid);
        assert_eq!(live[0].name, "vega");
        assert_eq!(live[0].cwd, "/w");
        assert_eq!(live[0].session_id, "s1");

        assert!(live_bridges(&dir.path().join("absent")).is_empty());
    }

    fn three() -> Vec<Bridge> {
        vec![
            bridge(10, "vega", "/home/u/a"),
            bridge(11, "rigel", "/home/u"),
            bridge(12, "deneb", "/home/u/b"),
        ]
    }

    fn picked(choice: Choice) -> String {
        match choice {
            Choice::Bridge(bridge) => bridge.name,
            other => panic!("not one bridge: {other:?}"),
        }
    }

    #[test]
    fn the_later_of_driver_and_pinned_wins() {
        let file = Path::new("/home/u/a/src/x.rs");
        let driver = Some(Driver { pid: 12, seq: 1 });
        let pinned = Some(Pinned { pid: 11, seq: 2 });
        assert_eq!(
            picked(choose(&three(), driver, pinned, Some(file))),
            "rigel"
        );
        let driver = Some(Driver { pid: 12, seq: 3 });
        assert_eq!(
            picked(choose(&three(), driver, pinned, Some(file))),
            "deneb"
        );
        // Only one of them set.
        assert_eq!(picked(choose(&three(), None, pinned, Some(file))), "rigel");
        assert_eq!(picked(choose(&three(), driver, None, None)), "deneb");
    }

    #[test]
    fn a_gone_driver_or_pin_is_ignored() {
        let file = Path::new("/home/u/a/src/x.rs");
        let driver = Some(Driver { pid: 99, seq: 5 });
        let pinned = Some(Pinned { pid: 12, seq: 4 });
        // The driver is later but gone: the pin.
        assert_eq!(
            picked(choose(&three(), driver, pinned, Some(file))),
            "deneb"
        );
        // Both gone: the cwd decides.
        let pinned = Some(Pinned { pid: 98, seq: 4 });
        assert_eq!(picked(choose(&three(), driver, pinned, Some(file))), "vega");
    }

    #[test]
    fn the_only_bridge_is_chosen_anywhere() {
        let only = vec![bridge(10, "vega", "/elsewhere")];
        assert_eq!(
            picked(choose(&only, None, None, Some(Path::new("/x/y")))),
            "vega"
        );
        assert_eq!(picked(choose(&only, None, None, None)), "vega");
    }

    #[test]
    fn the_longest_cwd_that_contains_the_file_wins() {
        let chosen = choose(&three(), None, None, Some(Path::new("/home/u/a/src/x.rs")));
        assert_eq!(picked(chosen), "vega");
        let chosen = choose(&three(), None, None, Some(Path::new("/home/u/c/x.rs")));
        assert_eq!(picked(chosen), "rigel");
        // `/home/u/ab` is not inside `/home/u/a`.
        let chosen = choose(&three(), None, None, Some(Path::new("/home/u/ab/x.rs")));
        assert_eq!(picked(chosen), "rigel");
    }

    #[test]
    fn no_match_or_a_tie_is_ambiguous_and_none_is_none() {
        let mut live = three();
        live.reverse();
        match choose(&live, None, None, Some(Path::new("/srv/x.rs"))) {
            Choice::Ambiguous(list) => {
                let pids: Vec<u32> = list.iter().map(|b| b.pid).collect();
                assert_eq!(pids, vec![10, 11, 12], "in pid order");
            }
            other => panic!("{other:?}"),
        }
        let tie = vec![bridge(10, "vega", "/w"), bridge(11, "rigel", "/w")];
        assert!(matches!(
            choose(&tie, None, None, Some(Path::new("/w/x.rs"))),
            Choice::Ambiguous(_)
        ));
        assert!(matches!(
            choose(&three(), None, None, None),
            Choice::Ambiguous(_)
        ));
        assert_eq!(choose(&[], None, None, None), Choice::None);
        assert_eq!(
            choose(&[], Some(Driver { pid: 1, seq: 1 }), None, None),
            Choice::None
        );
    }

    #[test]
    fn the_file_path_joins_the_checkout_else_the_cwd() {
        assert_eq!(
            place_file_path(Some("/repo"), Path::new("/cwd"), "src/a.rs"),
            PathBuf::from("/repo/src/a.rs")
        );
        assert_eq!(
            place_file_path(None, Path::new("/cwd"), "src/a.rs"),
            PathBuf::from("/cwd/src/a.rs")
        );
        assert_eq!(
            place_file_path(Some(""), Path::new("/cwd"), "a.rs"),
            PathBuf::from("/cwd/a.rs")
        );
    }
}
