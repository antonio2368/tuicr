use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::*;
use crate::agent::bridges::tests::write_bridge;
use crate::agent::place::PlaceKind;
use crate::agent::place::tests::app_with_lines;
use crate::app::AnnotatedLine;
use crate::handler::{
    dispatch_action, handle_ask_bridge_picker_action, handle_ask_prompt_action,
    handle_command_action,
};
use crate::input::Action;

/// A bridge directory with fake bridges. Each bridge accepts one
/// connection, sends the request it read on `requests`, then runs its
/// script.
struct Bridges {
    dir: tempfile::TempDir,
    requests: mpsc::Receiver<(u32, Value)>,
    tx: mpsc::Sender<(u32, Value)>,
}

impl Bridges {
    fn new() -> Self {
        let (tx, requests) = mpsc::channel();
        let dir = tempfile::tempdir().unwrap();
        crate::agent::registry::ensure_private_dir(dir.path()).unwrap();
        Self { dir, requests, tx }
    }

    fn path(&self) -> PathBuf {
        self.dir.path().to_path_buf()
    }

    fn add(
        &self,
        pid: u32,
        name: &str,
        cwd: &str,
        script: impl FnOnce(&mut UnixStream) + Send + 'static,
    ) {
        let socket = self.dir.path().join(format!("{pid}.sock"));
        let listener = UnixListener::bind(&socket).unwrap();
        write_bridge(self.dir.path(), pid, name, cwd);
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            // A connect without a request is the liveness probe of tuicr.
            let (mut stream, line) = loop {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                if !line.is_empty() {
                    break (stream, line);
                }
            };
            let _ = tx.send((pid, serde_json::from_str(line.trim()).unwrap()));
            script(&mut stream);
        });
    }
}

fn send(stream: &mut UnixStream, value: Value) {
    let mut line = value.to_string();
    line.push('\n');
    stream.write_all(line.as_bytes()).unwrap();
}

fn app_with_bridges(bridges: &Bridges) -> App {
    let mut app = app_with_lines();
    app.agent.bridge_dir = Some(bridges.path());
    app.agent.name = Some("dunlin".to_string());
    app
}

fn diff_row(app: &App, line_idx: usize) -> usize {
    app.line_annotations
        .iter()
        .position(|a| matches!(a, AnnotatedLine::DiffLine { line_idx: l, .. } if *l == line_idx))
        .unwrap()
}

fn message(app: &App) -> String {
    app.message
        .as_ref()
        .map(|m| m.content.clone())
        .unwrap_or_default()
}

fn run_command(app: &mut App, command: &str) {
    app.enter_command_mode();
    app.command_buffer = command.to_string();
    handle_command_action(app, Action::SubmitInput);
}

/// Poll until `done` holds (at most 5 s).
fn poll_until(app: &mut App, done: impl Fn(&App) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done(app) {
        assert!(Instant::now() < deadline, "timed out");
        app.poll_ask_events();
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn answer(state: AnswerState) -> (AgentAnswer, mpsc::Sender<AskEvent>) {
    let (tx, rx) = mpsc::channel();
    let answer = AgentAnswer {
        id: "a000001".to_string(),
        question: "why is this here and not in the module of the parser?".to_string(),
        anchor: AnswerAnchor {
            path: "src/lib.rs".to_string(),
            line: Some(11),
            side: LineSide::New,
            text: Some("\tlet a = 2;".to_string()),
        },
        target: String::new(),
        placement: Placement::Inline,
        place_label: "src/lib.rs:11".to_string(),
        bridge: AnswerBridge {
            pid: 1,
            name: "vega".to_string(),
            cwd: "/repo".to_string(),
        },
        state,
        text: String::new(),
        reason: None,
        asked_at: Local::now(),
        box_cache: Default::default(),
        events: Some(rx),
        connection: None,
    };
    (answer, tx)
}

#[test]
fn the_state_machine_follows_the_events_and_ignores_events_after_done() {
    let mut app = app_with_lines();
    let (first, tx) = answer(AnswerState::Sending);
    app.agent_answers.push(first);
    assert!(app.has_open_questions());

    tx.send(AskEvent::Accepted { queued: true }).unwrap();
    assert!(app.poll_ask_events());
    assert_eq!(app.agent_answers[0].state, AnswerState::Queued);

    // Nothing came and the last redraw is new: no redraw.
    assert!(!app.poll_ask_events());

    tx.send(AskEvent::Started).unwrap();
    tx.send(AskEvent::Partial("It is".to_string())).unwrap();
    assert!(app.poll_ask_events());
    assert_eq!(app.agent_answers[0].state, AnswerState::Answering);
    assert_eq!(app.agent_answers[0].text, "It is");

    tx.send(AskEvent::Answer("It is fine.".to_string()))
        .unwrap();
    tx.send(AskEvent::Partial("late".to_string())).unwrap();
    assert!(app.poll_ask_events());
    let done = &app.agent_answers[0];
    assert_eq!(done.state, AnswerState::Done);
    assert_eq!(done.text, "It is fine.");
    assert!(done.events.is_none(), "the channel is dropped");
    assert_eq!(
        message(&app),
        "pi vega answered: why is this here and not in the module …"
    );
    assert!(!app.has_open_questions());
    assert!(!app.poll_ask_events(), "nothing open, nothing new");

    // Events after done are ignored.
    let done = &mut app.agent_answers[0];
    assert!(!done.apply(AskEvent::Lost("late".to_string())));
    assert!(!done.apply(AskEvent::Partial("late".to_string())));
    assert_eq!(done.state, AnswerState::Done);
    assert_eq!(done.text, "It is fine.");
}

#[test]
fn an_open_question_redraws_only_every_500_ms_when_no_event_comes() {
    let mut app = app_with_lines();
    let (first, tx) = answer(AnswerState::Sent);
    app.agent_answers.push(first);
    app.stamp_agent_answers();
    app.agent_answers_changed();
    app.diff_state.viewport_height = 40;
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);

    // The first poll of an open question draws (the heading starts).
    assert!(app.poll_ask_events_at(at(0)));
    assert!(!app.poll_ask_events_at(at(50)));
    assert!(!app.poll_ask_events_at(at(450)));
    assert!(app.poll_ask_events_at(at(500)), "the elapsed time moves on");
    assert!(!app.poll_ask_events_at(at(550)));

    // An event draws at once and starts the 500 ms again.
    tx.send(AskEvent::Started).unwrap();
    assert!(app.poll_ask_events_at(at(600)));
    assert!(!app.poll_ask_events_at(at(1050)));
    assert!(app.poll_ask_events_at(at(1100)));

    // The box is not on screen: no redraw for the time.
    let box_row = app
        .line_annotations
        .iter()
        .rposition(|a| matches!(a, AnnotatedLine::AgentAnswerLine { .. }))
        .unwrap();
    app.diff_state.scroll_offset = box_row + 1;
    assert!(!app.poll_ask_events_at(at(2000)));
    // In `:answers` the heading of the open question is on screen.
    app.enter_answers_mode();
    assert!(app.poll_ask_events_at(at(2100)));
    app.exit_answers_mode();
    app.diff_state.scroll_offset = 0;

    // Done: no more redraws.
    tx.send(AskEvent::Answer("ok".to_string())).unwrap();
    assert!(app.poll_ask_events_at(at(2150)));
    assert!(!app.poll_ask_events_at(at(5000)));
}

#[test]
fn partial_text_rebuilds_the_box_and_keeps_the_cursor_below() {
    let mut app = app_with_lines();
    let (mut first, tx) = answer(AnswerState::Sent);
    first.anchor.line = Some(10);
    app.agent_answers.push(first);
    app.stamp_agent_answers();
    app.agent_answers_changed();
    let below = diff_row(&app, 3);
    app.diff_state.cursor_line = below;
    let before = app.line_annotations[below].clone();
    let rows = |app: &App| {
        app.line_annotations
            .iter()
            .filter(|a| matches!(a, AnnotatedLine::AgentAnswerLine { .. }))
            .count()
    };
    let rows_before = rows(&app);
    assert!(rows_before > 0, "the box is there");
    tx.send(AskEvent::Partial("one\n\ntwo\n\nthree".to_string()))
        .unwrap();
    assert!(app.poll_ask_events());
    assert!(rows(&app) > rows_before, "the box grew");
    assert_eq!(app.line_annotations[app.diff_state.cursor_line], before);
}

#[test]
fn a_lost_question_and_a_dead_thread_set_the_message() {
    let mut app = app_with_lines();
    let (first, tx) = answer(AnswerState::Sent);
    app.agent_answers.push(first);
    tx.send(AskEvent::Lost("pi quit".to_string())).unwrap();
    assert!(app.poll_ask_events());
    assert_eq!(app.agent_answers[0].state, AnswerState::Lost);
    assert_eq!(app.agent_answers[0].reason.as_deref(), Some("pi quit"));
    assert_eq!(message(&app), "pi vega: lost (pi quit)");

    // The thread ends without a last event.
    let (second, tx) = answer(AnswerState::Reading);
    app.agent_answers.push(second);
    drop(tx);
    assert!(app.poll_ask_events());
    assert_eq!(app.agent_answers[1].state, AnswerState::Lost);
    assert_eq!(message(&app), "pi vega: lost (the connection ended)");
}

#[test]
fn remove_and_clear_drop_the_answers() {
    let mut app = app_with_lines();
    let (first, _tx1) = answer(AnswerState::Sending);
    let (mut second, _tx2) = answer(AnswerState::Done);
    second.id = "a000002".to_string();
    app.agent_answers.push(first);
    app.agent_answers.push(second);
    assert!(app.remove_agent_answer("a000001"));
    assert!(!app.remove_agent_answer("a000001"));
    assert_eq!(app.agent_answers.len(), 1);
    assert_eq!(app.clear_agent_answers(), 1);
    assert!(app.agent_answers.is_empty());
}

#[test]
fn removing_an_open_question_closes_its_connection() {
    let bridges = Bridges::new();
    let (closed_tx, closed_rx) = mpsc::channel();
    bridges.add(std::process::id(), "vega", "/repo", move |stream| {
        send(stream, json!({"ok": true, "queued": false}));
        let mut rest = String::new();
        let n = BufReader::new(&*stream).read_line(&mut rest).unwrap_or(0);
        let _ = closed_tx.send(n);
    });
    let mut app = app_with_bridges(&bridges);
    app.diff_state.cursor_line = diff_row(&app, 2);
    run_command(&mut app, "ask why");
    poll_until(&mut app, |app| {
        app.agent_answers[0].state == AnswerState::Sent
    });
    let id = app.agent_answers[0].id.clone();
    assert!(app.remove_agent_answer(&id));
    assert_eq!(closed_rx.recv_timeout(Duration::from_secs(3)).unwrap(), 0);
}

#[test]
fn dd_on_the_box_of_an_open_question_closes_its_connection() {
    let bridges = Bridges::new();
    let (closed_tx, closed_rx) = mpsc::channel();
    bridges.add(std::process::id(), "vega", "/repo", move |stream| {
        send(stream, json!({"ok": true, "queued": false}));
        let mut rest = String::new();
        let n = BufReader::new(&*stream).read_line(&mut rest).unwrap_or(0);
        let _ = closed_tx.send(n);
    });
    let mut app = app_with_bridges(&bridges);
    app.diff_state.cursor_line = diff_row(&app, 2);
    run_command(&mut app, "ask why");
    poll_until(&mut app, |app| {
        app.agent_answers[0].state == AnswerState::Sent
    });
    let row = app
        .line_annotations
        .iter()
        .position(|a| matches!(a, AnnotatedLine::AgentAnswerLine { row: 1, .. }))
        .expect("the box is shown after the line");
    assert_eq!(row, diff_row(&app, 2) + 2, "right after the asked line");
    app.diff_state.cursor_line = row;
    assert!(app.delete_comment_at_cursor(), "dd removes the answer");
    assert!(app.agent_answers.is_empty());
    assert_eq!(closed_rx.recv_timeout(Duration::from_secs(3)).unwrap(), 0);
    assert!(
        !app.line_annotations
            .iter()
            .any(|a| matches!(a, AnnotatedLine::AgentAnswerLine { .. })),
        "the box is gone"
    );
}

#[test]
fn leader_a_without_a_place_says_so() {
    let bridges = Bridges::new();
    bridges.add(std::process::id(), "vega", "/repo", |_| {});
    let mut app = app_with_bridges(&bridges);
    app.diff_state.cursor_line = usize::MAX;
    app.ask_at_cursor();
    assert_eq!(message(&app), "ask: put the cursor on a diff line");
    assert_eq!(app.input_mode, InputMode::Normal);
    assert!(app.agent.pending_ask.is_none());

    // The file tree has focus: no ask either.
    app.diff_state.cursor_line = diff_row(&app, 2);
    app.focused_panel = FocusedPanel::FileList;
    app.message = None;
    app.ask_at_cursor();
    assert_eq!(message(&app), "ask: put the cursor on a diff line");
}

#[test]
fn no_bridge_says_that_no_pi_runs() {
    let bridges = Bridges::new();
    let mut app = app_with_bridges(&bridges);
    app.diff_state.cursor_line = diff_row(&app, 2);
    app.ask_at_cursor();
    assert_eq!(
        message(&app),
        "ask: no pi session runs (start pi in a terminal)"
    );
    assert_eq!(app.input_mode, InputMode::Normal);
}

#[test]
fn leader_a_opens_the_prompt_and_enter_sends() {
    let bridges = Bridges::new();
    bridges.add(std::process::id(), "vega", "/repo", |stream| {
        send(stream, json!({"ok": true, "queued": false}));
        send(stream, json!({"event": "started"}));
        send(stream, json!({"event": "answer", "text": "Because."}));
    });
    let mut app = app_with_bridges(&bridges);
    app.diff_state.cursor_line = diff_row(&app, 2);
    app.ask_at_cursor();
    assert_eq!(app.input_mode, InputMode::AskPrompt);
    assert_eq!(app.ask_prompt_prefix().as_deref(), Some("ask vega: "));

    for c in "why x".chars() {
        handle_ask_prompt_action(&mut app, Action::InsertChar(c));
    }
    handle_ask_prompt_action(&mut app, Action::DeleteWord);
    handle_ask_prompt_action(&mut app, Action::Paste("this?\n".to_string()));
    assert_eq!(app.ask_prompt_buffer(), Some("why this?"));
    handle_ask_prompt_action(&mut app, Action::SubmitInput);
    assert_eq!(app.input_mode, InputMode::Normal);
    assert!(app.agent.pending_ask.is_none());

    let answer = &app.agent_answers[0];
    assert_eq!(answer.question, "why this?");
    assert_eq!(answer.state, AnswerState::Sending);
    assert_eq!(answer.place_label, "src/lib.rs:11");
    assert_eq!(
        answer.anchor,
        AnswerAnchor {
            path: "src/lib.rs".to_string(),
            line: Some(11),
            side: LineSide::New,
            text: Some("\tlet a = 2;".to_string()),
        }
    );
    assert_eq!(answer.target, crate::agent::place::target_key(&app));
    assert_eq!(answer.bridge.name, "vega");
    assert_eq!(answer.bridge.pid, std::process::id());

    let (_, request) = bridges
        .requests
        .recv_timeout(Duration::from_secs(3))
        .unwrap();
    let id = answer.id.clone();
    assert_eq!(request["cmd"], "ask");
    assert_eq!(request["args"]["id"], id.as_str());
    assert_eq!(request["args"]["client"], "tuicr");
    assert_eq!(request["args"]["from"], "dunlin");
    let text = request["args"]["text"].as_str().unwrap();
    assert!(
        text.starts_with(&format!("[tuicr ask {id}] why this?\n\n")),
        "{text}"
    );
    assert!(text.contains("asked this in tuicr dunlin."));
    assert!(text.contains("\ntuicr dunlin · /repo · working tree\n"));
    assert!(text.contains("Place: src/lib.rs:11 (new side, cursor)"));

    poll_until(&mut app, |app| !app.has_open_questions());
    assert_eq!(app.agent_answers[0].state, AnswerState::Done);
    assert_eq!(app.agent_answers[0].text, "Because.");
    assert_eq!(message(&app), "pi vega answered: why this?");
}

#[test]
fn an_empty_prompt_or_esc_cancels() {
    let bridges = Bridges::new();
    bridges.add(std::process::id(), "vega", "/repo", |_| {});
    let mut app = app_with_bridges(&bridges);
    app.diff_state.cursor_line = diff_row(&app, 2);
    app.ask_at_cursor();
    handle_ask_prompt_action(&mut app, Action::InsertChar(' '));
    handle_ask_prompt_action(&mut app, Action::SubmitInput);
    assert_eq!(app.input_mode, InputMode::Normal);
    assert!(app.agent_answers.is_empty());

    app.ask_at_cursor();
    handle_ask_prompt_action(&mut app, Action::InsertChar('q'));
    handle_ask_prompt_action(&mut app, Action::ExitMode);
    assert_eq!(app.input_mode, InputMode::Normal);
    assert!(app.agent.pending_ask.is_none());
    assert!(app.agent_answers.is_empty());
}

#[test]
fn visual_a_takes_the_selection_and_ends_visual_mode() {
    let bridges = Bridges::new();
    bridges.add(std::process::id(), "vega", "/repo", |_| {});
    let mut app = app_with_bridges(&bridges);
    app.diff_state.cursor_line = diff_row(&app, 0);
    app.enter_visual_mode_at_cursor();
    app.diff_state.cursor_line = diff_row(&app, 3);
    app.extend_visual_to_cursor();

    // `AskAgent` is mode independent: it reads the visual selection.
    dispatch_action(&mut app, Action::AskAgent);
    assert_eq!(app.input_mode, InputMode::AskPrompt);
    assert!(app.visual_selection.is_none(), "visual mode ended");
    let pending = app.agent.pending_ask.as_ref().unwrap();
    assert_eq!(pending.place.kind, PlaceKind::Selection);
    assert_eq!(
        (pending.place.start, pending.place.end),
        (Some(10), Some(12))
    );

    handle_ask_prompt_action(&mut app, Action::InsertChar('?'));
    handle_ask_prompt_action(&mut app, Action::SubmitInput);
    let answer = &app.agent_answers[0];
    assert_eq!(answer.place_label, "src/lib.rs:10-12");
    assert_eq!(answer.anchor.line, Some(12), "the last line of the place");
    assert_eq!(answer.anchor.side, LineSide::New);
}

#[test]
fn ask_command_with_a_question_sends_at_once() {
    let bridges = Bridges::new();
    bridges.add(std::process::id(), "vega", "/repo", |_| {
        std::thread::sleep(Duration::from_millis(200));
    });
    let mut app = app_with_bridges(&bridges);
    app.diff_state.cursor_line = diff_row(&app, 1);
    run_command(&mut app, "ask   foo bar ");
    assert_eq!(app.input_mode, InputMode::Normal);
    assert_eq!(app.agent_answers.len(), 1);
    let answer = &app.agent_answers[0];
    assert_eq!(answer.question, "foo bar");
    assert_eq!(answer.state, AnswerState::Sending);
    assert_eq!(answer.anchor.side, LineSide::Old, "the deleted line");
    assert_eq!(answer.anchor.line, Some(11));

    // Bare `:ask` opens the prompt.
    run_command(&mut app, "ask");
    assert_eq!(app.input_mode, InputMode::AskPrompt);
    assert!(app.command_buffer.is_empty());
}

#[test]
fn the_picker_pins_the_choice() {
    let bridges = Bridges::new();
    let me = std::process::id();
    let parent = std::os::unix::process::parent_id();
    // Neither cwd contains `/repo/src/lib.rs`.
    bridges.add(me.min(parent), "vega", "/elsewhere/a", |_| {});
    bridges.add(me.max(parent), "rigel", "/elsewhere/b", |_| {});
    let mut app = app_with_bridges(&bridges);
    app.diff_state.cursor_line = diff_row(&app, 2);

    app.ask_at_cursor();
    assert_eq!(app.input_mode, InputMode::AskBridgePicker);
    let names: Vec<String> = app
        .agent
        .pending_ask
        .as_ref()
        .unwrap()
        .choices
        .iter()
        .map(|b| b.name.clone())
        .collect();
    assert_eq!(names, vec!["vega", "rigel"], "in pid order");

    handle_ask_bridge_picker_action(&mut app, Action::CursorDown(1));
    handle_ask_bridge_picker_action(&mut app, Action::CursorDown(1));
    handle_ask_bridge_picker_action(&mut app, Action::SubmitInput);
    assert_eq!(app.input_mode, InputMode::AskPrompt);
    assert_eq!(app.ask_prompt_prefix().as_deref(), Some("ask rigel: "));
    let pinned = app.agent.pinned.expect("pinned");
    assert_eq!(pinned.pid, me.max(parent));
    handle_ask_prompt_action(&mut app, Action::ExitMode);

    // The next ask goes to the pin at once.
    app.ask_at_cursor();
    assert_eq!(app.input_mode, InputMode::AskPrompt);
    assert_eq!(app.ask_prompt_prefix().as_deref(), Some("ask rigel: "));
    handle_ask_prompt_action(&mut app, Action::ExitMode);

    // A later driver wins over the pin.
    app.agent.set_driver(me.min(parent));
    app.ask_at_cursor();
    assert_eq!(app.ask_prompt_prefix().as_deref(), Some("ask vega: "));
    handle_ask_prompt_action(&mut app, Action::ExitMode);

    // Esc in the picker cancels.
    app.agent.driver = None;
    app.agent.pinned = None;
    app.ask_at_cursor();
    assert_eq!(app.input_mode, InputMode::AskBridgePicker);
    handle_ask_bridge_picker_action(&mut app, Action::ExitMode);
    assert_eq!(app.input_mode, InputMode::Normal);
    assert!(app.agent.pinned.is_none());
}

#[test]
fn a_pr_without_a_checkout_does_not_match_a_bridge_by_the_tuicr_cwd() {
    let bridges = Bridges::new();
    let cwd = std::env::current_dir().unwrap();
    // The cwd of tuicr contains `<cwd>/src/lib.rs`, but the file of a PR
    // without a checkout is not there.
    bridges.add(1, "vega", &cwd.to_string_lossy(), |_| {});
    bridges.add(2, "rigel", "/elsewhere", |_| {});
    let mut app = app_with_bridges(&bridges);
    app.vcs_info.root_path = PathBuf::from("forge:github.com/o/r");
    app.diff_source = crate::agent::place::tests::pr_source("1a2b3c4d5e6f");
    app.diff_state.cursor_line = diff_row(&app, 2);

    app.ask_at_cursor();
    assert_eq!(app.input_mode, InputMode::AskBridgePicker);
}

#[test]
fn the_picker_with_a_question_sends_after_the_pick() {
    let bridges = Bridges::new();
    let me = std::process::id();
    let parent = std::os::unix::process::parent_id();
    bridges.add(me.min(parent), "vega", "/elsewhere/a", |_| {});
    bridges.add(me.max(parent), "rigel", "/elsewhere/b", |_| {});
    let mut app = app_with_bridges(&bridges);
    app.diff_state.cursor_line = diff_row(&app, 2);
    run_command(&mut app, "ask foo");
    assert_eq!(app.input_mode, InputMode::AskBridgePicker);
    handle_ask_bridge_picker_action(&mut app, Action::SubmitInput);
    assert_eq!(app.input_mode, InputMode::Normal);
    assert_eq!(app.agent_answers.len(), 1);
    assert_eq!(app.agent_answers[0].bridge.name, "vega");
    assert_eq!(app.agent_answers[0].question, "foo");
}

#[test]
fn the_answers_survive_a_rebuild_and_stay_out_of_the_session() {
    let mut app = app_with_lines();
    let (first, _tx) = answer(AnswerState::Done);
    app.agent_answers.push(first);
    app.rebuild_annotations();
    assert_eq!(app.agent_answers.len(), 1);
    assert_eq!(app.session.comment_count(), 0);
}

#[test]
fn the_short_question_is_cut_to_40_cells() {
    let (mut answer, _tx) = answer(AnswerState::Done);
    answer.question = " short ".to_string();
    assert_eq!(answer.short_question(), "short");
    answer.question = "x".repeat(50);
    assert_eq!(answer.short_question(), format!("{}…", "x".repeat(39)));
}
