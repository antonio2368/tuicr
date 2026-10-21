//! Persisted snapshot of the remote review threads of a PR session.
//!
//! The TUI writes the snapshot after each successful thread fetch. The
//! non-interactive `tuicr review threads` and `review add --reply-to`
//! commands read it, so they never need network access or forge auth.

use serde::{Deserialize, Serialize};

use super::comment::LineSide;

/// Longest `first_line` kept in the snapshot, in characters.
const FIRST_LINE_MAX_CHARS: usize = 120;

/// One comment of a snapshotted thread. The body is not stored in full.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteCommentRef {
    /// Forge-assigned comment id.
    pub id: String,
    pub author: Option<String>,
    /// First non-empty line of the body, cut to 120 characters.
    pub first_line: String,
}

/// A remote review thread as seen by the last successful fetch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteThreadRef {
    /// Forge thread id (GitHub `PRRT_...`).
    pub thread_id: String,
    pub path: String,
    /// `None` for a fully-outdated thread without an anchor line.
    pub line: Option<u32>,
    pub side: LineSide,
    pub is_resolved: bool,
    pub is_outdated: bool,
    /// Root comment first, replies in posted order.
    pub comments: Vec<RemoteCommentRef>,
}

/// First non-empty line of `body`, trimmed and cut to 120 characters.
pub fn first_line_of(body: &str) -> String {
    let line = body
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    line.chars().take(FIRST_LINE_MAX_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_use_first_non_empty_line() {
        assert_eq!(first_line_of("\n  \n  hello \nworld"), "hello");
    }

    #[test]
    fn should_cut_first_line_to_limit() {
        let body = "x".repeat(300);
        assert_eq!(first_line_of(&body).chars().count(), 120);
    }

    #[test]
    fn should_return_empty_first_line_for_blank_body() {
        assert_eq!(first_line_of(" \n\n"), "");
    }
}
