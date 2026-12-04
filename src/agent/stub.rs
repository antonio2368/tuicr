//! No-op hooks for systems without Unix sockets.

use crate::app::App;

pub struct Agent;

impl Agent {
    pub fn start(_app: &mut App) -> Result<Agent, String> {
        Ok(Agent)
    }

    pub fn disabled() -> Agent {
        Agent
    }

    pub fn poll(&mut self, _app: &mut App) -> bool {
        false
    }

    pub fn publish(&mut self, _app: &App) {}

    pub fn shutdown(&mut self) {}
}

pub fn cleanup_after_panic() {}
