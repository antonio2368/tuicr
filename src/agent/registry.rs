//! Directories, the tuicr ID (a bird name) and the registry files of the live
//! tuicr instances. See `docs/AGENT_ASK.md` sections 1 and 2.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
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

/// Create `dir` (and its parents), set mode 700 on it and check it with
/// [`check_private_dir`].
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    check_private_dir(dir)
}

/// `dir` is a directory (not a symlink) of this user with no group or
/// other mode bits: only then are its files and sockets trusted.
pub fn check_private_dir(dir: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(dir)?;
    // SAFETY: geteuid has no preconditions.
    let euid = unsafe { libc::geteuid() };
    if !meta.is_dir() || meta.uid() != euid || meta.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} is not a private directory of this user (owner {}, mode {:o})",
                dir.display(),
                meta.uid(),
                meta.mode() & 0o7777
            ),
        ));
    }
    Ok(())
}

/// What a connect to a socket says about its program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketState {
    /// The connect succeeded (or the listener is busy): the program runs.
    Live,
    /// `ECONNREFUSED` or `ENOENT`: no program listens there; its files are
    /// stale.
    Dead,
    /// Another error: do not trust it, and do not remove anything.
    Unknown,
}

/// Connect to `socket` without blocking: the socket, not the pid, tells
/// whether a program runs (a pid can be reused, and a pid of another PID
/// namespace means nothing here).
pub fn probe_socket(socket: &Path) -> SocketState {
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    let path = socket.as_os_str().as_bytes();
    // SAFETY: a zeroed sockaddr_un is valid; the path is copied below.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if path.len() >= addr.sun_path.len() {
        return SocketState::Unknown;
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (dst, src) in addr.sun_path.iter_mut().zip(path) {
        *dst = *src as libc::c_char;
    }
    // SAFETY: plain syscalls on a socket that `OwnedFd` closes.
    let error = unsafe {
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
        if fd < 0 {
            return SocketState::Unknown;
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
        let rc = libc::connect(
            fd.as_raw_fd(),
            std::ptr::addr_of!(addr).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        );
        if rc == 0 {
            return SocketState::Live;
        }
        // Before `fd` is closed.
        io::Error::last_os_error()
    }
    .raw_os_error();
    match error {
        // A full backlog: the program is there but busy.
        Some(libc::EAGAIN | libc::EINPROGRESS) => SocketState::Live,
        Some(libc::ECONNREFUSED | libc::ENOENT) => SocketState::Dead,
        _ => SocketState::Unknown,
    }
}

/// The live programs of `dir` (the tuicr base or the bridge directory):
/// each `<pid>.json` that parses as `T` with that pid (`pid_of`) and whose
/// socket `<dir>/<pid>.sock` takes a connect. Sorted by pid. The directory
/// must pass [`check_private_dir`]; a missing one has no programs.
pub fn live_entries<T: DeserializeOwned>(
    dir: &Path,
    pid_of: impl Fn(&T) -> u32,
) -> io::Result<Vec<(u32, T)>> {
    match check_private_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        other => other?,
    }
    let mut live: Vec<(u32, T)> = fs::read_dir(dir)?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let pid = json_pid(&path)?;
            let value: T = serde_json::from_str(&fs::read_to_string(&path).ok()?).ok()?;
            (pid_of(&value) == pid && probe_socket(&socket_path(dir, pid)) == SocketState::Live)
                .then_some((pid, value))
        })
        .collect();
    live.sort_by_key(|(pid, _)| *pid);
    Ok(live)
}

/// The pid of a `<pid>.json` file name.
fn json_pid(path: &Path) -> Option<u32> {
    if path.extension()? != "json" {
        return None;
    }
    path.file_stem()?.to_str()?.parse().ok()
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

/// An exclusive `flock` on `<names>/.lock`, held while a claim is checked
/// and changed, so that two tuicr never take the same name.
struct NamesLock {
    _file: fs::File,
}

fn lock_names(names_dir: &Path) -> io::Result<NamesLock> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(names_dir.join(".lock"))?;
    loop {
        // SAFETY: flock on an open file; the lock ends when it is closed.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
            return Ok(NamesLock { _file: file });
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Take `<names_dir>/<name>` for `pid` (the names lock is held): free when
/// the file is missing, holds no pid, or its pid's socket in `base` is dead.
/// `Ok(true)` when the name is ours now.
fn try_claim(base: &Path, names_dir: &Path, name: &str, pid: u32) -> io::Result<bool> {
    let path = names_dir.join(name);
    match fs::read_to_string(&path) {
        Ok(content) => match content.trim().parse::<u32>() {
            Ok(owner) if owner == pid => return Ok(true),
            Ok(owner) if probe_socket(&socket_path(base, owner)) != SocketState::Dead => {
                return Ok(false);
            }
            // A dead owner, or a file without a pid: stale.
            _ => {}
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    // Through a temp file, so the name file never exists without the pid.
    write_atomic(&path, format!("{pid}\n").as_bytes())?;
    Ok(true)
}

/// Claim a free bird name for `pid` in `<base>/names`, starting at `start`
/// in [`BIRDS`]. Call it after the socket of `pid` listens: the socket tells
/// the other instances that the name is in use.
pub fn claim_name(base: &Path, pid: u32, start: usize) -> io::Result<String> {
    let names = names_dir(base);
    ensure_private_dir(&names)?;
    let _lock = lock_names(&names)?;
    for round in 0..NAME_ROUNDS {
        for offset in 0..BIRDS.len() {
            let bird = BIRDS[(start + offset) % BIRDS.len()];
            let name = name_candidate(bird, round);
            if try_claim(base, &names, &name, pid)? {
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

/// Remove the name file of `<base>/names` when it still holds our pid.
pub fn release_name(base: &Path, name: &str, pid: u32) {
    let names = names_dir(base);
    let Ok(_lock) = lock_names(&names) else {
        return;
    };
    let path = names.join(name);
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

/// Remove `<pid>.json` / `<pid>.sock` whose socket refuses a connect or is
/// gone ([`SocketState::Dead`]); any other answer keeps the files.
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
        if probe_socket(&socket_path(base, pid)) == SocketState::Dead {
            let _ = fs::remove_file(&path);
        }
    }
}

/// The live instances ([`live_entries`] of the base). Sorted by pid.
pub fn live_instances(base: &Path) -> io::Result<Vec<RegistryEntry>> {
    Ok(live_entries(base, |entry: &RegistryEntry| entry.pid)?
        .into_iter()
        .map(|(_, entry)| entry)
        .collect())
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

/// A socket file at `path` that refuses connects (a program that was
/// killed). A child that another test forks keeps a copy of the listener
/// until its exec, so wait until the connect is refused.
#[cfg(test)]
pub(crate) fn dead_socket_file(path: &Path) {
    drop(std::os::unix::net::UnixListener::bind(path).unwrap());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while probe_socket(path) != SocketState::Dead {
        assert!(
            std::time::Instant::now() < deadline,
            "the socket stays live"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// A pid that is surely dead: a child that has exited and was reaped.
    fn dead_pid() -> u32 {
        let mut child = std::process::Command::new("true").spawn().expect("spawn");
        let pid = child.id();
        child.wait().expect("wait");
        pid
    }

    /// A private base directory in a temp dir.
    fn base() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("tuicr");
        ensure_private_dir(&base).unwrap();
        (dir, base)
    }

    /// A socket of `pid` in `base` that takes connects while it lives.
    fn listen(base: &Path, pid: u32) -> UnixListener {
        UnixListener::bind(socket_path(base, pid)).unwrap()
    }

    /// A socket file of `pid` in `base` that refuses connects.
    fn dead_socket(base: &Path, pid: u32) {
        dead_socket_file(&socket_path(base, pid));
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
        let (_dir, base) = base();
        let name = claim_name(&base, 4242, 0).unwrap();
        assert_eq!(name, BIRDS[0]);
        let file = names_dir(&base).join(&name);
        assert_eq!(fs::read_to_string(&file).unwrap(), "4242\n");
        let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn a_name_whose_socket_listens_is_kept_and_a_dead_one_is_taken() {
        let (_dir, base) = base();
        let names = names_dir(&base);
        ensure_private_dir(&names).unwrap();
        // A live owner: its socket takes connects (also when its pid is
        // not alive here, as in another PID namespace).
        let other = dead_pid();
        let _listener = listen(&base, other);
        fs::write(names.join(BIRDS[0]), format!("{other}\n")).unwrap();
        assert_eq!(claim_name(&base, 4242, 0).unwrap(), BIRDS[1]);
        assert_eq!(
            fs::read_to_string(names.join(BIRDS[0])).unwrap(),
            format!("{other}\n")
        );
        // A dead owner: the pid lives (ours, reused) but its socket refuses.
        let me = std::process::id();
        dead_socket(&base, me);
        fs::write(names.join(BIRDS[2]), format!("{me}\n")).unwrap();
        assert_eq!(claim_name(&base, 4243, 2).unwrap(), BIRDS[2]);
        // A file without a pid is stale at once (a claim is never empty).
        fs::write(names.join(BIRDS[3]), "").unwrap();
        assert_eq!(claim_name(&base, 4244, 3).unwrap(), BIRDS[3]);
        assert_eq!(fs::read_to_string(names.join(BIRDS[3])).unwrap(), "4244\n");
    }

    #[test]
    fn our_own_pid_keeps_the_name() {
        let (_dir, base) = base();
        let pid = std::process::id();
        let first = claim_name(&base, pid, 3).unwrap();
        let again = claim_name(&base, pid, 3).unwrap();
        assert_eq!(first, again);
    }

    #[test]
    fn instances_that_start_together_get_distinct_names() {
        let (_dir, base) = base();
        let pids: Vec<u32> = (0..8).map(|i| 50_000 + i).collect();
        // Each instance listens before it claims (as `Agent::start_in`).
        let _listeners: Vec<UnixListener> = pids.iter().map(|pid| listen(&base, *pid)).collect();
        let threads: Vec<_> = pids
            .iter()
            .map(|&pid| {
                let base = base.clone();
                std::thread::spawn(move || claim_name(&base, pid, 0).unwrap())
            })
            .collect();
        let mut names: Vec<String> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), pids.len(), "{names:?}");
    }

    #[test]
    fn after_all_birds_the_second_round_has_a_number() {
        let (_dir, base) = base();
        let names = names_dir(&base);
        ensure_private_dir(&names).unwrap();
        let owner = 4000;
        let _listener = listen(&base, owner);
        for bird in BIRDS {
            fs::write(names.join(bird), format!("{owner}\n")).unwrap();
        }
        let name = claim_name(&base, 4242, 5).unwrap();
        assert_eq!(name, format!("{}2", BIRDS[5]));
    }

    #[test]
    fn release_removes_only_our_claim() {
        let (_dir, base) = base();
        let names = names_dir(&base);
        ensure_private_dir(&names).unwrap();
        fs::write(names.join("dunlin"), "1\n").unwrap();
        release_name(&base, "dunlin", 4242);
        assert!(names.join("dunlin").exists());
        fs::write(names.join("dunlin"), "4242\n").unwrap();
        release_name(&base, "dunlin", 4242);
        assert!(!names.join("dunlin").exists());
    }

    fn entry(pid: u32, name: &str) -> RegistryEntry {
        RegistryEntry {
            pid,
            name: name.to_string(),
            cwd: "/w".to_string(),
            repo_root: "/w".to_string(),
            target: "unstaged changes".to_string(),
            slug: "o/r@main/unstaged".to_string(),
            started: "2026-01-01T00:00:00.000Z".to_string(),
        }
    }

    #[test]
    fn registry_is_written_with_mode_600_and_read_back() {
        let (_dir, base) = base();
        let e = entry(4242, "dunlin");
        write_registry(&base, &e).unwrap();
        let path = registry_path(&base, 4242);
        assert_eq!(read_registry(&path), Some(e));
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // No temp file is left behind.
        let names: Vec<_> = fs::read_dir(&base)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names.len(), 1, "{names:?}");
        remove_instance_files(&base, 4242);
        assert!(!path.exists());
    }

    #[test]
    fn the_socket_and_not_the_pid_decides_what_is_stale() {
        let (_dir, base) = base();
        // A reused pid (ours): alive, but its socket refuses.
        let reused = std::process::id();
        write_registry(&base, &entry(reused, "ghost")).unwrap();
        dead_socket(&base, reused);
        // A pid that is not alive here (another PID namespace), but its
        // socket listens.
        let elsewhere = dead_pid();
        write_registry(&base, &entry(elsewhere, "smew")).unwrap();
        let _listener = listen(&base, elsewhere);
        // A registry file without a socket.
        write_registry(&base, &entry(4242, "coot")).unwrap();

        let live = live_instances(&base).unwrap();
        assert_eq!(
            live.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["smew"]
        );
        remove_stale_instances(&base);
        assert!(!registry_path(&base, reused).exists());
        assert!(!socket_path(&base, reused).exists());
        assert!(!registry_path(&base, 4242).exists());
        assert!(registry_path(&base, elsewhere).exists());
        assert!(socket_path(&base, elsewhere).exists());
    }

    #[test]
    fn live_entries_need_a_private_directory_and_the_pid_of_the_file_name() {
        let (_dir, base) = base();
        let me = std::process::id();
        let _listener = listen(&base, me);
        // The file name and the pid in it disagree: ignored.
        fs::write(
            base.join("7.json"),
            serde_json::to_string(&entry(me, "x")).unwrap(),
        )
        .unwrap();
        write_registry(&base, &entry(me, "dunlin")).unwrap();
        assert_eq!(live_instances(&base).unwrap().len(), 1);

        fs::set_permissions(&base, fs::Permissions::from_mode(0o755)).unwrap();
        let error = live_instances(&base).unwrap_err();
        assert!(
            error.to_string().contains("not a private directory"),
            "{error}"
        );
        assert!(live_instances(&base.join("absent")).unwrap().is_empty());
    }

    #[test]
    fn a_listening_socket_is_live_and_a_refusing_or_missing_one_is_dead() {
        let (_dir, base) = base();
        let listener = listen(&base, 1);
        assert_eq!(probe_socket(&socket_path(&base, 1)), SocketState::Live);
        drop(listener);
        // As `dead_socket_file`: a forked child may hold the listener for
        // a moment.
        dead_socket(&base, 3);
        assert_eq!(probe_socket(&socket_path(&base, 3)), SocketState::Dead);
        assert_eq!(probe_socket(&socket_path(&base, 2)), SocketState::Dead);
        let long = base.join("x".repeat(200));
        assert_eq!(probe_socket(&long), SocketState::Unknown);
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
