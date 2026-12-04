//! Agent integration of this fork (not for upstream): the tuicr ID, the
//! registry and the socket that `tuicr where` reads, and the driver (the pi
//! session that talks to this tuicr). See `docs/AGENT_ASK.md`.
//!
//! Unix only. On other systems [`Agent`] does nothing, and `tuicr where` /
//! `tuicr attach` exit with code 2.
//!
//! The main loop owns an [`Agent`] and calls three hooks:
//! [`Agent::poll`] each tick, [`Agent::publish`] after each redraw and
//! [`Agent::shutdown`] at exit. The state that the UI and a later ask need
//! (the name, the driver) is [`AgentState`] on `App::agent`.

pub mod place;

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

/// The agent state of the app.
#[derive(Debug, Default, Clone)]
pub struct AgentState {
    /// The tuicr ID (`dunlin`) while this instance is registered.
    pub name: Option<String>,
    pub driver: Option<Driver>,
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
    }
}
