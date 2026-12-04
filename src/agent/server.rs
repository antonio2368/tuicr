//! The socket server of a tuicr instance (docs/AGENT_ASK.md section 3).
//!
//! One request per connection: one JSON line in, one JSON line out, close.
//! The server never waits on the main loop: it reads the [`Snapshot`] that
//! the main loop publishes after each redraw, and it sends the driver pid
//! (section 6) to the main loop over a channel.

use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{Value, json};

use super::place::{Identity, Place};

/// Requests longer than this are refused.
pub const MAX_REQUEST_BYTES: usize = 1 << 20;
/// How long a connection may take to send its request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

/// What the main loop publishes after each redraw.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub identity: Identity,
    pub mode: String,
    pub place: Option<Place>,
    pub text: String,
}

/// Where the server finds the pi bridges and where it sends the driver.
#[derive(Clone)]
pub struct Context {
    pub snapshot: Arc<Mutex<Snapshot>>,
    pub bridge_dir: Option<PathBuf>,
    pub driver_tx: Sender<u32>,
}

fn error(message: impl Into<String>) -> Value {
    json!({"ok": false, "code": 2, "error": message.into()})
}

fn identity_fields(identity: &Identity) -> serde_json::Map<String, Value> {
    match serde_json::to_value(identity) {
        Ok(Value::Object(map)) => map,
        _ => serde_json::Map::new(),
    }
}

/// The pid in the `pi` field of a `where` request: a number or a string of
/// digits.
fn pi_pid(request: &Value) -> Option<u32> {
    match request.get("pi")? {
        Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// The answer to one request line.
pub fn respond(line: &[u8], ctx: &Context) -> Value {
    let request: Value = match serde_json::from_slice(line) {
        Ok(value @ Value::Object(_)) => value,
        Ok(_) => return error("the request is not a JSON object"),
        Err(e) => return error(format!("bad JSON: {e}")),
    };
    let cmd = request.get("cmd").and_then(Value::as_str).unwrap_or("");
    match cmd {
        "ping" => {
            let snapshot = ctx.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            let mut map = identity_fields(&snapshot.identity);
            map.insert("ok".to_string(), Value::Bool(true));
            Value::Object(map)
        }
        "where" => {
            if let (Some(pid), Some(dir)) = (pi_pid(&request), ctx.bridge_dir.as_deref())
                && dir.join(format!("{pid}.json")).exists()
            {
                let _ = ctx.driver_tx.send(pid);
            }
            let snapshot = ctx.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            let mut map = identity_fields(&snapshot.identity);
            map.insert("ok".to_string(), Value::Bool(true));
            map.insert("mode".to_string(), Value::String(snapshot.mode.clone()));
            map.insert(
                "place".to_string(),
                serde_json::to_value(&snapshot.place).unwrap_or(Value::Null),
            );
            map.insert("text".to_string(), Value::String(snapshot.text.clone()));
            Value::Object(map)
        }
        "" => error("no cmd"),
        other => error(format!("unknown cmd: {other}")),
    }
}

/// Read one request line: at most [`MAX_REQUEST_BYTES`]. A client that
/// closes its side without a newline sends what it wrote.
fn read_request(stream: &UnixStream) -> Result<Vec<u8>, String> {
    let mut reader = BufReader::new(stream.take(MAX_REQUEST_BYTES as u64 + 1));
    let mut line = Vec::new();
    reader
        .read_until(b'\n', &mut line)
        .map_err(|e| format!("cannot read the request: {e}"))?;
    if line.len() > MAX_REQUEST_BYTES {
        return Err("the request is over 1 MiB".to_string());
    }
    while line.last().is_some_and(|b| *b == b'\n' || *b == b'\r') {
        line.pop();
    }
    Ok(line)
}

fn handle(stream: UnixStream, ctx: &Context) {
    let _ = stream.set_read_timeout(Some(REQUEST_TIMEOUT));
    let _ = stream.set_write_timeout(Some(REQUEST_TIMEOUT));
    let answer = match read_request(&stream) {
        Ok(line) => respond(&line, ctx),
        Err(message) => error(message),
    };
    let mut out = answer.to_string();
    out.push('\n');
    let mut stream = stream;
    let _ = stream.write_all(out.as_bytes());
    let _ = stream.flush();
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

/// A running server. [`ServerHandle::stop`] (or drop) ends the accept loop
/// and removes the socket.
pub struct ServerHandle {
    socket: PathBuf,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ServerHandle {
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn stop(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        self.stop.store(true, Ordering::SeqCst);
        // Wake the accept loop. When the socket is gone already, nothing can
        // wake it: leave the thread, it ends with the process.
        if UnixStream::connect(&self.socket).is_ok() {
            let _ = thread.join();
        }
        let _ = fs::remove_file(&self.socket);
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Bind `socket` (an old file there is removed first, the new one gets mode
/// 600) and serve it on a thread.
pub fn spawn(socket: &Path, ctx: Context) -> io::Result<ServerHandle> {
    match fs::remove_file(socket) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let listener = UnixListener::bind(socket)?;
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600))?;
    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let stop = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("tuicr-agent-server".to_string())
            .spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(stream) = stream else {
                        // For example out of file descriptors: do not spin.
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    };
                    let ctx = ctx.clone();
                    // A slow client must not hold up the others.
                    let _ = std::thread::Builder::new()
                        .name("tuicr-agent-conn".to_string())
                        .spawn(move || handle(stream, &ctx));
                }
            })?
    };
    Ok(ServerHandle {
        socket: socket.to_path_buf(),
        stop,
        thread: Some(thread),
    })
}

/// Send `request` to `socket` and read the one-line answer.
pub fn request(socket: &Path, request: &Value, timeout: Duration) -> io::Result<Value> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let mut line = request.to_string();
    line.push('\n');
    stream.write_all(line.as_bytes())?;
    stream.flush()?;
    let mut reader = BufReader::new(stream.take(MAX_REQUEST_BYTES as u64 * 64));
    let mut answer = Vec::new();
    reader.read_until(b'\n', &mut answer)?;
    if answer.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "the socket closed without an answer",
        ));
    }
    serde_json::from_slice(&answer).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn snapshot() -> Snapshot {
        Snapshot {
            identity: Identity {
                name: "dunlin".to_string(),
                pid: 4242,
                cwd: "/w".to_string(),
                repo_root: "/w/repo".to_string(),
                target: "unstaged changes".to_string(),
                slug: "o/r@main/unstaged".to_string(),
                target_detail: String::new(),
            },
            mode: "normal".to_string(),
            place: None,
            text: "tuicr dunlin · /w/repo · unstaged changes\nPlace: none (normal)".to_string(),
        }
    }

    // `server` first: it must stop before the directory goes.
    struct Fixture {
        server: ServerHandle,
        bridge_dir: PathBuf,
        socket: PathBuf,
        rx: mpsc::Receiver<u32>,
        _dir: tempfile::TempDir,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let bridge_dir = dir.path().join("pi");
        fs::create_dir_all(&bridge_dir).unwrap();
        let socket = dir.path().join("4242.sock");
        let (tx, rx) = mpsc::channel();
        let ctx = Context {
            snapshot: Arc::new(Mutex::new(snapshot())),
            bridge_dir: Some(bridge_dir.clone()),
            driver_tx: tx,
        };
        let server = spawn(&socket, ctx).unwrap();
        Fixture {
            _dir: dir,
            bridge_dir,
            socket,
            rx,
            server,
        }
    }

    fn ask(socket: &Path, request: Value) -> Value {
        super::request(socket, &request, Duration::from_secs(3)).unwrap()
    }

    #[test]
    fn ping_answers_the_identity() {
        let f = fixture();
        let mode = fs::metadata(&f.socket).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let answer = ask(&f.socket, json!({"cmd": "ping"}));
        assert_eq!(
            answer,
            json!({
                "ok": true, "name": "dunlin", "pid": 4242, "cwd": "/w",
                "repo_root": "/w/repo", "target": "unstaged changes",
                "slug": "o/r@main/unstaged",
            })
        );
    }

    #[test]
    fn where_answers_the_snapshot() {
        let f = fixture();
        let answer = ask(&f.socket, json!({"cmd": "where"}));
        assert_eq!(answer["ok"], true);
        assert_eq!(answer["mode"], "normal");
        assert_eq!(answer["place"], Value::Null);
        assert_eq!(answer["name"], "dunlin");
        assert!(
            answer["text"]
                .as_str()
                .unwrap()
                .ends_with("Place: none (normal)")
        );
        assert!(f.rx.try_recv().is_err(), "no pi, no driver");
    }

    #[test]
    fn where_with_a_live_bridge_sends_the_driver() {
        let f = fixture();
        // No bridge file: nothing is sent.
        ask(&f.socket, json!({"cmd": "where", "pi": 777}));
        assert!(f.rx.try_recv().is_err());
        fs::write(f.bridge_dir.join("777.json"), "{}").unwrap();
        ask(&f.socket, json!({"cmd": "where", "pi": 777}));
        assert_eq!(f.rx.recv_timeout(Duration::from_secs(3)).unwrap(), 777);
        ask(&f.socket, json!({"cmd": "where", "pi": "777"}));
        assert_eq!(f.rx.recv_timeout(Duration::from_secs(3)).unwrap(), 777);
    }

    #[test]
    fn bad_requests_get_code_2() {
        let f = fixture();
        for request in [
            b"not json\n".to_vec(),
            b"[1, 2]\n".to_vec(),
            b"{\"cmd\": \"dance\"}\n".to_vec(),
        ] {
            let mut stream = UnixStream::connect(&f.socket).unwrap();
            stream.write_all(&request).unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).unwrap();
            let answer: Value = serde_json::from_str(&answer).unwrap();
            assert_eq!(answer["ok"], false, "{request:?}");
            assert_eq!(answer["code"], 2);
        }
    }

    #[test]
    fn a_request_over_1_mib_is_refused() {
        let f = fixture();
        let mut stream = UnixStream::connect(&f.socket).unwrap();
        let big = vec![b'x'; MAX_REQUEST_BYTES + 10];
        // The server may close before it reads all of it, and then the
        // read after the answer gets ECONNRESET.
        let _ = stream.write_all(&big);
        let mut answer = Vec::new();
        let mut chunk = [0u8; 256];
        while let Ok(n @ 1..) = stream.read(&mut chunk) {
            answer.extend_from_slice(&chunk[..n]);
        }
        let answer: Value = serde_json::from_slice(&answer).unwrap();
        assert_eq!(answer["code"], 2);
        assert!(answer["error"].as_str().unwrap().contains("1 MiB"));
    }

    #[test]
    fn stop_removes_the_socket() {
        let mut f = fixture();
        f.server.stop();
        assert!(!f.socket.exists());
        assert!(UnixStream::connect(&f.socket).is_err());
    }
}
