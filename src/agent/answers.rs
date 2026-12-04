//! The questions to pi and their answers (docs/AGENT_ASK.md sections 5 and
//! 7): the data model, the state machine, and the `App` side of the ask
//! (the keys, the bridge picker, the prompt and the poll of the events).
//!
//! The answers are `App::agent_answers`, in memory only: they are not in the
//! review session, so they are never saved, exported or submitted, and a
//! reload (`:e`) keeps them.

use std::cell::RefCell;
use std::path::Path;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};

use super::answer_box::BoxCache;
use super::ask::{self, AskEvent, Connection};
use super::bridges::{self, Bridge, Choice};
use super::place::{self, Identity, Place};
use crate::app::{App, FocusedPanel, InputMode};
use crate::model::LineSide;

/// The state of a question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerState {
    /// Connecting and sending; no line from the bridge yet.
    Sending,
    /// The bridge took it, and it waits until the agent is idle.
    Queued,
    /// The bridge took it, and pi got it at once.
    Sent,
    /// The agent reads the question (`started`).
    Reading,
    /// The answer comes (`partial`).
    Answering,
    /// The whole answer is in `text`.
    Done,
    /// No answer; the reason is in `reason`.
    Lost,
}

impl AnswerState {
    /// True while the connection is open (no answer, not lost).
    pub fn is_open(self) -> bool {
        !matches!(self, AnswerState::Done | AnswerState::Lost)
    }

    pub fn label(self) -> &'static str {
        match self {
            AnswerState::Sending => "sending",
            AnswerState::Queued => "queued",
            AnswerState::Sent => "sent",
            AnswerState::Reading => "reading",
            AnswerState::Answering => "answering",
            AnswerState::Done => "done",
            AnswerState::Lost => "lost",
        }
    }
}

/// Where an answer is shown: after the last line of the place, on its side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerAnchor {
    /// The display path of the file (as in `Place::file`).
    pub path: String,
    /// The last line of the place on `side`; `None` for a place that is the
    /// file only (or a hunk header).
    pub line: Option<u32>,
    /// The side of `line` (`New` when the place is the file only).
    pub side: LineSide,
    /// The source text of `line` when the question was asked. A box is
    /// shown only while the line has this text (see [`Placement`]).
    pub text: Option<String>,
}

impl AnswerAnchor {
    pub fn of_place(place: &Place) -> Self {
        let line = place.side.and(place.end);
        Self {
            path: place.file.clone(),
            line,
            side: if line.is_some() {
                place.side.unwrap_or(LineSide::New)
            } else {
                LineSide::New
            },
            text: line.and(place.end_text.clone()),
        }
    }
}

/// Whether the box of an answer can be shown. Set at each build of the
/// annotations (`App::prepare_answer_index`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Placement {
    /// Same target, and the anchor line is in the diff with the same text
    /// (or the answer is about the file only): a box after the anchor row.
    #[default]
    Inline,
    /// The anchor line is not in the diff (no such file, the line in no
    /// hunk and not in expanded context).
    NotInDiff,
    /// Another review target (another target, PR head or commit
    /// selection), or the anchor line has another text now: a box would
    /// sit under the wrong line.
    Changed,
}

/// The pi session that got the question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnswerBridge {
    pub pid: u32,
    /// The star (`vega`).
    pub name: String,
    pub cwd: String,
}

/// One question and its answer.
#[derive(Debug)]
pub struct AgentAnswer {
    /// `a` + 6 hex digits, the marker ID.
    pub id: String,
    pub question: String,
    pub anchor: AnswerAnchor,
    /// [`place::target_key`] when the question was asked.
    pub target: String,
    pub placement: Placement,
    /// `src/app.rs:120-124`.
    pub place_label: String,
    pub bridge: AnswerBridge,
    pub state: AnswerState,
    /// The answer so far (the whole answer when `Done`).
    pub text: String,
    /// Why it is `Lost`.
    pub reason: Option<String>,
    pub asked_at: DateTime<Local>,
    /// The rows of the box (see `answer_box::BoxCache`).
    pub(crate) box_cache: RefCell<Option<BoxCache>>,
    events: Option<Receiver<AskEvent>>,
    connection: Option<Connection>,
}

impl AgentAnswer {
    /// Apply one event. Events after `Done`/`Lost` are ignored. Returns true
    /// when something changed (then the rows of the box are built again).
    pub fn apply(&mut self, event: AskEvent) -> bool {
        let changed = self.apply_event(event);
        if changed {
            self.drop_box_cache();
        }
        changed
    }

    /// Drop the rows of the box (the text, the state or the theme changed).
    pub fn drop_box_cache(&self) {
        self.box_cache.take();
    }

    /// Set the text, as an event would (tests).
    #[cfg(test)]
    pub(crate) fn set_text(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.drop_box_cache();
    }

    fn apply_event(&mut self, event: AskEvent) -> bool {
        if !self.state.is_open() {
            return false;
        }
        let before = (self.state, self.text.len());
        match event {
            AskEvent::Accepted { queued } => {
                if self.state == AnswerState::Sending {
                    self.state = if queued {
                        AnswerState::Queued
                    } else {
                        AnswerState::Sent
                    };
                }
            }
            AskEvent::Started => {
                if matches!(
                    self.state,
                    AnswerState::Sending | AnswerState::Queued | AnswerState::Sent
                ) {
                    self.state = AnswerState::Reading;
                }
            }
            AskEvent::Partial(text) => {
                self.state = AnswerState::Answering;
                let changed = self.text != text;
                self.text = text;
                if changed {
                    return true;
                }
            }
            AskEvent::Answer(text) => {
                self.state = AnswerState::Done;
                self.text = text;
                self.close();
                return true;
            }
            AskEvent::Lost(reason) => {
                self.state = AnswerState::Lost;
                self.reason = Some(reason);
                self.close();
                return true;
            }
        }
        before != (self.state, self.text.len())
    }

    /// Drop the channel and close the connection (the bridge sees the
    /// close). The state stays as it is.
    pub fn close(&mut self) {
        self.events = None;
        if let Some(connection) = self.connection.take() {
            connection.close();
        }
    }

    /// An answer with no connection, for tests of the boxes and the list.
    #[cfg(test)]
    pub(crate) fn for_test(
        id: &str,
        question: &str,
        anchor: AnswerAnchor,
        state: AnswerState,
        text: &str,
    ) -> Self {
        Self {
            id: id.to_string(),
            question: question.to_string(),
            place_label: match anchor.line {
                Some(line) => format!("{}:{line}", anchor.path),
                None => anchor.path.clone(),
            },
            anchor,
            target: String::new(),
            placement: Placement::Inline,
            bridge: AnswerBridge {
                pid: 1,
                name: "vega".to_string(),
                cwd: "/repo".to_string(),
            },
            state,
            text: text.to_string(),
            reason: None,
            asked_at: Local::now(),
            box_cache: RefCell::default(),
            events: None,
            connection: None,
        }
    }

    /// Apply all events that came. Returns true when something changed.
    fn drain(&mut self) -> bool {
        let mut changed = false;
        loop {
            let Some(events) = &self.events else {
                return changed;
            };
            match events.try_recv() {
                Ok(event) => changed |= self.apply(event),
                Err(TryRecvError::Empty) => return changed,
                Err(TryRecvError::Disconnected) => {
                    // The thread ended without a last event.
                    changed |= self.apply(AskEvent::Lost("the connection ended".to_string()));
                    self.close();
                    return changed;
                }
            }
        }
    }
}

/// An ask between the key press and the send: the place taken at the key
/// press, and the bridge once it is chosen.
#[derive(Debug, Clone)]
pub struct PendingAsk {
    pub place: Place,
    /// The mode name at the key press (for the readable text).
    pub mode: String,
    /// The question of `:ask <question>`; `None` opens the prompt.
    pub question: Option<String>,
    /// The chosen bridge (`None` while the picker is open).
    pub bridge: Option<Bridge>,
    /// The bridges in the picker, in pid order.
    pub choices: Vec<Bridge>,
    pub selected: usize,
    /// The text of the prompt.
    pub buffer: String,
}

/// `text` cut to `max` characters, with `…` when it was longer.
pub fn cut(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    let out: String = text.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", out.trim_end())
}

/// How long the bridge may take for its first line.
const FIRST_LINE_TIMEOUT: Duration = ask::FIRST_LINE_TIMEOUT;

/// While a question is open and no event comes, the screen is drawn again
/// this often (the elapsed time in the box heading).
pub const OPEN_REDRAW_INTERVAL: Duration = Duration::from_millis(500);

impl App {
    /// `<leader>a`: ask about the place under the cursor (diff focus only).
    pub fn ask_at_cursor(&mut self) {
        let place =
            if self.input_mode == InputMode::Normal && self.focused_panel == FocusedPanel::Diff {
                place::place(self)
            } else {
                None
            };
        self.ask_about(place, None);
    }

    /// `a` in visual mode: ask about the selection; visual mode ends.
    pub fn ask_from_visual(&mut self) {
        let place = place::place(self);
        self.exit_visual_mode();
        self.ask_about(place, None);
    }

    /// Start an ask about `place` (taken at the key press): choose the
    /// bridge (or open the picker), then open the prompt, or send
    /// `question` at once when it is given.
    pub fn ask_about(&mut self, place: Option<Place>, question: Option<String>) {
        let Some(place) = place else {
            self.set_warning("ask: put the cursor on a diff line");
            return;
        };
        let question = question.filter(|q| !q.trim().is_empty());
        let live = match self
            .agent
            .bridges_dir()
            .map(|dir| bridges::live_bridges(&dir))
        {
            Some(Ok(live)) => live,
            Some(Err(e)) => {
                self.set_warning(format!("ask: {e}"));
                return;
            }
            None => Vec::new(),
        };
        // Without a local checkout (PR mode) no path is known: the cwd
        // rule of the choice is skipped.
        let file = place
            .checkout
            .as_deref()
            .map(|root| Path::new(root).join(&place.file));
        let mut pending = PendingAsk {
            mode: place::mode_name(self).to_string(),
            place,
            question,
            bridge: None,
            choices: Vec::new(),
            selected: 0,
            buffer: String::new(),
        };
        match bridges::choose(&live, self.agent.driver, self.agent.pinned, file.as_deref()) {
            Choice::None => {
                self.set_warning("ask: no pi session runs (start pi in a terminal)");
            }
            Choice::Ambiguous(choices) => {
                pending.choices = choices;
                self.agent.pending_ask = Some(pending);
                self.input_mode = InputMode::AskBridgePicker;
            }
            Choice::Bridge(bridge) => {
                pending.bridge = Some(bridge);
                self.continue_ask(pending);
            }
        }
    }

    /// The bridge is chosen: send the given question, or open the prompt.
    fn continue_ask(&mut self, mut pending: PendingAsk) {
        if let Some(question) = pending.question.take() {
            self.input_mode = InputMode::Normal;
            self.send_question(pending, question);
        } else {
            self.agent.pending_ask = Some(pending);
            self.input_mode = InputMode::AskPrompt;
        }
    }

    /// `ask vega: ` while the prompt is open.
    pub fn ask_prompt_prefix(&self) -> Option<String> {
        let pending = self.agent.pending_ask.as_ref()?;
        let bridge = pending.bridge.as_ref()?;
        Some(format!("ask {}: ", bridge.display_name()))
    }

    /// The text of the open prompt.
    pub fn ask_prompt_buffer(&self) -> Option<&str> {
        self.agent.pending_ask.as_ref().map(|p| p.buffer.as_str())
    }

    pub fn ask_prompt_buffer_mut(&mut self) -> Option<&mut String> {
        self.agent.pending_ask.as_mut().map(|p| &mut p.buffer)
    }

    /// `Enter` in the prompt: send it; an empty text cancels.
    pub fn submit_ask_prompt(&mut self) {
        let Some(mut pending) = self.agent.pending_ask.take() else {
            self.input_mode = InputMode::Normal;
            return;
        };
        self.input_mode = InputMode::Normal;
        let question = std::mem::take(&mut pending.buffer).trim().to_string();
        if question.is_empty() || pending.bridge.is_none() {
            return;
        }
        self.send_question(pending, question);
    }

    /// `Esc` in the prompt or the picker.
    pub fn cancel_ask(&mut self) {
        self.agent.pending_ask = None;
        self.input_mode = InputMode::Normal;
    }

    /// `j`/`k` in the bridge picker.
    pub fn move_ask_picker(&mut self, delta: isize) {
        let Some(pending) = self.agent.pending_ask.as_mut() else {
            return;
        };
        let len = pending.choices.len();
        if len == 0 {
            return;
        }
        pending.selected = pending.selected.saturating_add_signed(delta).min(len - 1);
    }

    /// `Enter` in the bridge picker: pick and pin the bridge, then go on.
    pub fn confirm_ask_picker(&mut self) {
        let Some(mut pending) = self.agent.pending_ask.take() else {
            self.input_mode = InputMode::Normal;
            return;
        };
        let Some(bridge) = pending.choices.get(pending.selected).cloned() else {
            self.cancel_ask();
            return;
        };
        self.agent.pin(bridge.pid);
        pending.bridge = Some(bridge);
        pending.choices.clear();
        self.continue_ask(pending);
    }

    fn send_question(&mut self, pending: PendingAsk, question: String) {
        let Some(bridge) = pending.bridge else {
            return;
        };
        let mut id = ask::new_question_id();
        while self.agent_answers.iter().any(|a| a.id == id) {
            id = ask::new_question_id();
        }
        let name = self.agent.name.clone().unwrap_or_default();
        let cwd = std::env::current_dir().unwrap_or_default();
        // The readable text does not show the slug.
        let identity = Identity::new(self, &name, std::process::id(), &cwd, String::new());
        let readable = place::readable_text(&identity, Some(&pending.place), &pending.mode);
        let text = ask::message_text(&id, &question, &name, &readable);
        let request = ask::ask_request(&id, &text, &name);
        let (events, connection) =
            ask::spawn_client(bridge.socket.clone(), request, FIRST_LINE_TIMEOUT);
        let bridge_name = bridge.display_name();
        self.agent_answers.push(AgentAnswer {
            id,
            question,
            anchor: AnswerAnchor::of_place(&pending.place),
            target: place::target_key(self),
            placement: Placement::Inline,
            place_label: pending.place.label(),
            bridge: AnswerBridge {
                pid: bridge.pid,
                name: bridge_name.clone(),
                cwd: bridge.cwd.clone(),
            },
            state: AnswerState::Sending,
            text: String::new(),
            reason: None,
            asked_at: Local::now(),
            box_cache: RefCell::default(),
            events: Some(events),
            connection: Some(connection),
        });
        self.agent_answers_changed();
        self.set_message(format!("ask: sent to pi {bridge_name}"));
    }

    /// True while a question waits for its answer.
    pub fn has_open_questions(&self) -> bool {
        self.agent_answers.iter().any(|a| a.state.is_open())
    }

    /// True when the elapsed time of an open question is on screen: in
    /// `:answers`, or when a row of an open question's box is in the view.
    fn open_question_on_screen(&self) -> bool {
        if self.input_mode == InputMode::Answers {
            return true;
        }
        let top = self.diff_state.scroll_offset;
        let end = top
            .saturating_add(self.diff_state.viewport_height.max(1))
            .min(self.line_annotations.len());
        self.line_annotations
            .get(top..end)
            .unwrap_or_default()
            .iter()
            .any(|annotation| {
                matches!(annotation, crate::app::AnnotatedLine::AgentAnswerLine { answer_idx, .. }
                    if self.agent_answers.get(*answer_idx).is_some_and(|a| a.state.is_open()))
            })
    }

    /// Apply the events of all open questions. Returns true when the screen
    /// must be drawn again: an event changed something, or the box of an
    /// open question is on screen and the last redraw for it is
    /// [`OPEN_REDRAW_INTERVAL`] old (the elapsed time in the heading moves
    /// on).
    pub fn poll_ask_events(&mut self) -> bool {
        self.poll_ask_events_at(Instant::now())
    }

    /// [`App::poll_ask_events`] at the time `now` (tests set it).
    pub fn poll_ask_events_at(&mut self, now: Instant) -> bool {
        let mut changed = false;
        let mut finished: Vec<usize> = Vec::new();
        for (idx, answer) in self.agent_answers.iter_mut().enumerate() {
            let was_open = answer.state.is_open();
            if answer.drain() {
                changed = true;
                if was_open && !answer.state.is_open() {
                    finished.push(idx);
                }
            }
        }
        for idx in finished {
            let answer = &self.agent_answers[idx];
            match answer.state {
                AnswerState::Done => {
                    let message = format!(
                        "pi {} answered: {}",
                        answer.bridge.name,
                        cut(&answer.question, 40)
                    );
                    self.set_message(message);
                }
                _ => {
                    let message = format!(
                        "pi {}: lost ({})",
                        answer.bridge.name,
                        answer.reason.as_deref().unwrap_or("no reason")
                    );
                    self.set_warning(message);
                }
            }
        }
        if changed {
            self.agent_answers_changed();
            self.agent.last_answer_redraw = Some(now);
            return true;
        }
        if !self.has_open_questions() {
            self.agent.last_answer_redraw = None;
            return false;
        }
        if !self.open_question_on_screen() {
            return false;
        }
        match self.agent.last_answer_redraw {
            Some(last) if now.saturating_duration_since(last) < OPEN_REDRAW_INTERVAL => false,
            _ => {
                self.agent.last_answer_redraw = Some(now);
                true
            }
        }
    }

    /// The hook for a change of the answers (added, removed, a new state or
    /// text): rebuild the annotations when a box appeared, went away or
    /// changed its height (`App::rebuild_for_answers`, which keeps the
    /// cursor on its row). A change inside a box is only drawn again.
    pub fn agent_answers_changed(&mut self) {
        self.agent.answers_dirty = true;
        self.rebuild_for_answers();
    }

    /// Remove the answer `id`; an open question's connection is closed.
    /// Returns true when it was there.
    pub fn remove_agent_answer(&mut self, id: &str) -> bool {
        let Some(idx) = self.agent_answers.iter().position(|a| a.id == id) else {
            return false;
        };
        let mut answer = self.agent_answers.remove(idx);
        answer.close();
        self.agent_answers_changed();
        true
    }

    /// Remove all answers (and close the open questions). Returns how many.
    pub fn clear_agent_answers(&mut self) -> usize {
        let count = self.agent_answers.len();
        for answer in &mut self.agent_answers {
            answer.close();
        }
        self.agent_answers.clear();
        if count > 0 {
            self.agent_answers_changed();
        }
        count
    }
}

#[cfg(all(test, unix))]
mod tests;
