//! The place under the tuicr cursor (or the visual selection) and its
//! readable text. See `docs/AGENT_ASK.md` section 3. `tuicr where` sends it
//! to the agent, and the ask message (section 5) uses the same text.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::app::{
    AnnotatedLine, App, DiffSource, DiffViewMode, FileTreeItem, FocusedPanel, InputMode,
    STAGED_SELECTION_ID, UNSTAGED_SELECTION_ID,
};
use crate::model::{DiffFile, DiffLine, FileStatus, LineOrigin, LineSide};
use crate::slug::Slug;

/// At most this many entries in [`Place::lines`].
pub const MAX_PLACE_LINES: usize = 200;
/// At most this many diff lines in [`PlaceHunk::text`].
pub const MAX_HUNK_LINES: usize = 300;
/// At most this many lines of a comment or thread in the readable text.
const MAX_NOTE_LINES: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PlaceKind {
    Cursor,
    Selection,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlaceLine {
    pub old: Option<u32>,
    pub new: Option<u32>,
    /// `+`, `-` or a space.
    pub origin: String,
    /// The raw source text (tabs not expanded).
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlaceHunk {
    pub header: String,
    /// One line per diff line with its `+`/`-`/space prefix, at most
    /// [`MAX_HUNK_LINES`], then `… N more lines`.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlaceComment {
    /// The configured label of the comment type; `null` for an untyped one.
    #[serde(rename = "type")]
    pub comment_type: Option<String>,
    pub author: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlaceThread {
    pub id: String,
    pub author: Option<String>,
    pub path: String,
    pub line: Option<u32>,
    /// The first comment, then `@author: body` for each reply, split by a
    /// blank line.
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlacePr {
    pub slug: String,
    pub url: String,
    pub number: u64,
    pub title: String,
    pub base_sha: String,
    pub head_sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlaceSource {
    /// `unstaged`, `staged`, `staged_and_unstaged`, `working_tree`,
    /// `commits`, `working_tree_and_commits` or `pr`.
    pub kind: String,
    /// The selected commits, newest first (commit range, PR subset).
    pub commits: Vec<String>,
    pub pr: Option<PlacePr>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Place {
    pub kind: PlaceKind,
    pub file: String,
    pub old_file: Option<String>,
    pub status: String,
    /// `null` for a place that is the file only.
    pub side: Option<LineSide>,
    /// Line numbers on `side`; `null` for a place that is the file only.
    pub start: Option<u32>,
    pub end: Option<u32>,
    pub lines: Vec<PlaceLine>,
    /// Lines of the place that are not in `lines` (the limit).
    #[serde(skip)]
    pub more_lines: usize,
    pub hunk: Option<PlaceHunk>,
    pub comment: Option<PlaceComment>,
    pub thread: Option<PlaceThread>,
    pub source: PlaceSource,
    pub checkout: Option<String>,
    /// The source text of the `end` line (the anchor of an answer, see
    /// `AnswerAnchor`); `None` when the place has no lines.
    #[serde(skip)]
    pub end_text: Option<String>,
}

impl Place {
    /// `src/app.rs:120-124`, `src/app.rs:120` or `src/app.rs`.
    pub fn label(&self) -> String {
        match (self.start, self.end) {
            (Some(start), Some(end)) if start != end => format!("{}:{start}-{end}", self.file),
            (Some(start), _) => format!("{}:{start}", self.file),
            _ => self.file.clone(),
        }
    }
}

/// Who answers: the fields of `ping` and of the registry file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Identity {
    pub name: String,
    pub pid: u32,
    pub cwd: String,
    pub repo_root: String,
    pub target: String,
    pub slug: String,
    /// More about the target for the readable text, for example
    /// `(head 1a2b3c4, base 9f8e7d6)` in PR mode. Not sent by `ping`.
    #[serde(skip)]
    pub target_detail: String,
}

impl Identity {
    /// `slug` is `App::session_slug` (the caller caches it: it opens the
    /// repository).
    pub fn new(app: &App, name: &str, pid: u32, cwd: &Path, slug: String) -> Self {
        Self {
            name: name.to_string(),
            pid,
            cwd: cwd.to_string_lossy().into_owned(),
            repo_root: checkout(app)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            target: target_text(app),
            slug,
            target_detail: target_detail(app),
        }
    }
}

/// More about the target: the PR head and base, and the selected commits
/// when they are a part of the target, for example
/// `(head 1a2b3c4, base 9f8e7d6; selected commit 5e6f7a8)`.
fn target_detail(app: &App) -> String {
    let mut parts = Vec::new();
    if let DiffSource::PullRequest(pr) = &app.diff_source {
        parts.push(format!(
            "head {}, base {}",
            short_sha(&pr.key.head_sha),
            short_sha(&pr.base_sha)
        ));
    }
    match selected_subset(app) {
        Some(ids) if ids.is_empty() => parts.push("working tree only".to_string()),
        Some(ids) => {
            let oldest_first: Vec<String> = ids.into_iter().rev().collect();
            parts.push(format!("selected {}", commits_text(&oldest_first)));
        }
        None => {}
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("({})", parts.join("; "))
    }
}

/// The selected commits (newest first) when the selection is a strict part
/// of the target's commits: a subset of a commit range (empty when only the
/// working-tree rows are picked) or of a PR.
fn selected_subset(app: &App) -> Option<Vec<String>> {
    let (start, end) = app.commit_selection_range?;
    match &app.diff_source {
        DiffSource::CommitRange(ids) | DiffSource::StagedUnstagedAndCommits(ids) => {
            let picked: Vec<String> = (start..=end)
                .filter_map(|i| app.review_commits.get(i))
                .filter(|c| c.id != STAGED_SELECTION_ID && c.id != UNSTAGED_SELECTION_ID)
                .map(|c| c.id.clone())
                .collect();
            (picked.len() < ids.len()).then_some(picked)
        }
        DiffSource::PullRequest(_) => (start > 0 || end + 1 < app.pr_commits.len()).then(|| {
            (start..=end)
                .filter_map(|i| app.pr_commits.get(i))
                .map(|c| c.oid.clone())
                .collect()
        }),
        _ => None,
    }
}

/// The review target that an answer belongs to (docs/AGENT_ASK.md section
/// 7): the checkout, the target, the PR head and base, and the selected
/// commits. Another target, a new PR head or another commit selection gives
/// another key.
pub fn target_key(app: &App) -> String {
    let root = checkout(app).unwrap_or_default();
    format!(
        "{}\n{}\n{}\n{}",
        root.display(),
        source_text(app),
        target_detail(app),
        source(app).commits.join(",")
    )
}

/// The source text of line `line` on `side` of the file `path` (a display
/// path), when the diff shows it (in a hunk or in expanded context).
pub fn line_text<'a>(app: &'a App, path: &str, side: LineSide, line: u32) -> Option<&'a str> {
    let file_idx = app
        .diff_files
        .iter()
        .position(|f| f.display_path().to_string_lossy() == path)?;
    lines_in_range(app, file_idx, side, line, line)
        .first()
        .map(|(_, line)| line.source_content())
}

fn short_sha(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// The directory of the checkout: `vcs_info.root_path` when it is a real
/// directory, else (PR mode, where it is the synthetic `forge:` identity) the
/// local checkout of the forge backend.
pub fn checkout(app: &App) -> Option<PathBuf> {
    let root = if app.vcs_info.root_path.is_absolute() {
        Some(app.vcs_info.root_path.clone())
    } else {
        app.forge_backend
            .as_deref()
            .and_then(|backend| backend.local_checkout_path())
    };
    // Without a trailing `/` (git reports the work tree with one).
    root.map(|path| path.components().collect())
}

fn short_ids(ids: &[String]) -> Vec<&str> {
    ids.iter().map(|id| short_sha(id)).collect()
}

fn commits_text(ids: &[String]) -> String {
    let short = short_ids(ids);
    match short.as_slice() {
        [] => "no commits".to_string(),
        [one] => format!("commit {one}"),
        // `A^..B`: the oldest commit is in the range (as in git).
        [first, .., last] => format!("commits {first}^..{last}"),
    }
}

/// A short text for the review target: `unstaged changes`,
/// `commits abc1234^..def5678`, `PR gh:owner/repo/pr/12`, ...
pub fn target_text(app: &App) -> String {
    if app.input_mode == InputMode::CommitSelect && app.diff_files.is_empty() {
        return "target selector".to_string();
    }
    source_text(app)
}

/// [`target_text`] of the diff source.
fn source_text(app: &App) -> String {
    match &app.diff_source {
        DiffSource::WorkingTree => "working tree".to_string(),
        DiffSource::Staged => "staged changes".to_string(),
        DiffSource::Unstaged => "unstaged changes".to_string(),
        DiffSource::StagedAndUnstaged => "staged and unstaged changes".to_string(),
        DiffSource::CommitRange(ids) => commits_text(ids),
        DiffSource::StagedUnstagedAndCommits(ids) => {
            format!("{} and working tree", commits_text(ids))
        }
        DiffSource::PullRequest(pr) => format!("PR {}", Slug::from(&pr.key)),
        DiffSource::Piped => "piped diff".to_string(),
    }
}

/// The name of the input mode for `where` and `Place: none (<mode>)`.
pub fn mode_name(app: &App) -> &'static str {
    match app.input_mode {
        InputMode::Normal => match app.focused_panel {
            FocusedPanel::Diff => "normal",
            FocusedPanel::FileList => "file tree",
            FocusedPanel::Comments => "comment list",
            FocusedPanel::CommitSelector => "commit selector",
        },
        InputMode::Comment => "comment",
        InputMode::Command => "command",
        InputMode::Search => "search",
        InputMode::Help => "help",
        InputMode::MessageDetails => "message details",
        InputMode::Summary => "summary",
        InputMode::Confirm => "confirm",
        InputMode::CommitSelect => "target selector",
        InputMode::VisualSelect => "visual",
        InputMode::SubmitResolver => "submit resolver",
        InputMode::SubmitConfirm => "submit confirm",
        InputMode::SubmitActionPicker => "submit picker",
        InputMode::ThemePicker => "theme picker",
        InputMode::FilePicker => "file picker",
        InputMode::AskPrompt => "ask",
        InputMode::AskBridgePicker => "ask picker",
        InputMode::Answers => "answers",
    }
}

fn status_text(status: FileStatus) -> &'static str {
    match status {
        FileStatus::Added => "added",
        FileStatus::Modified => "modified",
        FileStatus::Deleted => "deleted",
        FileStatus::Renamed => "renamed",
        FileStatus::Copied => "copied",
    }
}

fn origin_prefix(origin: LineOrigin) -> char {
    match origin {
        LineOrigin::Context => ' ',
        LineOrigin::Addition => '+',
        LineOrigin::Deletion => '-',
    }
}

fn place_line(line: &DiffLine) -> PlaceLine {
    PlaceLine {
        old: line.old_lineno,
        new: line.new_lineno,
        origin: origin_prefix(line.origin).to_string(),
        text: line.source_content().to_string(),
    }
}

fn number_on(line: &DiffLine, side: LineSide) -> Option<u32> {
    match side {
        LineSide::Old => line.old_lineno,
        LineSide::New => line.new_lineno,
    }
}

/// `prefer` when the line has it, else the other side.
fn clamp_side(line: &DiffLine, prefer: LineSide) -> LineSide {
    match (prefer, line.old_lineno, line.new_lineno) {
        (LineSide::Old, None, Some(_)) => LineSide::New,
        (LineSide::New, Some(_), None) => LineSide::Old,
        _ => prefer,
    }
}

fn more_lines_text(count: usize) -> String {
    if count == 1 {
        "… 1 more line".to_string()
    } else {
        format!("… {count} more lines")
    }
}

/// The hunk `hunk_idx` of `file`: at most [`MAX_HUNK_LINES`] lines around
/// `focus` (a line of the hunk; the start of the hunk when `None`).
fn hunk_of(file: &DiffFile, hunk_idx: usize, focus: Option<&DiffLine>) -> Option<PlaceHunk> {
    let hunk = file.hunks.get(hunk_idx)?;
    let len = hunk.lines.len();
    let at = focus
        .and_then(|focus| hunk.lines.iter().position(|l| std::ptr::eq(l, focus)))
        .unwrap_or(0);
    let start = at
        .saturating_sub(MAX_HUNK_LINES / 2)
        .min(len.saturating_sub(MAX_HUNK_LINES));
    let end = (start + MAX_HUNK_LINES).min(len);
    let mut text = Vec::new();
    if start > 0 {
        let s = if start == 1 { "" } else { "s" };
        text.push(format!("… {start} earlier line{s}"));
    }
    text.extend(
        hunk.lines[start..end]
            .iter()
            .map(|line| format!("{}{}", origin_prefix(line.origin), line.source_content())),
    );
    if end < len {
        text.push(more_lines_text(len - end));
    }
    Some(PlaceHunk {
        header: hunk.header.clone(),
        text: text.join("\n"),
    })
}

/// One diff row resolved to its source line.
struct Row<'a> {
    file_idx: usize,
    /// `None` for an expanded context line (outside every hunk).
    hunk_idx: Option<usize>,
    line: &'a DiffLine,
}

/// The source line of annotation `idx`. In side-by-side view `side` picks
/// the column (and falls back to the other one when the row has no line
/// there, unless `strict`).
fn row_at(app: &App, idx: usize, side: LineSide, strict: bool) -> Option<Row<'_>> {
    match app.line_annotations.get(idx)? {
        AnnotatedLine::DiffLine {
            file_idx,
            hunk_idx,
            line_idx,
            ..
        } => {
            let line = app
                .diff_files
                .get(*file_idx)?
                .hunks
                .get(*hunk_idx)?
                .lines
                .get(*line_idx)?;
            Some(Row {
                file_idx: *file_idx,
                hunk_idx: Some(*hunk_idx),
                line,
            })
        }
        AnnotatedLine::SideBySideLine {
            file_idx,
            hunk_idx,
            del_line_idx,
            add_line_idx,
            ..
        } => {
            let (first, second) = match side {
                LineSide::Old => (*del_line_idx, *add_line_idx),
                LineSide::New => (*add_line_idx, *del_line_idx),
            };
            let line_idx = if strict { first? } else { first.or(second)? };
            let line = app
                .diff_files
                .get(*file_idx)?
                .hunks
                .get(*hunk_idx)?
                .lines
                .get(line_idx)?;
            Some(Row {
                file_idx: *file_idx,
                hunk_idx: Some(*hunk_idx),
                line,
            })
        }
        AnnotatedLine::ExpandedContext { gap_id, line_idx } => Some(Row {
            file_idx: gap_id.file_idx,
            hunk_idx: None,
            line: app.get_expanded_line(gap_id, *line_idx)?,
        }),
        _ => None,
    }
}

/// The lines of `file_idx` with a number on `side` in `start..=end`, from the
/// hunks and the expanded context, in line order.
fn lines_in_range(
    app: &App,
    file_idx: usize,
    side: LineSide,
    start: u32,
    end: u32,
) -> Vec<(Option<usize>, &DiffLine)> {
    let Some(file) = app.diff_files.get(file_idx) else {
        return Vec::new();
    };
    let in_range = |line: &DiffLine| number_on(line, side).is_some_and(|n| n >= start && n <= end);
    let mut found: Vec<(Option<usize>, &DiffLine)> = file
        .hunks
        .iter()
        .enumerate()
        .flat_map(|(hunk_idx, hunk)| hunk.lines.iter().map(move |line| (Some(hunk_idx), line)))
        .filter(|(_, line)| in_range(line))
        .collect();
    for expanded in [&app.expanded_top, &app.expanded_bottom] {
        for (gap_id, lines) in expanded {
            if gap_id.file_idx != file_idx {
                continue;
            }
            for line in lines.iter().filter(|line| in_range(line)) {
                if !found
                    .iter()
                    .any(|(_, seen)| number_on(seen, side) == number_on(line, side))
                {
                    found.push((None, line));
                }
            }
        }
    }
    found.sort_by_key(|(_, line)| number_on(line, side));
    found
}

fn source(app: &App) -> PlaceSource {
    let selected = selected_subset(app);
    let newest_first = |ids: &[String]| ids.iter().rev().cloned().collect::<Vec<_>>();
    match &app.diff_source {
        DiffSource::WorkingTree => simple_source("working_tree"),
        DiffSource::Staged => simple_source("staged"),
        DiffSource::Unstaged => simple_source("unstaged"),
        DiffSource::StagedAndUnstaged => simple_source("staged_and_unstaged"),
        // A snapshot from stdin: no commits.
        DiffSource::Piped => simple_source("piped"),
        DiffSource::CommitRange(ids) => PlaceSource {
            kind: "commits".to_string(),
            commits: selected.unwrap_or_else(|| newest_first(ids)),
            pr: None,
        },
        DiffSource::StagedUnstagedAndCommits(ids) => PlaceSource {
            kind: "working_tree_and_commits".to_string(),
            commits: selected.unwrap_or_else(|| newest_first(ids)),
            pr: None,
        },
        DiffSource::PullRequest(pr) => {
            PlaceSource {
                kind: "pr".to_string(),
                // The whole PR is no subset: no commit list then.
                commits: selected.unwrap_or_default(),
                pr: Some(PlacePr {
                    slug: Slug::from(&pr.key).to_string(),
                    url: pr.url.clone(),
                    number: pr.key.number,
                    title: pr.title.clone(),
                    base_sha: pr.base_sha.clone(),
                    head_sha: pr.key.head_sha.clone(),
                }),
            }
        }
    }
}

fn simple_source(kind: &str) -> PlaceSource {
    PlaceSource {
        kind: kind.to_string(),
        commits: Vec::new(),
        pr: None,
    }
}

/// A place of `file_idx` with no lines yet (the file only).
fn file_place(app: &App, file_idx: usize, kind: PlaceKind) -> Option<Place> {
    let file = app.diff_files.get(file_idx)?;
    let display = file.display_path();
    let old_file = file
        .old_path
        .as_ref()
        .filter(|old| *old != display)
        .map(|old| old.to_string_lossy().into_owned());
    Some(Place {
        kind,
        file: display.to_string_lossy().into_owned(),
        old_file,
        status: status_text(file.status).to_string(),
        side: None,
        start: None,
        end: None,
        lines: Vec::new(),
        more_lines: 0,
        hunk: None,
        comment: None,
        thread: None,
        source: source(app),
        checkout: checkout(app).map(|p| p.to_string_lossy().into_owned()),
        end_text: None,
    })
}

/// Fill the lines of `place` from `rows`: `side` is the side of the numbers.
fn set_lines(place: &mut Place, side: LineSide, rows: &[&DiffLine]) {
    let numbers: Vec<u32> = rows.iter().filter_map(|l| number_on(l, side)).collect();
    place.side = Some(side);
    place.start = numbers.first().copied();
    place.end = numbers.last().copied();
    place.lines = rows
        .iter()
        .take(MAX_PLACE_LINES)
        .map(|l| place_line(l))
        .collect();
    place.more_lines = rows.len().saturating_sub(MAX_PLACE_LINES);
    place.end_text = rows
        .iter()
        .rev()
        .find(|l| number_on(l, side).is_some() && number_on(l, side) == place.end)
        .map(|l| l.source_content().to_string());
}

/// A place on `start..=end` of `side` in `file_idx` (a comment or a thread).
fn anchored_place(
    app: &App,
    file_idx: usize,
    side: LineSide,
    start: u32,
    end: u32,
) -> Option<Place> {
    let mut place = file_place(app, file_idx, PlaceKind::Cursor)?;
    let found = lines_in_range(app, file_idx, side, start, end);
    let rows: Vec<&DiffLine> = found.iter().map(|(_, line)| *line).collect();
    set_lines(&mut place, side, &rows);
    // A line that is not in the diff any more still names the place.
    place.start = place.start.or(Some(start));
    place.end = place.end.or(Some(end));
    let file = &app.diff_files[file_idx];
    place.hunk = found
        .iter()
        .rev()
        .find_map(|(hunk_idx, line)| Some(((*hunk_idx)?, *line)))
        .and_then(|(hunk_idx, line)| hunk_of(file, hunk_idx, Some(line)));
    Some(place)
}

fn local_comment(app: &App, comment: &crate::model::Comment) -> PlaceComment {
    let label = app.comment_type_label(&comment.comment_type);
    PlaceComment {
        comment_type: (!label.is_empty()).then_some(label),
        author: Some(comment.author.clone()),
        text: comment.content.clone(),
    }
}

fn thread_place(app: &App, thread_idx: usize) -> Option<Place> {
    let thread = app.forge_review_threads.get(thread_idx)?;
    let text = thread
        .comments
        .iter()
        .enumerate()
        .map(|(i, c)| {
            if i == 0 {
                c.body.clone()
            } else {
                format!("@{}: {}", c.author.as_deref().unwrap_or("?"), c.body)
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let place_thread = PlaceThread {
        id: thread.id.clone(),
        author: thread.comments.first().and_then(|c| c.author.clone()),
        path: thread.path.clone(),
        line: thread.line,
        text,
    };
    let file_idx = app
        .diff_files
        .iter()
        .position(|f| f.display_path().to_string_lossy() == thread.path.as_str())?;
    let side = thread.side.line_side();
    let mut place = match thread.line {
        Some(line) => anchored_place(app, file_idx, side, line, line)?,
        None => file_place(app, file_idx, PlaceKind::Cursor)?,
    };
    place.thread = Some(place_thread);
    Some(place)
}

/// True when the mode is a modal over the diff: no place then.
fn is_modal(mode: InputMode) -> bool {
    !matches!(
        mode,
        InputMode::Normal
            | InputMode::VisualSelect
            | InputMode::Command
            | InputMode::Search
            | InputMode::Comment
            | InputMode::AskPrompt
    )
}

/// The place under the cursor, or the visual selection. `None` when the
/// cursor is not on a diff line: the overview, the file tree on a directory,
/// the commit selector, a modal.
pub fn place(app: &App) -> Option<Place> {
    if is_modal(app.input_mode) {
        return None;
    }
    if app.input_mode == InputMode::VisualSelect
        && let Some(selection) = app.visual_selection
    {
        return selection_place(app, selection);
    }
    match app.focused_panel {
        FocusedPanel::CommitSelector => None,
        FocusedPanel::FileList => match app.get_selected_tree_item()? {
            FileTreeItem::File { file_idx, .. } => file_place(app, file_idx, PlaceKind::Cursor),
            FileTreeItem::Directory { .. } => None,
        },
        FocusedPanel::Diff | FocusedPanel::Comments => cursor_place(app),
    }
}

fn cursor_place(app: &App) -> Option<Place> {
    let idx = app.diff_state.cursor_line;
    let annotation = app.line_annotations.get(idx)?;
    match annotation {
        AnnotatedLine::DiffLine { .. }
        | AnnotatedLine::SideBySideLine { .. }
        | AnnotatedLine::ExpandedContext { .. } => {
            let prefer = app.effective_cursor_side();
            let row = row_at(app, idx, prefer, false)?;
            let side = clamp_side(row.line, prefer);
            let mut place = file_place(app, row.file_idx, PlaceKind::Cursor)?;
            set_lines(&mut place, side, &[row.line]);
            place.hunk = row.hunk_idx.and_then(|hunk_idx| {
                hunk_of(&app.diff_files[row.file_idx], hunk_idx, Some(row.line))
            });
            Some(place)
        }
        AnnotatedLine::LineComment {
            file_idx,
            line,
            side,
            comment_idx,
        } => {
            let path = app.diff_files.get(*file_idx)?.display_path();
            let comment = app
                .session
                .files
                .get(path)?
                .line_comments
                .get(line)?
                .get(*comment_idx)?;
            let (start, end) = comment
                .line_range
                .map_or((*line, *line), |range| (range.start, range.end));
            let mut place = anchored_place(app, *file_idx, *side, start, end)?;
            place.comment = Some(local_comment(app, comment));
            Some(place)
        }
        AnnotatedLine::FileComment {
            file_idx,
            comment_idx,
        } => {
            let path = app.diff_files.get(*file_idx)?.display_path();
            let comment = app
                .session
                .files
                .get(path)?
                .file_comments
                .get(*comment_idx)?;
            let mut place = file_place(app, *file_idx, PlaceKind::Cursor)?;
            place.comment = Some(local_comment(app, comment));
            Some(place)
        }
        AnnotatedLine::RemoteThreadLine { .. } | AnnotatedLine::ReplyDraft { .. } => {
            thread_place(app, app.thread_idx_at_cursor()?)
        }
        // An answer box: the place of its anchor (a question that follows).
        AnnotatedLine::AgentAnswerLine {
            file_idx,
            answer_idx,
            ..
        } => {
            let anchor = &app.agent_answers.get(*answer_idx)?.anchor;
            match anchor.line {
                Some(line) => anchored_place(app, *file_idx, anchor.side, line, line),
                None => file_place(app, *file_idx, PlaceKind::Cursor),
            }
        }
        AnnotatedLine::HunkHeader { file_idx, hunk_idx } => {
            let mut place = file_place(app, *file_idx, PlaceKind::Cursor)?;
            place.hunk = hunk_of(&app.diff_files[*file_idx], *hunk_idx, None);
            Some(place)
        }
        AnnotatedLine::FileHeader { file_idx }
        | AnnotatedLine::ReviewedBanner { file_idx }
        | AnnotatedLine::BinaryOrEmpty { file_idx } => {
            file_place(app, *file_idx, PlaceKind::Cursor)
        }
        AnnotatedLine::Expander { gap_id, .. } | AnnotatedLine::HiddenLines { gap_id, .. } => {
            file_place(app, gap_id.file_idx, PlaceKind::Cursor)
        }
        AnnotatedLine::PrInfoLine { .. }
        | AnnotatedLine::IssueCommentsHeader
        | AnnotatedLine::IssueComment { .. }
        | AnnotatedLine::ReviewCommentsHeader
        | AnnotatedLine::ReviewComment { .. }
        | AnnotatedLine::RemoteReviewSummaryLine { .. }
        | AnnotatedLine::Spacing => None,
    }
}

/// The diff lines of the selection. Rows that are not diff lines are
/// skipped, and so are the rows of other files than the first line's. In
/// side-by-side view only the column of the selection counts; in unified
/// view every line of the range does.
fn selection_place(app: &App, selection: crate::app::VisualSelection) -> Option<Place> {
    let (start, end) = selection.ordered();
    let side = selection.anchor.side;
    let strict = app.diff_view_mode == DiffViewMode::SideBySide;
    let mut file_idx = None;
    let mut rows: Vec<Row<'_>> = Vec::new();
    for idx in start.annotation_idx..=end.annotation_idx {
        let Some(row) = row_at(app, idx, side, strict) else {
            continue;
        };
        if *file_idx.get_or_insert(row.file_idx) != row.file_idx {
            continue;
        }
        rows.push(row);
    }
    let file_idx = file_idx?;
    let lines: Vec<&DiffLine> = rows.iter().map(|row| row.line).collect();
    // The side of the numbers: the selection's, unless no line has it.
    let side = if lines.iter().any(|l| number_on(l, side).is_some()) {
        side
    } else {
        match side {
            LineSide::Old => LineSide::New,
            LineSide::New => LineSide::Old,
        }
    };
    let mut place = file_place(app, file_idx, PlaceKind::Selection)?;
    set_lines(&mut place, side, &lines);
    place.hunk = rows
        .iter()
        .find_map(|row| Some((row.hunk_idx?, row.line)))
        .and_then(|(hunk_idx, line)| hunk_of(&app.diff_files[file_idx], hunk_idx, Some(line)));
    Some(place)
}

/// A code fence longer than any backtick run in `text` (at least 3).
pub fn fence_for(text: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for ch in text.chars() {
        if ch == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat((longest + 1).max(3))
}

fn push_fenced(out: &mut Vec<String>, lang: &str, body: &str) {
    let fence = fence_for(body);
    out.push(format!("{fence}{lang}"));
    out.push(body.to_string());
    out.push(fence);
}

/// The first [`MAX_NOTE_LINES`] lines of `text`, inline when it is one line.
fn note_text(text: &str) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    match lines.as_slice() {
        [] => String::new(),
        [one] => format!(" {one}"),
        _ => {
            let mut out: Vec<String> = lines
                .iter()
                .take(MAX_NOTE_LINES)
                .map(|l| l.to_string())
                .collect();
            if lines.len() > MAX_NOTE_LINES {
                out.push(more_lines_text(lines.len() - MAX_NOTE_LINES));
            }
            format!("\n{}", out.join("\n"))
        }
    }
}

/// The readable text of a place (docs/AGENT_ASK.md section 3): the first line
/// names the instance, the root and the target; then the place, its lines,
/// its hunk and the comment or thread on it.
pub fn readable_text(identity: &Identity, place: Option<&Place>, mode: &str) -> String {
    // Paths are relative to the checkout; a PR without one has no root.
    let root = if identity.repo_root.is_empty() {
        "no local checkout"
    } else {
        &identity.repo_root
    };
    let mut target = identity.target.clone();
    if !identity.target_detail.is_empty() {
        target.push(' ');
        target.push_str(&identity.target_detail);
    }
    let mut out = vec![format!("tuicr {} · {root} · {target}", identity.name)];
    let Some(place) = place else {
        out.push(format!("Place: none ({mode})"));
        return out.join("\n");
    };

    let kind = match place.kind {
        PlaceKind::Cursor => "cursor",
        PlaceKind::Selection => "selection",
    };
    let mut what = match (place.side, place.start) {
        (Some(side), Some(_)) => {
            let side = match side {
                LineSide::Old => "old",
                LineSide::New => "new",
            };
            format!("{side} side, {kind}")
        }
        _ => format!("file, {}", place.status),
    };
    if let Some(old) = &place.old_file {
        what.push_str(&format!("; was {old}"));
    }
    out.push(format!("Place: {} ({what})", place.label()));

    if !place.lines.is_empty() {
        let mut body: Vec<String> = place
            .lines
            .iter()
            .map(|l| format!("{}{}", l.origin, l.text))
            .collect();
        if place.more_lines > 0 {
            body.push(more_lines_text(place.more_lines));
        }
        push_fenced(&mut out, "diff", &body.join("\n"));
    }
    if let Some(hunk) = &place.hunk {
        out.push(format!("Hunk {}:", hunk.header));
        push_fenced(&mut out, "diff", &hunk.text);
    }
    if let Some(comment) = &place.comment {
        let mut head = "Comment".to_string();
        if let Some(t) = &comment.comment_type {
            head.push_str(&format!(" ({t})"));
        }
        if let Some(author) = &comment.author {
            head.push_str(&format!(" by {author}"));
        }
        out.push(format!("{head}:{}", note_text(&comment.text)));
    }
    if let Some(thread) = &place.thread {
        let mut head = "Thread".to_string();
        if let Some(author) = &thread.author {
            head.push_str(&format!(" by @{author}"));
        }
        match thread.line {
            Some(line) => head.push_str(&format!(" on {}:{line}", thread.path)),
            None => head.push_str(&format!(" on {}", thread.path)),
        }
        out.push(format!("{head}:{}", note_text(&thread.text)));
    }
    out.join("\n")
}

#[cfg(test)]
pub(crate) mod tests;
