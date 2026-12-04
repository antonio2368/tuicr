//! One question to a pi bridge (docs/AGENT_ASK.md section 5): the question
//! ID, the message text, and the client thread that sends the question and
//! forwards what the bridge writes back.

use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use serde_json::{Value, json};

/// How long the bridge may take to write its first line. Later lines have
/// no limit: the agent may work for minutes.
pub const FIRST_LINE_TIMEOUT: Duration = Duration::from_secs(3);

/// A new question ID: `a` + 6 random hex digits.
pub fn new_question_id() -> String {
    let random = uuid::Uuid::new_v4().as_u128() as u32 & 0x00ff_ffff;
    format!("a{random:06x}")
}

/// `[tuicr ask <id>]`: the bridge finds the answer by this marker.
pub fn marker(id: &str) -> String {
    format!("[tuicr ask {id}]")
}

/// The user message in pi: the marker and the question, a note on where the
/// answer goes, then the readable text of the place.
pub fn message_text(id: &str, question: &str, tuicr_name: &str, readable: &str) -> String {
    let who = if tuicr_name.is_empty() {
        "tuicr".to_string()
    } else {
        format!("tuicr {tuicr_name}")
    };
    format!(
        "{} {}\n\n(The user asked this in {who}. The text that you write in the chat is the answer: \
         tuicr shows it under the line.)\n\n{readable}",
        marker(id),
        question.trim()
    )
}

/// The request line (without the newline).
pub fn ask_request(id: &str, text: &str, from: &str) -> Value {
    json!({
        "cmd": "ask",
        "args": {"id": id, "text": text, "client": "tuicr", "from": from},
    })
}

/// What the client thread reads from the bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskEvent {
    /// `{"ok": true, "queued"}`: the bridge took the question.
    Accepted { queued: bool },
    /// `{"event": "started"}`: the agent reads the question.
    Started,
    /// `{"event": "partial", "text"}`: the whole answer so far.
    Partial(String),
    /// `{"event": "answer", "text"}`.
    Answer(String),
    /// `{"event": "lost", "reason"}`, `{"ok": false, "error"}`, a connection
    /// error, a timeout or an end before the answer.
    Lost(String),
}

/// Parse the first line: the answer to the ask request.
#[cfg_attr(not(unix), allow(dead_code))]
fn first_event(value: &Value) -> AskEvent {
    if value.get("ok").and_then(Value::as_bool) == Some(true) {
        AskEvent::Accepted {
            queued: value
                .get("queued")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    } else {
        let error = value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("the bridge refused the question");
        // A bridge from before the tuicr client accepts only `[nvtour ask ...]`.
        if error.contains("must start with the marker") {
            return AskEvent::Lost(
                "the pi bridge is too old for tuicr: run /reload in that pi".to_string(),
            );
        }
        AskEvent::Lost(format!("refused: {error}"))
    }
}

/// Parse a later line. Unknown events are `None`.
#[cfg_attr(not(unix), allow(dead_code))]
fn later_event(value: &Value) -> Option<AskEvent> {
    let text = || {
        value
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    match value.get("event").and_then(Value::as_str)? {
        "started" => Some(AskEvent::Started),
        "partial" => Some(AskEvent::Partial(text())),
        "answer" => Some(AskEvent::Answer(text())),
        "lost" => Some(AskEvent::Lost(
            value
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("the bridge lost the question")
                .to_string(),
        )),
        _ => None,
    }
}

#[cfg(unix)]
pub use unix::Connection;

#[cfg(unix)]
mod unix {
    use super::*;
    use std::io::{BufRead, BufReader, ErrorKind, Write};
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::sync::mpsc::Sender;
    use std::sync::{Arc, Mutex};

    #[derive(Debug, Default)]
    struct Shared {
        closed: bool,
        stream: Option<UnixStream>,
    }

    /// The connection of one open question (the main thread's handle).
    /// [`Connection::close`] or drop shuts the stream down, so the client
    /// thread ends and the bridge sees the close.
    #[derive(Debug, Default)]
    pub struct Connection {
        shared: Arc<Mutex<Shared>>,
    }

    impl Connection {
        pub fn close(&self) {
            let mut shared = lock(&self.shared);
            shared.closed = true;
            if let Some(stream) = shared.stream.take() {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
    }

    impl Drop for Connection {
        fn drop(&mut self) {
            self.close();
        }
    }

    fn lock(shared: &Mutex<Shared>) -> std::sync::MutexGuard<'_, Shared> {
        shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The thread's side of the connection. Drop forgets the stream.
    struct ThreadSide(Arc<Mutex<Shared>>);

    impl ThreadSide {
        fn is_closed(&self) -> bool {
            lock(&self.0).closed
        }

        /// Keep a clone of `stream` for [`Connection::close`]. False when
        /// the question was dropped already.
        fn register(&self, stream: &UnixStream) -> bool {
            let mut shared = lock(&self.0);
            if shared.closed {
                return false;
            }
            shared.stream = stream.try_clone().ok();
            true
        }
    }

    impl Drop for ThreadSide {
        fn drop(&mut self) {
            lock(&self.0).stream = None;
        }
    }

    pub(super) fn spawn(
        socket: PathBuf,
        request: Value,
        first_line_timeout: Duration,
    ) -> (Receiver<AskEvent>, Connection) {
        let (tx, rx) = mpsc::channel();
        let connection = Connection::default();
        let side = ThreadSide(Arc::clone(&connection.shared));
        let spawned = std::thread::Builder::new()
            .name("tuicr-ask".to_string())
            .spawn({
                let tx = tx.clone();
                move || run(&socket, &request, first_line_timeout, &tx, &side)
            });
        if let Err(e) = spawned {
            let _ = tx.send(AskEvent::Lost(format!("cannot start a thread: {e}")));
        }
        (rx, connection)
    }

    fn run(
        socket: &std::path::Path,
        request: &Value,
        first_line_timeout: Duration,
        tx: &Sender<AskEvent>,
        connection: &ThreadSide,
    ) {
        let lost = |reason: String| {
            if !connection.is_closed() {
                let _ = tx.send(AskEvent::Lost(reason));
            }
        };
        let mut stream = match UnixStream::connect(socket) {
            Ok(stream) => stream,
            Err(e) => return lost(format!("cannot connect to the pi session: {e}")),
        };
        if !connection.register(&stream) {
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
        let mut line = request.to_string();
        line.push('\n');
        let _ = stream.set_write_timeout(Some(first_line_timeout));
        if let Err(e) = stream
            .write_all(line.as_bytes())
            .and_then(|()| stream.flush())
        {
            return lost(format!("cannot send the question: {e}"));
        }
        let _ = stream.set_read_timeout(Some(first_line_timeout));
        let mut reader = BufReader::new(&stream);
        let mut buf = String::new();
        match reader.read_line(&mut buf) {
            Ok(0) => return lost("the pi session closed the connection".to_string()),
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return lost(format!(
                    "no answer from the pi session within {} s",
                    first_line_timeout.as_secs_f32()
                ));
            }
            Err(e) => return lost(format!("cannot read from the pi session: {e}")),
        }
        let first = match serde_json::from_str::<Value>(buf.trim()) {
            Ok(value) => first_event(&value),
            Err(e) => AskEvent::Lost(format!("bad answer from the pi session: {e}")),
        };
        let accepted = matches!(first, AskEvent::Accepted { .. });
        if tx.send(first).is_err() || !accepted {
            return;
        }
        // The agent may take minutes.
        let _ = stream.set_read_timeout(None);
        loop {
            buf.clear();
            match reader.read_line(&mut buf) {
                Ok(0) => {
                    return lost("the pi session closed the connection before the answer".into());
                }
                Ok(_) => {}
                Err(e) => return lost(format!("cannot read from the pi session: {e}")),
            }
            let Ok(value) = serde_json::from_str::<Value>(buf.trim()) else {
                continue;
            };
            let Some(event) = later_event(&value) else {
                continue;
            };
            let last = matches!(event, AskEvent::Answer(_) | AskEvent::Lost(_));
            if tx.send(event).is_err() || last {
                return;
            }
        }
    }
}

/// Without Unix sockets there is no connection.
#[cfg(not(unix))]
#[derive(Debug, Default)]
pub struct Connection;

#[cfg(not(unix))]
impl Connection {
    pub fn close(&self) {}
}

/// Send the question `request` to the bridge at `socket` on a new thread.
/// The events come on the receiver; the last one is `Answer` or `Lost`.
pub fn spawn_client(
    socket: std::path::PathBuf,
    request: Value,
    first_line_timeout: Duration,
) -> (Receiver<AskEvent>, Connection) {
    #[cfg(unix)]
    {
        unix::spawn(socket, request, first_line_timeout)
    }
    #[cfg(not(unix))]
    {
        let _ = (socket, request, first_line_timeout);
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(AskEvent::Lost("the ask needs a Unix system".to_string()));
        (rx, Connection)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_bridge_refusal_says_to_reload_pi() {
        let old = serde_json::json!({"ok": false, "code": 2,
            "error": "the text must start with the marker of its ID and have a question"});
        match first_event(&old) {
            AskEvent::Lost(reason) => assert!(reason.contains("/reload"), "{reason}"),
            other => panic!("{other:?}"),
        }
        let other = serde_json::json!({"ok": false, "error": "question a1 is open already"});
        match first_event(&other) {
            AskEvent::Lost(reason) => assert_eq!(reason, "refused: question a1 is open already"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_id_is_a_and_six_hex_digits() {
        for _ in 0..50 {
            let id = new_question_id();
            assert_eq!(id.len(), 7, "{id}");
            assert!(id.starts_with('a'));
            assert!(
                id[1..]
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            );
        }
    }

    #[test]
    fn the_message_starts_with_the_marker() {
        let readable =
            "tuicr dunlin · /repo · working tree\nPlace: src/lib.rs:11 (new side, cursor)";
        let text = message_text("a1b2c3d", "  why this?  ", "dunlin", readable);
        assert!(
            text.starts_with("[tuicr ask a1b2c3d] why this?\n\n"),
            "{text}"
        );
        assert!(text.contains("(The user asked this in tuicr dunlin. The text that you write"));
        assert!(text.ends_with(&format!("\n\n{readable}")));

        let unnamed = message_text("a000000", "q", "", "x");
        assert!(unnamed.contains("asked this in tuicr. "));
    }

    #[test]
    fn the_request_names_the_client() {
        let request = ask_request("a1b2c3d", "[tuicr ask a1b2c3d] q", "dunlin");
        assert_eq!(request["cmd"], "ask");
        assert_eq!(request["args"]["id"], "a1b2c3d");
        assert_eq!(request["args"]["client"], "tuicr");
        assert_eq!(request["args"]["from"], "dunlin");
        assert_eq!(request["args"]["text"], "[tuicr ask a1b2c3d] q");
    }
}

#[cfg(all(test, unix))]
mod client_tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::time::Instant;

    /// A fake bridge: accept one connection, read the request, send it on
    /// a channel, then run `script` on the stream.
    fn fake_bridge(
        script: impl FnOnce(&mut UnixStream) + Send + 'static,
    ) -> (tempfile::TempDir, PathBuf, Receiver<Value>) {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("bridge.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let _ = tx.send(serde_json::from_str(line.trim()).unwrap());
            script(&mut stream);
        });
        (dir, socket, rx)
    }

    fn send(stream: &mut UnixStream, value: Value) {
        let mut line = value.to_string();
        line.push('\n');
        stream.write_all(line.as_bytes()).unwrap();
    }

    /// All events until the channel closes (at most 5 s).
    fn collect(rx: &Receiver<AskEvent>) -> Vec<AskEvent> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut events = Vec::new();
        while let Ok(event) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            events.push(event);
        }
        events
    }

    fn request() -> Value {
        ask_request("a1b2c3d", "[tuicr ask a1b2c3d] q", "dunlin")
    }

    #[test]
    fn the_events_of_an_answer_come_in_order() {
        let (_dir, socket, requests) = fake_bridge(|stream| {
            send(
                stream,
                json!({"ok": true, "id": "a1b2c3d", "queued": false}),
            );
            send(stream, json!({"event": "started", "id": "a1b2c3d"}));
            stream.write_all(b"garbage\n").unwrap();
            send(stream, json!({"event": "unknown"}));
            send(stream, json!({"event": "partial", "text": "It is"}));
            send(
                stream,
                json!({"event": "answer", "text": "It is fine.", "id": "a1b2c3d"}),
            );
        });
        let (rx, _conn) = spawn_client(socket, request(), FIRST_LINE_TIMEOUT);
        assert_eq!(
            collect(&rx),
            vec![
                AskEvent::Accepted { queued: false },
                AskEvent::Started,
                AskEvent::Partial("It is".to_string()),
                AskEvent::Answer("It is fine.".to_string()),
            ]
        );
        let sent = requests.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(sent, request());
    }

    #[test]
    fn queued_true_is_reported() {
        let (_dir, socket, _requests) = fake_bridge(|stream| {
            send(stream, json!({"ok": true, "id": "a1b2c3d", "queued": true}));
            send(stream, json!({"event": "lost", "reason": "pi quit"}));
        });
        let (rx, _conn) = spawn_client(socket, request(), FIRST_LINE_TIMEOUT);
        assert_eq!(
            collect(&rx),
            vec![
                AskEvent::Accepted { queued: true },
                AskEvent::Lost("pi quit".to_string())
            ]
        );
    }

    #[test]
    fn a_refusal_is_lost_with_the_error() {
        let (_dir, socket, _requests) = fake_bridge(|stream| {
            send(
                stream,
                json!({"ok": false, "code": 2, "error": "question a1b2c3d is open already"}),
            );
        });
        let (rx, _conn) = spawn_client(socket, request(), FIRST_LINE_TIMEOUT);
        assert_eq!(
            collect(&rx),
            vec![AskEvent::Lost(
                "refused: question a1b2c3d is open already".to_string()
            )]
        );
    }

    #[test]
    fn no_first_line_in_time_is_lost() {
        let (_dir, socket, _requests) = fake_bridge(|_stream| {
            std::thread::sleep(Duration::from_secs(2));
        });
        let started = Instant::now();
        let (rx, _conn) = spawn_client(socket, request(), Duration::from_millis(100));
        let events = collect(&rx);
        assert!(started.elapsed() < Duration::from_secs(2));
        match events.as_slice() {
            [AskEvent::Lost(reason)] => assert!(reason.contains("no answer"), "{reason}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_end_before_the_answer_is_lost() {
        let (_dir, socket, _requests) = fake_bridge(|stream| {
            send(stream, json!({"ok": true, "queued": false}));
            send(stream, json!({"event": "partial", "text": "half"}));
        });
        let (rx, _conn) = spawn_client(socket, request(), FIRST_LINE_TIMEOUT);
        let events = collect(&rx);
        assert_eq!(events.len(), 3, "{events:?}");
        match &events[2] {
            AskEvent::Lost(reason) => assert!(reason.contains("before the answer"), "{reason}"),
            other => panic!("{other:?}"),
        }

        // A close without any line.
        let (_dir, socket, _requests) = fake_bridge(|_stream| {});
        let (rx, _conn) = spawn_client(socket, request(), FIRST_LINE_TIMEOUT);
        assert!(matches!(collect(&rx).as_slice(), [AskEvent::Lost(_)]));
    }

    #[test]
    fn a_missing_socket_is_lost() {
        let dir = tempfile::tempdir().unwrap();
        let (rx, _conn) = spawn_client(dir.path().join("none.sock"), request(), FIRST_LINE_TIMEOUT);
        match collect(&rx).as_slice() {
            [AskEvent::Lost(reason)] => assert!(reason.contains("cannot connect"), "{reason}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn close_ends_the_connection_without_an_event() {
        let (done_tx, done_rx) = mpsc::channel();
        let (_dir, socket, requests) = fake_bridge(move |stream| {
            send(stream, json!({"ok": true, "queued": false}));
            // The bridge sees the close as an end of the stream.
            let mut rest = String::new();
            let n = BufReader::new(&*stream).read_line(&mut rest).unwrap_or(0);
            let _ = done_tx.send(n);
        });
        let (rx, conn) = spawn_client(socket, request(), FIRST_LINE_TIMEOUT);
        requests.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(3)).unwrap(),
            AskEvent::Accepted { queued: false }
        );
        conn.close();
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(3)).unwrap(), 0);
        assert!(collect(&rx).is_empty(), "no lost event after a close");
    }
}
