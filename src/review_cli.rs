//! Non-interactive review session commands.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cli::{LineSideArg, ReviewCommand};
use crate::config;
use crate::error::{Result, TuicrError};
use crate::model::comment::ReplyTarget;
use crate::model::comment::{self, CommentLifecycleState};
use crate::model::remote_thread::RemoteThreadRef;
use crate::model::{ClearScope, Comment, CommentType, LineRange, LineSide, ReviewSession};
use crate::persistence::storage;
use crate::review_store::{
    AddCommentRequest, CommentTarget, ReviewStore, SessionRef, SessionSummary,
};
use crate::slug::Slug;

pub fn run(command: ReviewCommand) -> Result<()> {
    let mut stdout = io::stdout();
    run_with_writer(command, &mut stdout)
}

fn run_with_writer(command: ReviewCommand, out: &mut impl Write) -> Result<()> {
    match command {
        ReviewCommand::List { repo, all } => list_sessions(&repo, all, out),
        ReviewCommand::Add {
            session,
            input,
            repo,
            comment_type,
            file,
            line,
            end_line,
            side,
            reply_to,
            username,
            content,
        } => add_comment(
            &session,
            &repo,
            AddCommentOptions {
                input,
                comment_type,
                file,
                line,
                end_line,
                side,
                reply_to,
                username,
                content,
            },
            out,
        ),
        ReviewCommand::Threads { session, repo, all } => show_threads(&session, &repo, all, out),
        ReviewCommand::Comments { session, repo } => show_comments(&session, &repo, out),
        ReviewCommand::Delete {
            session,
            comment_id,
            repo,
        } => delete_comment(&session, &repo, &comment_id, out),
        ReviewCommand::Clearc { session, repo } => {
            clear_comments(&session, &repo, ClearScope::CommentsOnly, out)
        }
        ReviewCommand::Clear { session, repo } => {
            clear_comments(&session, &repo, ClearScope::CommentsAndReviewed, out)
        }
    }
}

fn clear_comments(
    session: &str,
    repo: &Path,
    scope: ClearScope,
    out: &mut impl Write,
) -> Result<()> {
    let store = ReviewStore::new();
    let session_ref = resolve_session_ref(&store, repo, session)?;
    let (cleared, unreviewed) = store.clear_comments(&session_ref, scope)?;
    storage::delete_session_if_empty_and_inactive(session_ref.path())?;
    serde_json::to_writer_pretty(
        &mut *out,
        &serde_json::json!({ "cleared": cleared, "unreviewed": unreviewed }),
    )?;
    writeln!(out)?;
    Ok(())
}

fn delete_comment(
    session: &str,
    repo: &Path,
    comment_id: &str,
    out: &mut impl Write,
) -> Result<()> {
    let store = ReviewStore::new();
    let session_ref = resolve_session_ref(&store, repo, session)?;
    if !store.delete_comment(&session_ref, comment_id)? {
        return Err(TuicrError::InvalidInput(format!(
            "no comment with id '{comment_id}' in session '{session}'"
        )));
    }
    storage::delete_session_if_empty_and_inactive(session_ref.path())?;
    serde_json::to_writer_pretty(&mut *out, &serde_json::json!({ "deleted": comment_id }))?;
    writeln!(out)?;
    Ok(())
}

fn list_sessions(repo: &Path, all: bool, out: &mut impl Write) -> Result<()> {
    let store = ReviewStore::new();
    let summaries = if all {
        store.list_all_sessions()?
    } else {
        store.list_sessions_for_repo(repo)?
    };
    let output: Vec<_> = summaries
        .into_iter()
        .map(SessionSummaryOutput::from)
        .collect();
    serde_json::to_writer_pretty(&mut *out, &output)?;
    writeln!(out)?;
    Ok(())
}

struct AddCommentOptions {
    input: Option<String>,
    comment_type: String,
    file: Option<PathBuf>,
    line: Option<u32>,
    end_line: Option<u32>,
    side: LineSideArg,
    reply_to: Option<String>,
    username: Option<String>,
    content: Option<String>,
}

fn add_comment(
    session: &str,
    repo: &Path,
    options: AddCommentOptions,
    out: &mut impl Write,
) -> Result<()> {
    let store = ReviewStore::new();
    let session_ref = resolve_session_ref(&store, repo, session)?;
    let request_parts = build_add_request_parts(options)?;
    let target = match &request_parts.reply_to {
        Some(id) => CommentTarget::Reply {
            target: resolve_reply_target(&store.get_review(&session_ref)?, id)?,
        },
        None => request_parts.target,
    };
    let comment_type = CommentType::from_id(&request_parts.comment_type);
    // One config read serves both the type check and the author fallback.
    let config = config::load_config()
        .ok()
        .and_then(|outcome| outcome.config);
    if let Some(warning) = unknown_comment_type_warning(&comment_type, config.as_ref()) {
        eprintln!("{warning}");
    }
    let author = resolve_cli_author(request_parts.username, config.as_ref());
    let comment = store.add_comment(
        &session_ref,
        AddCommentRequest {
            target: target.clone(),
            content: request_parts.content,
            comment_type,
            author,
            commit_id: None,
        },
    )?;
    let output = CommentOutput::from_target(&target, &comment);
    serde_json::to_writer_pretty(&mut *out, &output)?;
    writeln!(out)?;
    Ok(())
}

#[derive(Debug)]
struct AddRequestParts {
    /// Ignored (a placeholder) when `reply_to` is set: the reply target needs
    /// the session snapshot, so `add_comment` resolves it.
    target: CommentTarget,
    /// Thread id or comment id to reply to.
    reply_to: Option<String>,
    comment_type: String,
    content: String,
    username: Option<String>,
}

/// Resolve the author for a CLI-authored comment.
///
/// Priority: explicit `--username` / JSON `username` ► config `username` ►
/// `Comment::DEFAULT_AUTHOR`. Trims whitespace so `--username " "` doesn't
/// produce an awkward all-whitespace badge.
fn resolve_cli_author(explicit: Option<String>, config: Option<&config::AppConfig>) -> String {
    if let Some(name) = explicit.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return name.to_string();
    }
    if let Some(name) = config
        .and_then(|cfg| cfg.username.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return name.to_string();
    }
    comment::DEFAULT_AUTHOR.to_string()
}

/// Warn when `--type` names a type that no `comment_types` entry defines.
///
/// `CommentType::from_id` turns any non-empty id into `Custom`, so a typo is
/// indistinguishable from a configured type: it is stored, exported as
/// `**[TYPO]**`, and shown with no badge in the TUI. Warning rather than
/// rejecting keeps the CLI usable when `comment_types` is unset — the default,
/// under which every id but `none` is technically undefined — and keeps
/// scripted callers from breaking on a config change they don't control.
fn unknown_comment_type_warning(
    comment_type: &CommentType,
    config: Option<&config::AppConfig>,
) -> Option<String> {
    if comment_type.is_none() {
        return None;
    }
    let configured = config.and_then(|cfg| cfg.comment_types.as_deref())?;
    if configured
        .iter()
        .any(|definition| definition.id == comment_type.id())
    {
        return None;
    }
    let known: Vec<&str> = configured
        .iter()
        .map(|definition| definition.id.as_str())
        .collect();
    Some(format!(
        "Warning: comment type '{}' is not configured; known types: {}",
        comment_type.id(),
        known.join(", ")
    ))
}

fn build_add_request_parts(options: AddCommentOptions) -> Result<AddRequestParts> {
    let mut comment_type = options.comment_type;
    let mut content = options.content;
    let mut file = options.file;
    let mut line = options.line;
    let mut end_line = options.end_line;
    let mut side = options.side;
    let mut username = options.username;
    let mut reply_to = options.reply_to;
    let mut target = None;

    if let Some(input) = options.input {
        let payload = parse_add_payload(&read_json_input(&input)?)?;
        if let Some(payload_comment_type) = payload.comment_type {
            comment_type = payload_comment_type;
        }
        if payload.content.is_some() {
            content = payload.content;
        }
        if payload.username.is_some() {
            username = payload.username;
        }
        if payload.reply_to.is_some() {
            reply_to = payload.reply_to;
            // A reply never carries a location, whichever form names it.
            if payload.target.is_some()
                || payload.file.is_some()
                || payload.line.is_some()
                || payload.start_line.is_some()
                || payload.end_line.is_some()
                || payload.side.is_some()
            {
                return Err(reply_with_location_error());
            }
        } else if let Some(payload_target) = payload.target {
            if let Some(thread_id) = payload_target.reply_thread_id()? {
                reply_to = Some(thread_id);
            } else {
                target = Some(payload_target.into_comment_target()?);
            }
        } else {
            if let Some(payload_file) = payload.file {
                file = Some(payload_file);
            }
            if payload.line.is_some() || payload.start_line.is_some() {
                line = payload.line.or(payload.start_line);
            }
            if let Some(payload_end_line) = payload.end_line {
                end_line = Some(payload_end_line);
            }
            if let Some(payload_side) = payload.side {
                side = parse_line_side(&payload_side)?;
            }
        }
    }

    let content = content.ok_or_else(|| {
        TuicrError::InvalidInput(
            "comment text is required either as COMMENT or JSON field `content`".to_string(),
        )
    })?;
    if reply_to.is_some() && (file.is_some() || line.is_some() || end_line.is_some()) {
        return Err(reply_with_location_error());
    }
    let target = match (&reply_to, target) {
        (Some(_), _) => CommentTarget::Review,
        (None, Some(target)) => target,
        (None, None) => build_comment_target(file, line, end_line, side)?,
    };

    Ok(AddRequestParts {
        target,
        reply_to,
        comment_type,
        content,
        username,
    })
}

fn reply_with_location_error() -> TuicrError {
    TuicrError::InvalidInput(
        "a reply targets an existing thread: do not combine it with file, line, or side"
            .to_string(),
    )
}

/// Resolve `id` (a thread id, or the id of any comment in the thread) against
/// the thread snapshot the TUI persisted in the session.
fn resolve_reply_target(session: &ReviewSession, id: &str) -> Result<ReplyTarget> {
    let Some(key) = &session.pr_session_key else {
        return Err(TuicrError::InvalidInput(
            "reply targets exist only in PR sessions".to_string(),
        ));
    };
    if !session.replies_supported {
        return Err(TuicrError::InvalidInput(format!(
            "{} replies are not supported",
            key.repository.kind.display_name()
        )));
    }
    let thread = session
        .remote_threads
        .iter()
        .find(|thread| thread.thread_id == id || thread.comments.iter().any(|c| c.id == id))
        .ok_or_else(|| {
            TuicrError::InvalidInput(format!(
                "no thread or comment with id {id} in the session snapshot; run `tuicr review threads`"
            ))
        })?;
    if thread.is_resolved {
        eprintln!(
            "Warning: thread {} is resolved; the reply is still stored",
            thread.thread_id
        );
    }
    let root = thread.comments.first();
    Ok(ReplyTarget {
        thread_id: thread.thread_id.clone(),
        root_comment_id: root.map(|c| c.id.clone()),
        // A review-level thread (GitLab general note, ...) has no path.
        path: (!thread.path.is_empty()).then(|| thread.path.clone()),
        line: thread.line,
        side: Some(thread.side),
        root_author: root.and_then(|c| c.author.clone()),
    })
}

fn read_json_input(input: &str) -> Result<String> {
    if input == "-" {
        let mut contents = String::new();
        io::stdin().read_to_string(&mut contents)?;
        return Ok(contents);
    }
    if let Some(path) = input.strip_prefix('@') {
        return fs::read_to_string(path).map_err(TuicrError::Io);
    }
    Ok(input.to_string())
}

fn parse_add_payload(input: &str) -> Result<AddCommentPayload> {
    serde_json::from_str(input)
        .map_err(|err| TuicrError::InvalidInput(format!("invalid JSON review payload: {err}")))
}

#[derive(Debug, Deserialize)]
struct AddCommentPayload {
    #[serde(default, alias = "type")]
    comment_type: Option<String>,
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    target: Option<JsonCommentTarget>,
    #[serde(default)]
    file: Option<PathBuf>,
    #[serde(default)]
    line: Option<u32>,
    #[serde(default)]
    start_line: Option<u32>,
    #[serde(default)]
    end_line: Option<u32>,
    #[serde(default)]
    side: Option<String>,
    /// Thread id or comment id to reply to (flat form of the `reply` target).
    #[serde(default)]
    reply_to: Option<String>,
    #[serde(default, alias = "author")]
    username: Option<String>,
}

#[derive(Debug, Deserialize)]
struct JsonCommentTarget {
    #[serde(default, rename = "type", alias = "kind")]
    target_type: Option<String>,
    #[serde(default)]
    file: Option<PathBuf>,
    #[serde(default)]
    line: Option<u32>,
    #[serde(default)]
    start_line: Option<u32>,
    #[serde(default)]
    end_line: Option<u32>,
    #[serde(default)]
    side: Option<String>,
    /// Thread id or comment id, for `"type": "reply"`.
    #[serde(default)]
    thread_id: Option<String>,
}

impl JsonCommentTarget {
    /// The thread id when this target is a reply, `None` for a location
    /// target. A reply target must not carry a location.
    fn reply_thread_id(&self) -> Result<Option<String>> {
        let is_reply = match self.target_type.as_deref() {
            Some(target_type) => target_type.replace('-', "_").eq_ignore_ascii_case("reply"),
            None => self.thread_id.is_some(),
        };
        if !is_reply {
            return Ok(None);
        }
        if self.file.is_some()
            || self.line.is_some()
            || self.start_line.is_some()
            || self.end_line.is_some()
            || self.side.is_some()
        {
            return Err(reply_with_location_error());
        }
        self.thread_id
            .clone()
            .map(Some)
            .ok_or_else(|| TuicrError::InvalidInput("target.thread_id is required".to_string()))
    }

    fn into_comment_target(self) -> Result<CommentTarget> {
        let side = match self.side {
            Some(side) => parse_line_side(&side)?,
            None => LineSideArg::New,
        };
        let inferred_type = if self.file.is_none() {
            "review"
        } else if self.line.is_some() || self.start_line.is_some() {
            if self.end_line.is_some() {
                "line_range"
            } else {
                "line"
            }
        } else {
            "file"
        };
        let target_type = self
            .target_type
            .unwrap_or_else(|| inferred_type.to_string())
            .replace('-', "_")
            .to_ascii_lowercase();

        match target_type.as_str() {
            "review" => Ok(CommentTarget::Review),
            "file" => Ok(CommentTarget::File {
                path: required_file(self.file, "target.file")?,
            }),
            "line" => Ok(CommentTarget::Line {
                path: required_file(self.file, "target.file")?,
                line: required_line(self.line.or(self.start_line), "target.line")?,
                side: line_side_arg_to_model(side),
            }),
            "line_range" | "range" => Ok(CommentTarget::LineRange {
                path: required_file(self.file, "target.file")?,
                range: LineRange::new(
                    required_line(self.line.or(self.start_line), "target.start_line")?,
                    required_line(self.end_line, "target.end_line")?,
                ),
                side: line_side_arg_to_model(side),
            }),
            other => Err(TuicrError::InvalidInput(format!(
                "unknown JSON target type '{other}'"
            ))),
        }
    }
}

fn required_file(path: Option<PathBuf>, name: &str) -> Result<PathBuf> {
    path.ok_or_else(|| TuicrError::InvalidInput(format!("{name} is required")))
}

fn required_line(line: Option<u32>, name: &str) -> Result<u32> {
    let line = line.ok_or_else(|| TuicrError::InvalidInput(format!("{name} is required")))?;
    validate_line(line, name)?;
    Ok(line)
}

fn parse_line_side(side: &str) -> Result<LineSideArg> {
    match side.to_ascii_lowercase().as_str() {
        "old" => Ok(LineSideArg::Old),
        "new" => Ok(LineSideArg::New),
        other => Err(TuicrError::InvalidInput(format!(
            "unknown side '{other}', expected 'old' or 'new'"
        ))),
    }
}

fn line_side_arg_to_model(side: LineSideArg) -> LineSide {
    match side {
        LineSideArg::Old => LineSide::Old,
        LineSideArg::New => LineSide::New,
    }
}

fn show_comments(session: &str, repo: &Path, out: &mut impl Write) -> Result<()> {
    let store = ReviewStore::new();
    let session_ref = resolve_session_ref(&store, repo, session)?;
    let session = store.get_review(&session_ref)?;
    let comments = collect_comments(&session);
    serde_json::to_writer_pretty(&mut *out, &comments)?;
    writeln!(out)?;
    Ok(())
}

/// Print the thread snapshot the TUI stored in the session. Active threads
/// only, unless `all`.
fn show_threads(session: &str, repo: &Path, all: bool, out: &mut impl Write) -> Result<()> {
    let store = ReviewStore::new();
    let session_ref = resolve_session_ref(&store, repo, session)?;
    let session = store.get_review(&session_ref)?;
    if session.remote_threads.is_empty() {
        eprintln!("No remote threads in this session; open the PR in tuicr to load threads.");
    }
    let threads: Vec<_> = session
        .remote_threads
        .iter()
        .filter(|thread| all || (!thread.is_resolved && !thread.is_outdated))
        .map(|thread| ThreadOutput::new(thread, &session))
        .collect();
    serde_json::to_writer_pretty(&mut *out, &threads)?;
    writeln!(out)?;
    Ok(())
}

fn resolve_session_ref(store: &ReviewStore, repo: &Path, session: &str) -> Result<SessionRef> {
    let direct_path = PathBuf::from(session);
    if direct_path.exists() || direct_path.is_absolute() || session.ends_with(".json") {
        return Ok(SessionRef::from_path(direct_path));
    }

    // PR sessions are keyed by forge coordinates, not a local checkout, so they
    // resolve from the manifest by slug rather than the per-repo listing.
    if matches!(session.parse::<Slug>(), Ok(Slug::Pr(_))) {
        return match store.resolve_pr_session(session)? {
            Some(session_ref) => Ok(session_ref),
            None => Err(TuicrError::InvalidInput(format!(
                "no PR session found for '{session}'. Run `tuicr review list --all` to see available sessions."
            ))),
        };
    }

    let matches: Vec<_> = store
        .list_sessions_for_repo(repo)?
        .into_iter()
        .filter(|summary| summary.slug == session)
        .collect();
    match matches.as_slice() {
        [summary] => Ok(summary.session_ref.clone()),
        [] => Err(TuicrError::InvalidInput(format!(
            "session '{session}' was not found for repo {}. Run `tuicr review list --repo {}` to see available sessions.",
            repo.display(),
            repo.display()
        ))),
        _ => Err(TuicrError::InvalidInput(format!(
            "session '{session}' is ambiguous for repo {}",
            repo.display()
        ))),
    }
}

fn build_comment_target(
    file: Option<PathBuf>,
    line: Option<u32>,
    end_line: Option<u32>,
    side: LineSideArg,
) -> Result<CommentTarget> {
    let side = match side {
        LineSideArg::Old => LineSide::Old,
        LineSideArg::New => LineSide::New,
    };

    match (file, line, end_line) {
        (None, None, None) => Ok(CommentTarget::Review),
        (Some(path), None, None) => Ok(CommentTarget::File { path }),
        (Some(path), Some(line), None) => {
            validate_line(line, "--line")?;
            Ok(CommentTarget::Line { path, line, side })
        }
        (Some(path), Some(start), Some(end)) => {
            validate_line(start, "--line")?;
            validate_line(end, "--end-line")?;
            Ok(CommentTarget::LineRange {
                path,
                range: LineRange::new(start, end),
                side,
            })
        }
        (None, Some(_), _) => Err(TuicrError::InvalidInput(
            "--line requires --target-file for review comments".to_string(),
        )),
        (None, None, Some(_)) => Err(TuicrError::InvalidInput(
            "--end-line requires --line and --target-file".to_string(),
        )),
        (Some(_), None, Some(_)) => Err(TuicrError::InvalidInput(
            "--end-line requires --line".to_string(),
        )),
    }
}

fn validate_line(line: u32, name: &str) -> Result<()> {
    if line == 0 {
        return Err(TuicrError::InvalidInput(format!(
            "{name} must be greater than zero"
        )));
    }
    Ok(())
}

fn collect_comments(session: &ReviewSession) -> Vec<CommentOutput> {
    let mut comments = Vec::new();
    for comment in &session.review_comments {
        comments.push(CommentOutput::from_parts(
            "review".to_string(),
            None,
            None,
            None,
            None,
            comment,
        ));
    }

    let mut files: Vec<_> = session.files.iter().collect();
    files.sort_by_key(|(path, _)| path.as_os_str().to_os_string());
    for (path, review) in files {
        let path_display = path.to_string_lossy().to_string();
        for comment in &review.file_comments {
            comments.push(CommentOutput::from_parts(
                path_display.clone(),
                Some(path_display.clone()),
                None,
                None,
                None,
                comment,
            ));
        }

        let mut line_comments: Vec<_> = review.line_comments.iter().collect();
        line_comments.sort_by_key(|(line, _)| *line);
        for (line, line_comments) in line_comments {
            for comment in line_comments {
                let (start_line, end_line) = comment
                    .line_range
                    .map(|range| (range.start, range.end))
                    .unwrap_or((*line, *line));
                let location = line_location(&path_display, start_line, end_line, comment.side);
                comments.push(CommentOutput::from_parts(
                    location,
                    Some(path_display.clone()),
                    Some(start_line),
                    Some(end_line),
                    comment.side,
                    comment,
                ));
            }
        }
    }

    for comment in &session.reply_comments {
        comments.push(reply_comment_output(comment));
    }

    comments
}

fn reply_comment_output(comment: &Comment) -> CommentOutput {
    match comment.reply_to.as_deref() {
        Some(target) => CommentOutput::from_target(
            &CommentTarget::Reply {
                target: target.clone(),
            },
            comment,
        ),
        // A reply draft without its target cannot be placed; show it as a
        // review-level reply so it stays visible and deletable.
        None => CommentOutput::from_parts(
            "review (reply)".to_string(),
            None,
            None,
            None,
            None,
            comment,
        ),
    }
}

fn reply_location(target: &ReplyTarget) -> String {
    match (&target.path, target.line) {
        (Some(path), Some(line)) => format!("{path}:{line} (reply)"),
        (Some(path), None) => format!("{path} (reply)"),
        _ => "review (reply)".to_string(),
    }
}

fn line_location(path: &str, start_line: u32, end_line: u32, side: Option<LineSide>) -> String {
    let line = if start_line == end_line {
        start_line.to_string()
    } else {
        format!("{start_line}-{end_line}")
    };
    match side {
        Some(LineSide::Old) => format!("{path}:{line} [old]"),
        _ => format!("{path}:{line}"),
    }
}

fn target_location(target: &CommentTarget) -> String {
    match target {
        CommentTarget::Review => "review".to_string(),
        CommentTarget::Reply { target } => reply_location(target),
        CommentTarget::File { path } => path.display().to_string(),
        CommentTarget::Line { path, line, side } => {
            line_location(&path.to_string_lossy(), *line, *line, Some(*side))
        }
        CommentTarget::LineRange { path, range, side } => {
            line_location(&path.to_string_lossy(), range.start, range.end, Some(*side))
        }
    }
}

fn side_id(side: Option<LineSide>) -> Option<&'static str> {
    match side {
        Some(LineSide::Old) => Some("old"),
        Some(LineSide::New) => Some("new"),
        None => None,
    }
}

fn lifecycle_id(state: CommentLifecycleState) -> &'static str {
    match state {
        CommentLifecycleState::LocalDraft => "local_draft",
        CommentLifecycleState::PushedDraft => "pushed_draft",
        CommentLifecycleState::Submitted => "submitted",
    }
}

#[derive(Debug, Serialize)]
struct SessionSummaryOutput {
    slug: String,
    kind: &'static str,
    path: String,
    updated_at: String,
    comment_count: usize,
    reviewed_count: usize,
    file_count: usize,
    anchor: String,
    active: bool,
}

impl From<SessionSummary> for SessionSummaryOutput {
    fn from(summary: SessionSummary) -> Self {
        Self {
            slug: summary.slug,
            kind: summary.kind.id(),
            path: summary.session_ref.path().display().to_string(),
            updated_at: summary.updated_at.to_rfc3339(),
            comment_count: summary.comment_count,
            reviewed_count: summary.reviewed_count,
            file_count: summary.file_count,
            anchor: summary.anchor,
            active: summary.active,
        }
    }
}

#[derive(Debug, Serialize)]
struct CommentOutput {
    id: String,
    location: String,
    path: Option<String>,
    start_line: Option<u32>,
    end_line: Option<u32>,
    side: Option<&'static str>,
    comment_type: String,
    author: String,
    lifecycle_state: &'static str,
    created_at: String,
    content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_to: Option<ReplyToOutput>,
}

#[derive(Debug, Serialize)]
struct ReplyToOutput {
    thread_id: String,
    root_comment_id: Option<String>,
    root_author: Option<String>,
}

impl CommentOutput {
    fn from_target(target: &CommentTarget, comment: &Comment) -> Self {
        let (path, start_line, end_line, side) = match target {
            CommentTarget::Review => (None, None, None, None),
            CommentTarget::Reply { target } => {
                (target.path.clone(), target.line, target.line, target.side)
            }
            CommentTarget::File { path } => (Some(path.display().to_string()), None, None, None),
            CommentTarget::Line { path, line, side } => (
                Some(path.display().to_string()),
                Some(*line),
                Some(*line),
                Some(*side),
            ),
            CommentTarget::LineRange { path, range, side } => (
                Some(path.display().to_string()),
                Some(range.start),
                Some(range.end),
                Some(*side),
            ),
        };
        Self::from_parts(
            target_location(target),
            path,
            start_line,
            end_line,
            side,
            comment,
        )
    }

    fn from_parts(
        location: String,
        path: Option<String>,
        start_line: Option<u32>,
        end_line: Option<u32>,
        side: Option<LineSide>,
        comment: &Comment,
    ) -> Self {
        Self {
            id: comment.id.clone(),
            location,
            path,
            start_line,
            end_line,
            side: side_id(side),
            comment_type: comment.comment_type.id().to_string(),
            author: comment.author.clone(),
            lifecycle_state: lifecycle_id(comment.lifecycle_state),
            created_at: comment.created_at.to_rfc3339(),
            content: comment.content.clone(),
            reply_to: comment.reply_to.as_deref().map(|target| ReplyToOutput {
                thread_id: target.thread_id.clone(),
                root_comment_id: target.root_comment_id.clone(),
                root_author: target.root_author.clone(),
            }),
        }
    }
}

#[derive(Debug, Serialize)]
struct ThreadOutput {
    thread_id: String,
    root_comment_id: Option<String>,
    path: String,
    line: Option<u32>,
    side: &'static str,
    is_resolved: bool,
    is_outdated: bool,
    root_author: Option<String>,
    comments: Vec<ThreadCommentOutput>,
    /// Reply drafts already stored for this thread.
    local_replies: usize,
}

#[derive(Debug, Serialize)]
struct ThreadCommentOutput {
    id: String,
    author: Option<String>,
    first_line: String,
}

impl ThreadOutput {
    fn new(thread: &RemoteThreadRef, session: &ReviewSession) -> Self {
        let root = thread.comments.first();
        Self {
            thread_id: thread.thread_id.clone(),
            root_comment_id: root.map(|c| c.id.clone()),
            path: thread.path.clone(),
            line: thread.line,
            side: side_id(Some(thread.side)).unwrap_or("new"),
            is_resolved: thread.is_resolved,
            is_outdated: thread.is_outdated,
            root_author: root.and_then(|c| c.author.clone()),
            comments: thread
                .comments
                .iter()
                .map(|c| ThreadCommentOutput {
                    id: c.id.clone(),
                    author: c.author.clone(),
                    first_line: c.first_line.clone(),
                })
                .collect(),
            local_replies: session
                .reply_comments
                .iter()
                .filter(|c| {
                    c.reply_to
                        .as_deref()
                        .is_some_and(|target| target.thread_id == thread.thread_id)
                })
                .count(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    use crate::model::{FileStatus, SessionDiffSource};

    fn test_session(repo_path: PathBuf) -> ReviewSession {
        let mut session = ReviewSession::new(
            repo_path,
            "abc1234".to_string(),
            Some("main".to_string()),
            SessionDiffSource::WorkingTree,
        );
        session.add_file(PathBuf::from("src/main.rs"), FileStatus::Modified, 0);
        session
    }

    #[test]
    fn should_build_review_comment_target_by_default() {
        let target = build_comment_target(None, None, None, LineSideArg::New).unwrap();
        assert!(matches!(target, CommentTarget::Review));
    }

    #[test]
    fn should_build_line_range_comment_target() {
        let target = build_comment_target(
            Some(PathBuf::from("src/main.rs")),
            Some(12),
            Some(10),
            LineSideArg::Old,
        )
        .unwrap();

        assert!(matches!(
            target,
            CommentTarget::LineRange {
                range: LineRange { start: 10, end: 12 },
                side: LineSide::Old,
                ..
            }
        ));
    }

    #[test]
    fn should_reject_zero_line() {
        let err = build_comment_target(
            Some(PathBuf::from("src/main.rs")),
            Some(0),
            None,
            LineSideArg::New,
        )
        .unwrap_err();
        assert!(matches!(err, TuicrError::InvalidInput(_)));
    }

    #[test]
    fn should_build_add_request_from_flat_json_payload() {
        let parts = build_add_request_parts(AddCommentOptions {
            input: Some(
                r#"{"file":"src/main.rs","line":42,"side":"old","type":"issue","content":"fix it"}"#
                    .to_string(),
            ),
            comment_type: "note".to_string(),
            file: None,
            line: None,
            end_line: None,
            side: LineSideArg::New,
            reply_to: None,
            username: None,
            content: None,
        })
        .unwrap();

        assert_eq!(parts.comment_type, "issue");
        assert_eq!(parts.content, "fix it");
        assert!(matches!(
            parts.target,
            CommentTarget::Line {
                path,
                line: 42,
                side: LineSide::Old,
            } if path.as_path() == Path::new("src/main.rs")
        ));
    }

    #[test]
    fn should_build_add_request_from_nested_json_payload() {
        let parts = build_add_request_parts(AddCommentOptions {
            input: Some(
                r#"{"comment_type":"suggestion","content":"collapse this","target":{"type":"line_range","file":"src/main.rs","start_line":5,"end_line":7}}"#
                    .to_string(),
            ),
            comment_type: "note".to_string(),
            file: None,
            line: None,
            end_line: None,
            side: LineSideArg::New,
            reply_to: None,
            username: None,
            content: None,
        })
        .unwrap();

        assert_eq!(parts.comment_type, "suggestion");
        assert!(matches!(
            parts.target,
            CommentTarget::LineRange {
                range: LineRange { start: 5, end: 7 },
                side: LineSide::New,
                ..
            }
        ));
    }

    fn save_pr_session(store: &ReviewStore) -> SessionRef {
        use crate::forge::traits::{ForgeRepository, PrSessionKey};

        let key = PrSessionKey::new(
            ForgeRepository::github("github.com", "slatedb", "slatedb"),
            1745,
            "43e3566924690c06a45b2177b4dd2df59a0f09c6".to_string(),
        );
        let mut session = ReviewSession::new(
            PathBuf::from("forge:github.com/slatedb/slatedb"),
            key.head_sha.clone(),
            Some("reviews".to_string()),
            SessionDiffSource::PullRequest,
        );
        session.pr_session_key = Some(key);
        store.save_review(&session).unwrap()
    }

    #[test]
    fn should_find_pr_session_by_repo_coordinate() {
        let temp = tempdir().unwrap();
        let store = ReviewStore::with_reviews_dir(temp.path().join("reviews"));
        let session_ref = save_pr_session(&store);

        // A bare repo coordinate surfaces the PR session and emits its slug.
        let listed = store
            .list_sessions_for_repo(Path::new("slatedb/slatedb"))
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].slug, "gh:slatedb/slatedb/pr/1745");
        assert_eq!(listed[0].kind, crate::review_store::SessionKind::Pr);

        // The emitted slug resolves the same way regardless of --repo.
        let resolved =
            resolve_session_ref(&store, Path::new("slatedb/slatedb"), &listed[0].slug).unwrap();
        assert_eq!(resolved, session_ref);
    }

    #[test]
    fn should_match_pr_session_via_forge_repo_path_coordinate() {
        let temp = tempdir().unwrap();
        let store = ReviewStore::with_reviews_dir(temp.path().join("reviews"));
        save_pr_session(&store);

        // The `forge:host/owner/repo` form (as stored on disk) also resolves.
        let listed = store
            .list_sessions_for_repo(Path::new("forge:github.com/slatedb/slatedb"))
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].slug, "gh:slatedb/slatedb/pr/1745");
    }

    #[test]
    fn should_not_match_pr_session_for_unrelated_repo() {
        let temp = tempdir().unwrap();
        let store = ReviewStore::with_reviews_dir(temp.path().join("reviews"));
        save_pr_session(&store);

        assert!(
            store
                .list_sessions_for_repo(Path::new("other/project"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn should_list_pr_session_in_list_all() {
        let temp = tempdir().unwrap();
        let store = ReviewStore::with_reviews_dir(temp.path().join("reviews"));
        save_pr_session(&store);

        let all = store.list_all_sessions().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].slug, "gh:slatedb/slatedb/pr/1745");
    }

    #[test]
    fn should_resolve_pr_session_by_slug_without_repo() {
        let temp = tempdir().unwrap();
        let store = ReviewStore::with_reviews_dir(temp.path().join("reviews"));
        let session_ref = save_pr_session(&store);

        // PR slugs are self-contained: `--repo` is irrelevant.
        let resolved =
            resolve_session_ref(&store, Path::new("."), "gh:slatedb/slatedb/pr/1745").unwrap();
        assert_eq!(resolved, session_ref);
    }

    #[test]
    fn should_error_for_unknown_pr_slug() {
        let temp = tempdir().unwrap();
        let reviews = temp.path().join("reviews");
        let store = ReviewStore::with_reviews_dir(&reviews);
        let err = resolve_session_ref(&store, Path::new("."), "gh:nope/nope/pr/9999").unwrap_err();
        assert!(matches!(err, TuicrError::InvalidInput(_)));
    }

    #[test]
    fn should_list_add_and_show_comments() {
        let temp = tempdir().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let reviews = temp.path().join("reviews");
        let store = ReviewStore::with_reviews_dir(&reviews);
        let session = test_session(repo.clone());
        let session_ref = store.save_review(&session).unwrap();

        let mut out = Vec::new();
        let sessions = store.list_sessions_for_repo(&repo).unwrap();
        assert_eq!(sessions.len(), 1);
        let slug = sessions[0].slug.clone();

        let resolved = resolve_session_ref(&store, &repo, &slug).unwrap();
        assert_eq!(resolved, session_ref);

        let comment = store
            .add_comment(
                &resolved,
                AddCommentRequest {
                    target: CommentTarget::Line {
                        path: PathBuf::from("src/main.rs"),
                        line: 42,
                        side: LineSide::New,
                    },
                    content: "check this".to_string(),
                    comment_type: CommentType::from_id("issue"),
                    author: "review-agent".to_string(),
                    commit_id: None,
                },
            )
            .unwrap();

        let loaded = store.get_review(&session_ref).unwrap();
        let comments = collect_comments(&loaded);
        assert_eq!(comments.len(), 1);
        assert_eq!(comments[0].id, comment.id);
        assert_eq!(comments[0].location, "src/main.rs:42");
        assert_eq!(comments[0].comment_type, "issue");
        assert_eq!(comments[0].author, "review-agent");

        show_comments(&session_ref.path().display().to_string(), &repo, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value[0]["comment_type"], "issue");
        assert_eq!(value[0]["author"], "review-agent");
        assert_eq!(value[0]["location"], "src/main.rs:42");
        assert_eq!(value[0]["content"], "check this");
    }

    /// Every CLI command that can empty a session must leave it in place
    /// while a running tuicr has it open (#769).
    #[test]
    fn should_keep_an_open_session_when_any_cli_command_empties_it() {
        type MakeCommand = fn(String, String, PathBuf) -> ReviewCommand;
        let cases: [(&str, MakeCommand); 3] = [
            ("delete", |session, comment_id, repo| {
                ReviewCommand::Delete {
                    session,
                    comment_id,
                    repo,
                }
            }),
            ("clearc", |session, _, repo| ReviewCommand::Clearc {
                session,
                repo,
            }),
            ("clear", |session, _, repo| ReviewCommand::Clear {
                session,
                repo,
            }),
        ];
        for (name, make_command) in cases {
            // given — a session with one comment, open in a running TUI
            let temp = tempdir().unwrap();
            let repo = temp.path().join("repo");
            std::fs::create_dir_all(&repo).unwrap();
            let reviews = temp.path().join("reviews");
            storage::set_test_reviews_dir(Some(reviews.clone()));
            let store = ReviewStore::with_reviews_dir(&reviews);
            let session = test_session(repo.clone());
            let session_ref = store.save_review(&session).unwrap();
            let comment = store
                .add_comment(
                    &session_ref,
                    AddCommentRequest {
                        target: CommentTarget::Review,
                        content: "question?".to_string(),
                        comment_type: CommentType::from_id("note"),
                        author: "reviewer".to_string(),
                        commit_id: None,
                    },
                )
                .unwrap();
            storage::mark_session_active_in_dir(&session, session_ref.path(), &reviews).unwrap();
            let session_arg = session_ref.path().display().to_string();

            // when — an agent removes the last comment through the CLI
            let result = run_with_writer(
                make_command(session_arg, comment.id, repo.clone()),
                &mut Vec::new(),
            );

            // then — the file stays, so the TUI and the agent keep sharing it
            let kept = session_ref.path().exists();
            storage::set_test_reviews_dir(None);
            result.unwrap_or_else(|e| panic!("review {name} failed: {e}"));
            assert!(kept, "review {name} must keep an open session");
            assert!(
                store
                    .get_review(&session_ref)
                    .unwrap()
                    .review_comments
                    .is_empty(),
                "review {name} must still remove the comment"
            );
        }
    }

    fn config_with_types(ids: &[&str]) -> config::AppConfig {
        config::AppConfig {
            comment_types: Some(
                ids.iter()
                    .map(|id| config::CommentTypeConfig {
                        id: (*id).to_string(),
                        ..Default::default()
                    })
                    .collect(),
            ),
            ..Default::default()
        }
    }

    #[test]
    fn should_warn_when_type_is_not_configured() {
        // given a config declaring note and issue
        let config = config_with_types(&["note", "issue"]);

        // when a typo slips through
        let warning = unknown_comment_type_warning(&CommentType::from_id("isue"), Some(&config));

        // then the id and the valid ids are both named
        let warning = warning.expect("an unconfigured type should warn");
        assert!(warning.contains("'isue'"), "got {warning}");
        assert!(warning.contains("note, issue"), "got {warning}");
    }

    #[test]
    fn should_not_warn_for_a_configured_type() {
        let config = config_with_types(&["note", "issue"]);
        assert!(
            unknown_comment_type_warning(&CommentType::from_id("issue"), Some(&config)).is_none()
        );
    }

    #[test]
    fn should_not_warn_when_comment_types_are_unconfigured() {
        // `comment_types` is unset by default, which leaves every id but
        // `none` undefined. Warning there would fire on every typed comment
        // the agent skill documents, so an absent list means no opinion.
        assert!(unknown_comment_type_warning(&CommentType::from_id("issue"), None).is_none());
        assert!(
            unknown_comment_type_warning(
                &CommentType::from_id("issue"),
                Some(&config::AppConfig::default())
            )
            .is_none()
        );
    }

    #[test]
    fn should_not_warn_for_the_untyped_default() {
        // `--type none` is always valid and never carries a badge.
        let config = config_with_types(&["issue"]);
        assert!(
            unknown_comment_type_warning(&CommentType::from_id("none"), Some(&config)).is_none()
        );
    }

    #[test]
    fn should_still_store_a_comment_whose_type_is_unconfigured() {
        // given a session and a type no config declares
        let dir = tempdir().unwrap();
        let store = ReviewStore::with_reviews_dir(dir.path());
        let session = test_session(PathBuf::from("/tmp/repo"));
        let session_ref = store.save_review(&session).unwrap();

        // when
        let comment = store
            .add_comment(
                &session_ref,
                AddCommentRequest {
                    target: CommentTarget::File {
                        path: PathBuf::from("src/main.rs"),
                    },
                    content: "body".to_string(),
                    comment_type: CommentType::from_id("isue"),
                    author: "Codex".to_string(),
                    commit_id: None,
                },
            )
            .expect("an unconfigured type must not block the write");

        // then the warning is advisory only — the comment is still stored
        assert_eq!(comment.comment_type.id(), "isue");
    }

    #[test]
    fn should_include_author_in_add_comment_output() {
        let comment = Comment::new(
            "check this".to_string(),
            CommentType::from_id("issue"),
            Some(LineSide::New),
        )
        .with_author("review-agent");
        let value = serde_json::to_value(CommentOutput::from_target(
            &CommentTarget::Line {
                path: PathBuf::from("src/main.rs"),
                line: 42,
                side: LineSide::New,
            },
            &comment,
        ))
        .unwrap();
        assert_eq!(value["author"], "review-agent");
    }

    fn thread_ref(
        thread_id: &str,
        comment_ids: &[&str],
        resolved: bool,
        outdated: bool,
    ) -> RemoteThreadRef {
        use crate::model::remote_thread::RemoteCommentRef;

        RemoteThreadRef {
            thread_id: thread_id.to_string(),
            path: "src/lib.rs".to_string(),
            line: Some(7),
            side: LineSide::New,
            is_resolved: resolved,
            is_outdated: outdated,
            comments: comment_ids
                .iter()
                .enumerate()
                .map(|(i, id)| RemoteCommentRef {
                    id: (*id).to_string(),
                    author: Some(format!("user{i}")),
                    first_line: format!("comment {id}"),
                })
                .collect(),
        }
    }

    /// PR session whose snapshot holds one active thread (`PRRT_a`, comments
    /// `C1` root and `C2` reply) and one resolved thread (`PRRT_b`).
    fn pr_session_with_threads() -> ReviewSession {
        use crate::forge::traits::{ForgeRepository, PrSessionKey};

        let key = PrSessionKey::new(
            ForgeRepository::github("github.com", "slatedb", "slatedb"),
            1745,
            "43e3566924690c06a45b2177b4dd2df59a0f09c6".to_string(),
        );
        let mut session = ReviewSession::new(
            PathBuf::from("forge:github.com/slatedb/slatedb"),
            key.head_sha.clone(),
            Some("reviews".to_string()),
            SessionDiffSource::PullRequest,
        );
        session.pr_session_key = Some(key);
        session.replies_supported = true;
        session.remote_threads = vec![
            thread_ref("PRRT_a", &["C1", "C2"], false, false),
            thread_ref("PRRT_b", &["C3"], true, false),
        ];
        session
    }

    fn reply_options(reply_to: &str) -> AddCommentOptions {
        AddCommentOptions {
            input: None,
            comment_type: "none".to_string(),
            file: None,
            line: None,
            end_line: None,
            side: LineSideArg::New,
            reply_to: Some(reply_to.to_string()),
            username: None,
            content: Some("done".to_string()),
        }
    }

    /// Run the reply part of `review add` against an explicit store.
    fn add_reply(store: &ReviewStore, session_ref: &SessionRef, id: &str) -> Result<Comment> {
        let parts = build_add_request_parts(reply_options(id))?;
        let session = store.get_review(session_ref)?;
        let target = resolve_reply_target(&session, &parts.reply_to.unwrap())?;
        store.add_comment(
            session_ref,
            AddCommentRequest {
                target: CommentTarget::Reply { target },
                content: parts.content,
                comment_type: CommentType::from_id(&parts.comment_type),
                author: "bot".to_string(),
                commit_id: None,
            },
        )
    }

    #[test]
    fn should_list_threads_from_snapshot() {
        // given a PR session with an active and a resolved thread, and a draft
        let temp = tempdir().unwrap();
        let store = ReviewStore::with_reviews_dir(temp.path().join("reviews"));
        let session_ref = store.save_review(&pr_session_with_threads()).unwrap();
        add_reply(&store, &session_ref, "PRRT_a").unwrap();
        let path = session_ref.path().display().to_string();

        // when listing active threads
        let mut out = Vec::new();
        show_threads(&path, Path::new("."), false, &mut out).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&out).unwrap();

        // then only the active thread is printed, with its fields
        assert_eq!(value.as_array().unwrap().len(), 1);
        assert_eq!(value[0]["thread_id"], "PRRT_a");
        assert_eq!(value[0]["root_comment_id"], "C1");
        assert_eq!(value[0]["root_author"], "user0");
        assert_eq!(value[0]["path"], "src/lib.rs");
        assert_eq!(value[0]["line"], 7);
        assert_eq!(value[0]["side"], "new");
        assert_eq!(value[0]["comments"][1]["id"], "C2");
        assert_eq!(value[0]["comments"][1]["first_line"], "comment C2");
        assert_eq!(value[0]["local_replies"], 1);

        // and --all adds the resolved thread
        let mut out = Vec::new();
        show_threads(&path, Path::new("."), true, &mut out).unwrap();
        let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value.as_array().unwrap().len(), 2);
        assert_eq!(value[1]["is_resolved"], true);
        assert_eq!(value[1]["local_replies"], 0);
    }

    #[test]
    fn should_print_empty_threads_for_local_session() {
        // given a local session, which has no snapshot
        let temp = tempdir().unwrap();
        let store = ReviewStore::with_reviews_dir(temp.path().join("reviews"));
        let session_ref = store
            .save_review(&test_session(PathBuf::from("/tmp/repo")))
            .unwrap();

        // when
        let mut out = Vec::new();
        show_threads(
            &session_ref.path().display().to_string(),
            Path::new("."),
            false,
            &mut out,
        )
        .unwrap();

        // then the output is an empty JSON array
        let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value, serde_json::json!([]));
    }

    #[test]
    fn should_add_reply_by_thread_id() {
        // given
        let temp = tempdir().unwrap();
        let store = ReviewStore::with_reviews_dir(temp.path().join("reviews"));
        let session_ref = store.save_review(&pr_session_with_threads()).unwrap();

        // when
        let comment = add_reply(&store, &session_ref, "PRRT_a").unwrap();

        // then the draft is stored as a reply, filled from the snapshot
        let session = store.get_review(&session_ref).unwrap();
        assert_eq!(session.reply_comments, vec![comment]);
        assert!(session.review_comments.is_empty());
        let target = session.reply_comments[0].reply_to.as_deref().unwrap();
        assert_eq!(target.thread_id, "PRRT_a");
        assert_eq!(target.root_comment_id.as_deref(), Some("C1"));
        assert_eq!(target.path.as_deref(), Some("src/lib.rs"));
        assert_eq!(target.line, Some(7));
        assert_eq!(target.side, Some(LineSide::New));
        assert_eq!(target.root_author.as_deref(), Some("user0"));
    }

    #[test]
    fn should_add_reply_by_reply_comment_id() {
        // given
        let temp = tempdir().unwrap();
        let store = ReviewStore::with_reviews_dir(temp.path().join("reviews"));
        let session_ref = store.save_review(&pr_session_with_threads()).unwrap();

        // when the id names a reply (not the root) of the thread
        add_reply(&store, &session_ref, "C2").unwrap();

        // then it resolves to the thread and its root comment
        let session = store.get_review(&session_ref).unwrap();
        let target = session.reply_comments[0].reply_to.as_deref().unwrap();
        assert_eq!(target.thread_id, "PRRT_a");
        assert_eq!(target.root_comment_id.as_deref(), Some("C1"));
    }

    #[test]
    fn should_reject_unknown_reply_target() {
        // given
        let temp = tempdir().unwrap();
        let store = ReviewStore::with_reviews_dir(temp.path().join("reviews"));
        let session_ref = store.save_review(&pr_session_with_threads()).unwrap();

        // when
        let err = add_reply(&store, &session_ref, "PRRT_nope").unwrap_err();

        // then
        let TuicrError::InvalidInput(message) = err else {
            panic!("expected InvalidInput");
        };
        assert!(message.contains("PRRT_nope"), "got {message}");
        assert!(message.contains("review threads"), "got {message}");
        assert!(
            store
                .get_review(&session_ref)
                .unwrap()
                .reply_comments
                .is_empty()
        );
    }

    #[test]
    fn should_reject_reply_in_local_session() {
        let session = test_session(PathBuf::from("/tmp/repo"));
        let err = resolve_reply_target(&session, "PRRT_a").unwrap_err();
        assert!(
            matches!(&err, TuicrError::InvalidInput(m) if m.contains("only in PR sessions")),
            "got {err:?}"
        );
    }

    #[test]
    fn should_reject_reply_when_forge_does_not_support_replies() {
        // given a snapshot written for a forge without reply support
        let mut session = pr_session_with_threads();
        session.replies_supported = false;

        // when
        let err = resolve_reply_target(&session, "PRRT_a").unwrap_err();

        // then
        assert!(
            matches!(&err, TuicrError::InvalidInput(m) if m == "GitHub replies are not supported"),
            "got {err:?}"
        );
    }

    #[test]
    fn should_accept_reply_to_resolved_thread() {
        let session = pr_session_with_threads();
        let target = resolve_reply_target(&session, "PRRT_b").unwrap();
        assert_eq!(target.thread_id, "PRRT_b");
    }

    #[test]
    fn should_build_reply_from_flat_and_nested_json() {
        for input in [
            r#"{"reply_to":"PRRT_a","content":"ok"}"#,
            r#"{"target":{"type":"reply","thread_id":"PRRT_a"},"content":"ok"}"#,
            r#"{"target":{"thread_id":"PRRT_a"},"content":"ok"}"#,
        ] {
            let mut options = reply_options("unused");
            options.reply_to = None;
            options.content = None;
            options.input = Some(input.to_string());

            let parts = build_add_request_parts(options).unwrap();

            assert_eq!(parts.reply_to.as_deref(), Some("PRRT_a"), "input {input}");
        }
    }

    #[test]
    fn should_reject_reply_target_with_line_in_json() {
        for input in [
            r#"{"reply_to":"PRRT_a","file":"src/lib.rs","line":3,"content":"ok"}"#,
            r#"{"reply_to":"PRRT_a","target":{"type":"review"},"content":"ok"}"#,
            r#"{"target":{"type":"reply","thread_id":"PRRT_a","file":"src/lib.rs","line":3},"content":"ok"}"#,
        ] {
            let mut options = reply_options("unused");
            options.reply_to = None;
            options.content = None;
            options.input = Some(input.to_string());

            let err = build_add_request_parts(options).unwrap_err();

            assert!(matches!(err, TuicrError::InvalidInput(_)), "input {input}");
        }
    }

    #[test]
    fn should_show_reply_to_in_comments_output() {
        // given a line comment and a reply draft
        let temp = tempdir().unwrap();
        let store = ReviewStore::with_reviews_dir(temp.path().join("reviews"));
        let mut session = pr_session_with_threads();
        session.add_file(PathBuf::from("src/lib.rs"), FileStatus::Modified, 0);
        let session_ref = store.save_review(&session).unwrap();
        store
            .add_comment(
                &session_ref,
                AddCommentRequest {
                    target: CommentTarget::Line {
                        path: PathBuf::from("src/lib.rs"),
                        line: 3,
                        side: LineSide::New,
                    },
                    content: "line".to_string(),
                    comment_type: CommentType::None,
                    author: "bot".to_string(),
                    commit_id: None,
                },
            )
            .unwrap();
        let reply = add_reply(&store, &session_ref, "PRRT_a").unwrap();

        // when
        let comments = collect_comments(&store.get_review(&session_ref).unwrap());

        // then the reply is listed after the line comment, with its target
        assert_eq!(comments.len(), 2);
        let value = serde_json::to_value(&comments).unwrap();
        assert!(value[0].get("reply_to").is_none());
        assert_eq!(value[1]["id"], reply.id);
        assert_eq!(value[1]["location"], "src/lib.rs:7 (reply)");
        assert_eq!(value[1]["path"], "src/lib.rs");
        assert_eq!(value[1]["start_line"], 7);
        assert_eq!(value[1]["reply_to"]["thread_id"], "PRRT_a");
        assert_eq!(value[1]["reply_to"]["root_comment_id"], "C1");
        assert_eq!(value[1]["reply_to"]["root_author"], "user0");
    }

    #[test]
    fn should_label_review_level_reply_location() {
        let target = ReplyTarget {
            thread_id: "T".to_string(),
            root_comment_id: None,
            path: None,
            line: None,
            side: None,
            root_author: None,
        };
        assert_eq!(reply_location(&target), "review (reply)");
    }

    #[test]
    fn should_store_no_path_for_reply_to_review_level_thread() {
        // given a review-level thread (no path, no line) in the snapshot
        let mut session = pr_session_with_threads();
        let mut general = thread_ref("NOTE_1", &["C9"], false, false);
        general.path = String::new();
        general.line = None;
        session.remote_threads.push(general);

        // when
        let target = resolve_reply_target(&session, "NOTE_1").unwrap();

        // then the reply is labeled as review-level
        assert_eq!(target.path, None);
        assert_eq!(reply_location(&target), "review (reply)");
    }

    #[test]
    fn should_delete_reply_comment() {
        // given a stored reply draft
        let temp = tempdir().unwrap();
        let store = ReviewStore::with_reviews_dir(temp.path().join("reviews"));
        let session_ref = store.save_review(&pr_session_with_threads()).unwrap();
        let reply = add_reply(&store, &session_ref, "PRRT_a").unwrap();

        // when deleting it by id
        let deleted = store.delete_comment(&session_ref, &reply.id).unwrap();

        // then it is gone, and the snapshot is untouched
        assert!(deleted);
        let session = store.get_review(&session_ref).unwrap();
        assert!(session.reply_comments.is_empty());
        assert_eq!(session.remote_threads.len(), 2);
    }
}
