//! Agent integration of this fork (not for upstream): the tuicr ID, the
//! registry and the socket that `tuicr where` reads, and the driver (the pi
//! session that talks to this tuicr). See `docs/AGENT_ASK.md`.
//!
//! Unix only. On other systems [`Agent`] does nothing, and `tuicr where` /
//! `tuicr attach` exit with code 2.
//!
//! The main loop owns an [`Agent`] and calls three hooks:
//! [`Agent::poll`] each tick, [`Agent::publish`] after each redraw and
//! [`Agent::shutdown`] at exit. The state that the UI and the ask need (the
//! name, the driver, the pinned bridge, the open prompt) is [`AgentState`]
//! on `App::agent`; the answers are `App::agent_answers` (see [`answers`]).

pub mod answer_box;
pub mod answers;
pub mod answers_view;
pub mod ask;
pub mod bridges;
pub mod place;
pub mod ui;

#[cfg(unix)]
pub mod cli;
#[cfg(unix)]
pub mod registry;
#[cfg(unix)]
pub mod server;

#[cfg(unix)]
mod runtime;
#[cfg(unix)]
pub use runtime::{Agent, cleanup_after_panic};

#[cfg(not(unix))]
mod stub;
#[cfg(not(unix))]
pub use stub::{Agent, cleanup_after_panic};

/// The pi session that sent the last `tuicr where` (docs/AGENT_ASK.md
/// section 6), with the number of the choice that made it the driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Driver {
    pub pid: u32,
    /// From [`AgentState::next_seq`]: a later choice (a driver or a pinned
    /// bridge) has a higher number.
    pub seq: u64,
}

/// The bridge that the user picked in the bridge picker (docs/AGENT_ASK.md
/// section 5), with the number of that choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pinned {
    pub pid: u32,
    /// From [`AgentState::next_seq`], like [`Driver::seq`].
    pub seq: u64,
}

/// The agent state of the app.
#[derive(Debug, Default, Clone)]
pub struct AgentState {
    /// The tuicr ID (`dunlin`) while this instance is registered.
    pub name: Option<String>,
    pub driver: Option<Driver>,
    pub pinned: Option<Pinned>,
    /// The bridge directory; `None` means the default one
    /// ([`AgentState::bridges_dir`]). Tests set it.
    pub bridge_dir: Option<std::path::PathBuf>,
    /// The ask that waits for the bridge picker or the prompt.
    pub pending_ask: Option<answers::PendingAsk>,
    /// Set when an answer was added, removed or changed (see
    /// `App::agent_answers_changed`).
    pub answers_dirty: bool,
    /// `(id, rows)` of each answer box when the annotations were last built
    /// (see `App::rebuild_for_answers`).
    pub answer_layout: Vec<(String, usize)>,
    /// The IDs of all answers then, in answer order.
    pub answer_ids: Vec<String>,
    /// The last redraw for an open question (see `App::poll_ask_events`).
    pub last_answer_redraw: Option<std::time::Instant>,
    /// The state of the `:answers` list.
    pub answers_view: answers_view::AnswersViewState,
    seq: u64,
}

impl AgentState {
    /// The next number of the counter that orders the user's and the
    /// agent's choices of a pi session.
    pub fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    /// Make `pid` the driver. Returns true when the driver pid changed.
    pub fn set_driver(&mut self, pid: u32) -> bool {
        let changed = self.driver.map(|d| d.pid) != Some(pid);
        let seq = self.next_seq();
        self.driver = Some(Driver { pid, seq });
        changed
    }

    /// Pin the bridge of `pid` (the user picked it).
    pub fn pin(&mut self, pid: u32) {
        let seq = self.next_seq();
        self.pinned = Some(Pinned { pid, seq });
    }

    /// The directory of the pi bridges.
    pub fn bridges_dir(&self) -> Option<std::path::PathBuf> {
        if let Some(dir) = &self.bridge_dir {
            return Some(dir.clone());
        }
        #[cfg(unix)]
        {
            registry::bridge_dir()
        }
        #[cfg(not(unix))]
        {
            None
        }
    }
}

/// Run `tuicr where` / `tuicr attach` and return the exit code.
#[cfg(unix)]
pub fn run_cli(command: crate::cli::AgentCommand) -> i32 {
    cli::run(command)
}

/// Run `tuicr where` / `tuicr attach` and return the exit code.
#[cfg(not(unix))]
pub fn run_cli(_command: crate::cli::AgentCommand) -> i32 {
    eprintln!("tuicr: `tuicr where` and `tuicr attach` need a Unix system");
    2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_driver_choice_gets_a_higher_seq() {
        let mut state = AgentState::default();
        assert!(state.set_driver(7));
        let first = state.driver.unwrap();
        assert!(!state.set_driver(7));
        let second = state.driver.unwrap();
        assert_eq!(second.pid, 7);
        assert!(second.seq > first.seq);
        let pinned = state.next_seq();
        assert!(pinned > second.seq);
        assert!(state.set_driver(8));
        assert!(state.driver.unwrap().seq > pinned);
        state.pin(9);
        assert!(state.pinned.unwrap().seq > state.driver.unwrap().seq);
    }
}
