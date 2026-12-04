//! Directories, the tuicr ID (a bird name) and the registry files of the live
//! tuicr instances. See `docs/AGENT_ASK.md` sections 1 and 2.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The tuicr IDs. Distinct from the nvim animals and the deck plants of
/// nvtour (its `WORDS` list holds many birds, `heron` too) and from the pi
/// stars, so an ID names one kind of program.
pub const BIRDS: &[&str] = &[
    "avocet",
    "bittern",
    "bunting",
    "chough",
    "coot",
    "curlew",
    "dipper",
    "dunlin",
    "dunnock",
    "eider",
    "fulmar",
    "gadwall",
    "godwit",
    "goldcrest",
    "goshawk",
    "grebe",
    "hobby",
    "hoopoe",
    "jackdaw",
    "junco",
    "kittiwake",
    "knot",
    "lapwing",
    "linnet",
    "loon",
    "martin",
    "moorhen",
    "nightjar",
    "nuthatch",
    "oriole",
    "ouzel",
    "pipit",
    "pochard",
    "redpoll",
    "redshank",
    "redstart",
    "shrike",
    "siskin",
    "skua",
    "smew",
    "snipe",
    "starling",
    "stint",
    "tanager",
    "turnstone",
    "twite",
    "vireo",
    "wagtail",
    "waxwing",
    "wheatear",
    "whimbrel",
    "wigeon",
    "woodcock",
    "wryneck",
];

/// Rounds of names: `dunlin`, then `dunlin2`, ... up to `dunlin20`.
const NAME_ROUNDS: usize = 20;

/// A name file without a pid (a claim that is being written, or a crash in
/// the middle of it) is free after this time.
const EMPTY_CLAIM_GRACE: Duration = Duration::from_secs(5);

/// `$XDG_RUNTIME_DIR/<name>`, else `~/.cache/<name>`.
fn runtime_dir(name: &str) -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join(name));
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".cache").join(name))
}

/// The tuicr base directory (not created).
pub fn base_dir() -> Option<PathBuf> {
    runtime_dir("tuicr")
}

/// The directory of the pi bridges (read only): `<nvtour base>/pi`.
pub fn bridge_dir() -> Option<PathBuf> {
    runtime_dir("nvtour").map(|dir| dir.join("pi"))
}

/// Create `dir` (and its parents) and set mode 700 on it.
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

/// True when a process with this pid exists. `EPERM` means it exists but
/// belongs to another user, so it is alive too.
pub fn pid_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 0 {
        return false;
    }
    // SAFETY: signal 0 only checks that the process exists.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return true;
    }
    io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

pub fn names_dir(base: &Path) -> PathBuf {
    base.join("names")
}

pub fn registry_path(base: &Path, pid: u32) -> PathBuf {
    base.join(format!("{pid}.json"))
}

pub fn socket_path(base: &Path, pid: u32) -> PathBuf {
    base.join(format!("{pid}.sock"))
}

/// `<base>/pins/<hex sha256 of the absolute cwd>`.
pub fn pin_path(base: &Path, cwd: &Path) -> PathBuf {
    let digest = Sha256::digest(cwd.to_string_lossy().as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    base.join("pins").join(hex)
}

fn name_candidate(bird: &str, round: usize) -> String {
    if round == 0 {
        bird.to_string()
    } else {
        format!("{bird}{}", round + 1)
    }
}

/// The owner of a name file, as the claim logic sees it.
enum Claim {
    Ours,
    Taken,
    Stale(String),
}

fn inspect_claim(path: &Path, pid: u32) -> io::Result<Claim> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        // Released between our create and our read: try again.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Claim::Stale(String::new())),
        Err(e) => return Err(e),
    };
    match content.trim().parse::<u32>() {
        Ok(owner) if owner == pid => Ok(Claim::Ours),
        Ok(owner) if pid_alive(owner) => Ok(Claim::Taken),
        Ok(_) => Ok(Claim::Stale(content)),
        Err(_) => {
            let age = fs::metadata(path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|modified| SystemTime::now().duration_since(modified).ok())
                .unwrap_or_default();
            if age >= EMPTY_CLAIM_GRACE {
                Ok(Claim::Stale(content))
            } else {
                Ok(Claim::Taken)
            }
        }
    }
}

/// Try to take `<names_dir>/<name>` for `pid`. `Ok(true)` when the name is
/// ours now (a new claim, or a claim that already holds our pid).
fn try_claim(names_dir: &Path, name: &str, pid: u32) -> io::Result<bool> {
    let path = names_dir.join(name);
    // Two attempts: the second one after a stale claim is removed.
    for _ in 0..2 {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(format!("{pid}\n").as_bytes())?;
                return Ok(true);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        match inspect_claim(&path, pid)? {
            Claim::Ours => return Ok(true),
            Claim::Taken => return Ok(false),
            Claim::Stale(seen) => {
                // Remove only the claim that we judged; another process may
                // have taken the name in the meantime.
                if fs::read_to_string(&path).is_ok_and(|now| now == seen) {
                    let _ = fs::remove_file(&path);
                }
            }
        }
    }
    Ok(false)
}

/// Claim a free bird name for `pid`, starting at `start` in [`BIRDS`].
pub fn claim_name(names_dir: &Path, pid: u32, start: usize) -> io::Result<String> {
    ensure_private_dir(names_dir)?;
    for round in 0..NAME_ROUNDS {
        for offset in 0..BIRDS.len() {
            let bird = BIRDS[(start + offset) % BIRDS.len()];
            let name = name_candidate(bird, round);
            if try_claim(names_dir, &name, pid)? {
                return Ok(name);
            }
        }
    }
    Err(io::Error::other("all tuicr IDs are taken"))
}

/// A random start index for [`claim_name`].
pub fn random_start() -> usize {
    (uuid::Uuid::new_v4().as_u128() % BIRDS.len() as u128) as usize
}

/// Remove the name file when it still holds our pid.
pub fn release_name(names_dir: &Path, name: &str, pid: u32) {
    let path = names_dir.join(name);
    if fs::read_to_string(&path).is_ok_and(|content| content.trim() == pid.to_string()) {
        let _ = fs::remove_file(path);
    }
}

/// `<base>/<pid>.json`: what `tuicr where` and `tuicr attach` read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryEntry {
    pub pid: u32,
    pub name: String,
    pub cwd: String,
    #[serde(default)]
    pub repo_root: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub slug: String,
    pub socket: String,
    #[serde(default)]
    pub started: String,
}

/// Write `content` to `path` through a temp file and a rename (mode 600).
pub fn write_atomic(path: &Path, content: &[u8]) -> io::Result<()> {
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(content)?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub fn write_registry(base: &Path, entry: &RegistryEntry) -> io::Result<()> {
    let mut json = serde_json::to_vec_pretty(entry).map_err(io::Error::other)?;
    json.push(b'\n');
    write_atomic(&registry_path(base, entry.pid), &json)
}

pub fn read_registry(path: &Path) -> Option<RegistryEntry> {
    let content = fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}

/// Remove the socket and the registry file of `pid`.
pub fn remove_instance_files(base: &Path, pid: u32) {
    let _ = fs::remove_file(socket_path(base, pid));
    let _ = fs::remove_file(registry_path(base, pid));
}

/// Remove `<pid>.json` / `<pid>.sock` of pids that are not alive.
pub fn remove_stale_instances(base: &Path) {
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if ext != "json" && ext != "sock" {
            continue;
        }
        let Some(pid) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        if !pid_alive(pid) {
            let _ = fs::remove_file(&path);
        }
    }
}

/// The live instances: a registry file, its pid alive and its socket present.
/// Sorted by pid.
pub fn live_instances(base: &Path) -> Vec<RegistryEntry> {
    let Ok(entries) = fs::read_dir(base) else {
        return Vec::new();
    };
    let mut live: Vec<RegistryEntry> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("json"))
        .filter_map(|path| read_registry(&path))
        .filter(|entry| pid_alive(entry.pid) && Path::new(&entry.socket).exists())
        .collect();
    live.sort_by_key(|entry| entry.pid);
    live
}

/// The pid of the pin of `cwd`, when there is one.
pub fn read_pin(base: &Path, cwd: &Path) -> Option<u32> {
    fs::read_to_string(pin_path(base, cwd))
        .ok()?
        .trim()
        .parse()
        .ok()
}

pub fn write_pin(base: &Path, cwd: &Path, pid: u32) -> io::Result<()> {
    let path = pin_path(base, cwd);
    if let Some(dir) = path.parent() {
        ensure_private_dir(dir)?;
    }
    write_atomic(&path, format!("{pid}\n").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pid that is surely dead: a child that has exited and was reaped.
    fn dead_pid() -> u32 {
        let mut child = std::process::Command::new("true").spawn().expect("spawn");
        let pid = child.id();
        child.wait().expect("wait");
        pid
    }

    #[test]
    fn birds_are_unique_and_not_nvim_words() {
        let mut seen = std::collections::HashSet::new();
        for bird in BIRDS {
            assert!(seen.insert(*bird), "duplicate {bird}");
            assert!(bird.chars().all(|c| c.is_ascii_lowercase()));
        }
        assert!(BIRDS.len() >= 50);
        // Birds in the nvtour nvim/deck WORDS list.
        for word in [
            "heron", "wren", "finch", "robin", "kestrel", "osprey", "plover", "egret", "ibis",
            "swift", "lark", "thrush", "puffin", "gannet", "petrel", "tern", "merlin", "falcon",
            "harrier", "kite", "owl", "crow", "raven", "rook", "swan", "teal", "stork",
        ] {
            assert!(!BIRDS.contains(&word), "{word} is an nvim ID");
        }
    }

    #[test]
    fn claim_creates_the_name_file_with_our_pid() {
        let dir = tempfile::tempdir().unwrap();
        let names = dir.path().join("names");
        let name = claim_name(&names, 4242, 0).unwrap();
        assert_eq!(name, BIRDS[0]);
        assert_eq!(fs::read_to_string(names.join(&name)).unwrap(), "4242\n");
    }

    #[test]
    fn a_live_pid_keeps_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let names = dir.path().join("names");
        ensure_private_dir(&names).unwrap();
        // pid 1 is always alive (EPERM counts as alive).
        fs::write(names.join(BIRDS[0]), "1\n").unwrap();
        let name = claim_name(&names, 4242, 0).unwrap();
        assert_eq!(name, BIRDS[1]);
        assert_eq!(fs::read_to_string(names.join(BIRDS[0])).unwrap(), "1\n");
    }

    #[test]
    fn a_dead_pid_loses_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let names = dir.path().join("names");
        ensure_private_dir(&names).unwrap();
        fs::write(names.join(BIRDS[0]), format!("{}\n", dead_pid())).unwrap();
        let name = claim_name(&names, 4242, 0).unwrap();
        assert_eq!(name, BIRDS[0]);
        assert_eq!(fs::read_to_string(names.join(&name)).unwrap(), "4242\n");
    }

    #[test]
    fn our_own_pid_keeps_the_name() {
        let dir = tempfile::tempdir().unwrap();
        let names = dir.path().join("names");
        let pid = std::process::id();
        let first = claim_name(&names, pid, 3).unwrap();
        let again = claim_name(&names, pid, 3).unwrap();
        assert_eq!(first, again);
    }

    #[test]
    fn a_fresh_empty_claim_is_taken_and_an_old_one_is_free() {
        let dir = tempfile::tempdir().unwrap();
        let names = dir.path().join("names");
        ensure_private_dir(&names).unwrap();
        fs::write(names.join(BIRDS[0]), "").unwrap();
        assert_eq!(claim_name(&names, 4242, 0).unwrap(), BIRDS[1]);

        let old = SystemTime::now() - Duration::from_secs(10);
        let file = fs::File::options()
            .write(true)
            .open(names.join(BIRDS[0]))
            .unwrap();
        file.set_modified(old).unwrap();
        assert_eq!(claim_name(&names, 4243, 0).unwrap(), BIRDS[0]);
    }

    #[test]
    fn after_all_birds_the_second_round_has_a_number() {
        let dir = tempfile::tempdir().unwrap();
        let names = dir.path().join("names");
        ensure_private_dir(&names).unwrap();
        for bird in BIRDS {
            fs::write(names.join(bird), "1\n").unwrap();
        }
        let name = claim_name(&names, 4242, 5).unwrap();
        assert_eq!(name, format!("{}2", BIRDS[5]));
    }

    #[test]
    fn release_removes_only_our_claim() {
        let dir = tempfile::tempdir().unwrap();
        let names = dir.path().join("names");
        ensure_private_dir(&names).unwrap();
        fs::write(names.join("dunlin"), "1\n").unwrap();
        release_name(&names, "dunlin", 4242);
        assert!(names.join("dunlin").exists());
        fs::write(names.join("dunlin"), "4242\n").unwrap();
        release_name(&names, "dunlin", 4242);
        assert!(!names.join("dunlin").exists());
    }

    fn entry(base: &Path, pid: u32, name: &str) -> RegistryEntry {
        RegistryEntry {
            pid,
            name: name.to_string(),
            cwd: "/w".to_string(),
            repo_root: "/w".to_string(),
            target: "unstaged changes".to_string(),
            slug: "o/r@main/unstaged".to_string(),
            socket: socket_path(base, pid).to_string_lossy().into_owned(),
            started: "2026-01-01T00:00:00.000Z".to_string(),
        }
    }

    #[test]
    fn registry_is_written_with_mode_600_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let e = entry(dir.path(), 4242, "dunlin");
        write_registry(dir.path(), &e).unwrap();
        let path = registry_path(dir.path(), 4242);
        assert_eq!(read_registry(&path), Some(e));
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // No temp file is left behind.
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
        remove_instance_files(dir.path(), 4242);
        assert!(!path.exists());
    }

    #[test]
    fn stale_instances_are_removed_and_live_ones_kept() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let dead = dead_pid();
        let live = std::process::id();
        for pid in [dead, live] {
            write_registry(base, &entry(base, pid, "x")).unwrap();
            fs::write(socket_path(base, pid), "").unwrap();
        }
        remove_stale_instances(base);
        assert!(!registry_path(base, dead).exists());
        assert!(!socket_path(base, dead).exists());
        assert!(registry_path(base, live).exists());
        assert!(socket_path(base, live).exists());
    }

    #[test]
    fn live_instances_need_a_live_pid_and_a_socket() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let me = std::process::id();
        write_registry(base, &entry(base, me, "dunlin")).unwrap();
        assert!(live_instances(base).is_empty(), "no socket yet");
        fs::write(socket_path(base, me), "").unwrap();
        write_registry(base, &entry(base, dead_pid(), "smew")).unwrap();
        let live = live_instances(base);
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].name, "dunlin");
    }

    #[test]
    fn pins_are_keyed_by_the_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        write_pin(base, Path::new("/a"), 7).unwrap();
        assert_eq!(read_pin(base, Path::new("/a")), Some(7));
        assert_eq!(read_pin(base, Path::new("/b")), None);
        let file = pin_path(base, Path::new("/a"));
        assert_eq!(file.file_name().unwrap().len(), 64);
    }
}
