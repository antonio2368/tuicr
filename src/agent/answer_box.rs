//! The inline boxes of the answers from pi (docs/AGENT_ASK.md section 7,
//! phase B2): the box text, the index that places each box after its anchor
//! line, the annotation rows, and the `App` side of the keys on a box.
//!
//! A box goes after the rendered row that holds its anchor `(path, line,
//! side)`, after every comment and remote thread of that row; an answer with
//! no line goes after the file comments of its file. The annotation builder,
//! both renderers and the height paths all ask [`AnswerIndex`], so they agree
//! on the rows. An answer whose anchor is not rendered gets no box (it is
//! still in `:answers`).
//!
//! The answers are not comments: they are never in `session.files` or
//! `session.reply_comments`, so they are never saved, exported or submitted.

use std::collections::HashMap;
use std::path::Path;

use chrono::{DateTime, Local};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::answers::{AgentAnswer, AnswerState, Placement, cut};
use super::place;
use crate::app::{AnnotatedLine, App};
use crate::model::LineSide;
use crate::theme::Theme;
use crate::ui::styles;

/// The compass of the answers (the box heading and the navigator rows).
pub const ANSWER_ICON: &str = "🧭";

/// The content prefix of a box row: 4 pad cells, `│`, 2 spaces (as the
/// comment boxes, so the right-border painter closes it).
const BORDER_PREFIX: &str = "    │  ";
const BORDER_PREFIX_WIDTH: usize = 7;
const TOP_PREFIX: &str = "    ╭── ";
const TOP_PREFIX_WIDTH: usize = 8;

/// Below this box width a row can be wider than the viewport (the prefixes
/// alone take 8 cells), so the height paths measure the rows.
pub(crate) const MIN_FITTING_WIDTH: usize = 20;

/// The heading of an answer: `vega · 12:04 · reading 0:42`. No state when it
/// is done; a lost answer shows the reason.
pub fn heading_text(answer: &AgentAnswer, now: DateTime<Local>) -> String {
    let mut text = format!(
        "{} · {}",
        answer.bridge.name,
        answer.asked_at.format("%H:%M")
    );
    match answer.state {
        AnswerState::Done => {}
        AnswerState::Lost => {
            text.push_str(" · lost");
            if let Some(reason) = answer.reason.as_deref() {
                text.push_str(": ");
                text.push_str(reason);
            }
        }
        state => {
            let secs = (now - answer.asked_at).num_seconds().max(0);
            text.push_str(&format!(
                " · {} {}:{:02}",
                state.label(),
                secs / 60,
                secs % 60
            ));
        }
    }
    text
}

/// `text` cut to `max` cells, with `…` when it was longer.
fn fit(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > max {
            break;
        }
        used += w;
        out.push(c);
    }
    out.push('…');
    out
}

/// Word wrap of one line to `width` cells; a word wider than `width` is cut.
pub(crate) fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut row_width = 0;
    for word in text.split(' ') {
        let word_width = word.width();
        let needed = if row.is_empty() {
            word_width
        } else {
            row_width + 1 + word_width
        };
        if needed <= width {
            if !row.is_empty() {
                row.push(' ');
            }
            row.push_str(word);
            row_width = needed;
            continue;
        }
        if !row.is_empty() {
            rows.push(std::mem::take(&mut row));
            row_width = 0;
        }
        for c in word.chars() {
            let w = c.width().unwrap_or(0);
            if row_width + w > width && !row.is_empty() {
                rows.push(std::mem::take(&mut row));
                row_width = 0;
            }
            row.push(c);
            row_width += w;
        }
    }
    rows.push(row);
    rows
}

fn line_width(line: &Line<'_>) -> usize {
    line.spans.iter().map(|s| s.content.width()).sum()
}

/// The rows of a box after its heading at one width and markdown mode.
/// Kept on the answer (`AgentAnswer::box_cache`) until the text or the
/// state changes (`AgentAnswer::apply`) or the theme changes
/// (`App::set_theme`): the height paths ask for the rows of every box at
/// each cursor move and each frame, and markdown rendering is expensive.
#[derive(Debug)]
pub struct BoxCache {
    width: usize,
    render_markdown: bool,
    rows: Vec<Line<'static>>,
}

fn border_style(theme: &Theme) -> Style {
    // The same outline as the comment boxes.
    crate::ui::styles::comment_border_style(theme, theme.fg_primary)
}

/// The heading row: `╭── 🧭 vega · 12:04 · reading 0:42 ────`. Only a lost
/// answer gets the warning colour, on its heading.
fn heading_row(
    theme: &Theme,
    answer: &AgentAnswer,
    now: DateTime<Local>,
    width: usize,
) -> Line<'static> {
    let border = border_style(theme);
    let badge = if answer.state == AnswerState::Lost {
        border.fg(theme.message_warning_fg)
    } else {
        border
    }
    .add_modifier(Modifier::BOLD);
    let room = width.saturating_sub(TOP_PREFIX_WIDTH + ANSWER_ICON.width() + 3);
    let heading = fit(&heading_text(answer, now), room);
    let used = TOP_PREFIX_WIDTH + ANSWER_ICON.width() + 1 + heading.width() + 1;
    let fill = width.saturating_sub(used + 1).min(20);
    Line::from(vec![
        Span::styled(TOP_PREFIX, border),
        Span::styled(format!("{ANSWER_ICON} {heading} "), badge),
        Span::styled("─".repeat(fill), border),
    ])
}

/// The rows after the heading: the question, the answer so far, the
/// bottom border. They do not depend on the time.
fn body_rows(
    theme: &Theme,
    answer: &AgentAnswer,
    width: usize,
    render_markdown: bool,
) -> Vec<Line<'static>> {
    let border = border_style(theme);
    let question_style = Style::default()
        .fg(theme.fg_secondary)
        .add_modifier(Modifier::ITALIC);
    let body_style = Style::default().fg(theme.fg_primary);
    // One spare cell so an exact fit never wraps (as the comment boxes).
    let content_width = width.saturating_sub(BORDER_PREFIX_WIDTH + 2).max(1);

    let mut out = Vec::new();
    // The question, as a quote.
    for row in wrap_words(answer.question.trim(), content_width.saturating_sub(2)) {
        out.push(Line::from(vec![
            Span::styled(BORDER_PREFIX, border),
            Span::styled(format!("> {row}"), question_style),
        ]));
    }

    // The answer so far.
    let open = answer.state.is_open();
    let text = answer.text.trim_end();
    let mut body: Vec<Line<'static>> = if text.is_empty() {
        Vec::new()
    } else if render_markdown {
        crate::ui::markdown::render(text, content_width, theme, body_style)
    } else {
        text.split('\n')
            .flat_map(|line| wrap_words(line, content_width))
            .map(|row| Line::from(Span::styled(row, body_style)))
            .collect()
    };
    if open {
        // ` …` after the text while it still comes.
        let dots = Span::styled(" …", styles::dim_style(theme));
        match body.last_mut() {
            Some(last) if line_width(last) + 2 <= content_width => last.spans.push(dots),
            _ => body.push(Line::from(Span::styled("…", styles::dim_style(theme)))),
        }
    } else if body.is_empty() && answer.state != AnswerState::Lost {
        body.push(Line::from(Span::styled(
            "(empty answer)",
            styles::dim_style(theme),
        )));
    }
    for line in body {
        let mut spans = vec![Span::styled(BORDER_PREFIX, border)];
        spans.extend(line.spans);
        out.push(Line::from(spans));
    }

    out.push(Line::from(Span::styled(
        format!("    ╰{}", "─".repeat(width.saturating_sub(6).min(39))),
        border,
    )));
    out
}

/// Run `f` on the cached [`body_rows`] of `answer` (built when the cache
/// is empty or for another width or markdown mode).
fn with_body_rows<R>(
    theme: &Theme,
    answer: &AgentAnswer,
    width: usize,
    render_markdown: bool,
    f: impl FnOnce(&[Line<'static>]) -> R,
) -> R {
    let mut cache = answer.box_cache.borrow_mut();
    let fresh = cache
        .as_ref()
        .is_some_and(|c| c.width == width && c.render_markdown == render_markdown);
    if !fresh {
        *cache = Some(BoxCache {
            width,
            render_markdown,
            rows: body_rows(theme, answer, width, render_markdown),
        });
    }
    f(cache.as_ref().map_or(&[], |c| c.rows.as_slice()))
}

/// The rows of the inline box of `answer` (without the cursor column).
/// `width` is the comment width (the viewport width minus the cursor
/// column); from [`MIN_FITTING_WIDTH`] on, every row is narrower than it.
///
/// The row count does not depend on `now` (it only changes the heading).
pub fn format_answer_box(
    theme: &Theme,
    answer: &AgentAnswer,
    now: DateTime<Local>,
    width: usize,
    render_markdown: bool,
) -> Vec<Line<'static>> {
    let mut out = vec![heading_row(theme, answer, now, width)];
    with_body_rows(theme, answer, width, render_markdown, |rows| {
        out.extend_from_slice(rows)
    });
    out
}

/// Row `row` of [`format_answer_box`], without building the others.
pub fn answer_box_row(
    theme: &Theme,
    answer: &AgentAnswer,
    width: usize,
    render_markdown: bool,
    row: usize,
) -> Option<Line<'static>> {
    match row.checked_sub(1) {
        None => Some(heading_row(theme, answer, Local::now(), width)),
        Some(row) => with_body_rows(theme, answer, width, render_markdown, |rows| {
            rows.get(row).cloned()
        }),
    }
}

/// The answers of one file: per anchor `(line, side)` and the file-only
/// ones, each as `(answer_idx, rows)` in answer order.
#[derive(Debug, Default)]
pub struct FileAnswers {
    lines: HashMap<(u32, LineSide), Vec<(usize, usize)>>,
    file_only: Vec<(usize, usize)>,
}

impl FileAnswers {
    /// The boxes after a rendered row with these numbers: the old-side
    /// answers of `old` and the new-side answers of `new`, in answer order.
    pub fn at(&self, old: Option<u32>, new: Option<u32>) -> Vec<(usize, usize)> {
        let old = old.and_then(|n| self.lines.get(&(n, LineSide::Old)));
        let new = new.and_then(|n| self.lines.get(&(n, LineSide::New)));
        match (old, new) {
            (None, None) => Vec::new(),
            (Some(one), None) | (None, Some(one)) => one.clone(),
            (Some(a), Some(b)) => {
                let mut all: Vec<_> = a.iter().chain(b).copied().collect();
                all.sort_unstable();
                all
            }
        }
    }

    /// The rows of the boxes after a rendered row with these numbers.
    pub fn rows_at(&self, old: Option<u32>, new: Option<u32>) -> usize {
        let old = old.and_then(|n| self.lines.get(&(n, LineSide::Old)));
        let new = new.and_then(|n| self.lines.get(&(n, LineSide::New)));
        old.into_iter()
            .chain(new)
            .flatten()
            .map(|(_, rows)| rows)
            .sum()
    }

    /// The boxes of the answers that have no line (after the file comments).
    pub fn file_only(&self) -> &[(usize, usize)] {
        &self.file_only
    }
}

/// Where the boxes go, per file display path, with their row counts at the
/// current width. Built from `App::agent_answers` by
/// [`App::agent_answer_index`]; cheap (one entry per answer).
#[derive(Debug, Default)]
pub struct AnswerIndex {
    by_file: HashMap<String, FileAnswers>,
}

impl AnswerIndex {
    pub fn file(&self, path: &Path) -> Option<&FileAnswers> {
        if self.by_file.is_empty() {
            return None;
        }
        self.by_file.get(path.to_string_lossy().as_ref())
    }
}

/// Push one annotation per row of each box.
pub fn push_answer_annotations(
    annotations: &mut Vec<AnnotatedLine>,
    file_idx: usize,
    boxes: &[(usize, usize)],
) {
    for &(answer_idx, rows) in boxes {
        for row in 0..rows {
            annotations.push(AnnotatedLine::AgentAnswerLine {
                file_idx,
                answer_idx,
                row,
            });
        }
    }
}

/// Push the rows of each box with the cursor column in front. A box that is
/// not in `visible` gets blank rows (the same count), as the comment boxes.
pub fn append_answer_boxes<'a>(
    app: &App,
    boxes: &[(usize, usize)],
    lines: &mut Vec<Line<'a>>,
    line_idx: &mut usize,
    current_line_idx: usize,
    visible: (usize, usize),
) {
    if boxes.is_empty() {
        return;
    }
    let now = Local::now();
    let width = app.diff_state.viewport_width.saturating_sub(1);
    for &(answer_idx, rows) in boxes {
        let (start, end) = visible;
        let on_screen = *line_idx < end && line_idx.saturating_add(rows) > start;
        let formatted = match app.agent_answers.get(answer_idx) {
            Some(answer) if on_screen => {
                format_answer_box(&app.theme, answer, now, width, app.render_markdown)
            }
            _ => Vec::new(),
        };
        for row in 0..rows {
            let mut line = formatted.get(row).cloned().unwrap_or_default();
            if on_screen {
                line.spans.insert(
                    0,
                    Span::styled(
                        crate::ui::diff_view::cursor_indicator(*line_idx, current_line_idx),
                        styles::current_line_indicator_style(&app.theme),
                    ),
                );
            }
            lines.push(line);
            *line_idx += 1;
        }
    }
}

impl App {
    /// The rows of the inline box of `answer` at the current width.
    pub fn agent_answer_rows(&self, answer: &AgentAnswer) -> usize {
        let width = self.diff_state.viewport_width.saturating_sub(1);
        1 + with_body_rows(&self.theme, answer, width, self.render_markdown, <[_]>::len)
    }

    /// Where the boxes go: the answers whose [`Placement`] is `Inline`.
    /// With `only`, only the answers of that display path are indexed (the
    /// height of one file).
    pub fn agent_answer_index(&self, only: Option<&str>) -> AnswerIndex {
        let mut index = AnswerIndex::default();
        for (idx, answer) in self.agent_answers.iter().enumerate() {
            if answer.placement != Placement::Inline
                || only.is_some_and(|path| path != answer.anchor.path)
            {
                continue;
            }
            let rows = self.agent_answer_rows(answer);
            let file = index.by_file.entry(answer.anchor.path.clone()).or_default();
            match answer.anchor.line {
                Some(line) => file
                    .lines
                    .entry((line, answer.anchor.side))
                    .or_default()
                    .push((idx, rows)),
                None => file.file_only.push((idx, rows)),
            }
        }
        index
    }

    /// The [`Placement`] of `answer` in the current diff.
    fn answer_placement(&self, answer: &AgentAnswer, target: &str) -> Placement {
        if answer.target != target {
            return Placement::Changed;
        }
        let anchor = &answer.anchor;
        let Some(line) = anchor.line else {
            return Placement::Inline;
        };
        match place::line_text(self, &anchor.path, anchor.side, line) {
            None => Placement::NotInDiff,
            Some(text) if anchor.text.as_deref() == Some(text) => Placement::Inline,
            Some(_) => Placement::Changed,
        }
    }

    /// For `rebuild_annotations`: set the [`Placement`] of each answer in
    /// the diff that is being built, record the answer IDs (see
    /// [`App::rebuild_for_answers`]) and return the index.
    pub(crate) fn prepare_answer_index(&mut self) -> AnswerIndex {
        let target = place::target_key(self);
        let placements: Vec<Placement> = self
            .agent_answers
            .iter()
            .map(|answer| self.answer_placement(answer, &target))
            .collect();
        for (answer, placement) in self.agent_answers.iter_mut().zip(placements) {
            answer.placement = placement;
        }
        self.agent.answer_ids = self.agent_answers.iter().map(|a| a.id.clone()).collect();
        self.agent_answer_index(None)
    }

    /// Give the answers of a test the current target and the text of their
    /// anchor lines, as if they were asked now.
    #[cfg(test)]
    pub(crate) fn stamp_agent_answers(&mut self) {
        let target = place::target_key(self);
        let texts: Vec<Option<String>> = self
            .agent_answers
            .iter()
            .map(|a| {
                let line = a.anchor.line?;
                place::line_text(self, &a.anchor.path, a.anchor.side, line).map(str::to_string)
            })
            .collect();
        for (answer, text) in self.agent_answers.iter_mut().zip(texts) {
            answer.target = target.clone();
            answer.anchor.text = text;
        }
    }

    /// `(answer_idx, rows)` of each box in the annotations.
    fn rendered_boxes(&self) -> Vec<(usize, usize)> {
        let mut boxes: Vec<(usize, usize)> = Vec::new();
        for annotation in &self.line_annotations {
            let AnnotatedLine::AgentAnswerLine { answer_idx, .. } = annotation else {
                continue;
            };
            match boxes.last_mut() {
                Some((idx, rows)) if idx == answer_idx => *rows += 1,
                _ => boxes.push((*answer_idx, 1)),
            }
        }
        boxes
    }

    /// Rebuild the annotations after the answers changed, when an answer
    /// was added or removed, or a rendered box changed its height (a box
    /// that is not rendered never rebuilds). The cursor, the top of the
    /// view and a visual selection stay on the same logical rows, so a box
    /// that grows above the cursor does not move it to another line.
    pub(crate) fn rebuild_for_answers(&mut self) {
        let same_answers = self
            .agent_answers
            .iter()
            .map(|a| &a.id)
            .eq(self.agent.answer_ids.iter());
        let same_heights = || {
            self.rendered_boxes().iter().all(|&(idx, rows)| {
                self.agent_answers
                    .get(idx)
                    .is_some_and(|answer| self.agent_answer_rows(answer) == rows)
            })
        };
        if same_answers && same_heights() {
            return;
        }
        let old = std::mem::take(&mut self.line_annotations);
        let old_ids = std::mem::take(&mut self.agent.answer_ids);
        let cursor = self.diff_state.cursor_line;
        let top = self.diff_state.scroll_offset;
        let height = self.diff_state.viewport_height.max(1);
        let cursor_was_visible = cursor >= top && cursor < top + height;
        let visual = self.visual_selection;

        self.rebuild_annotations();

        let new_ids: Vec<&str> = self.agent_answers.iter().map(|a| a.id.as_str()).collect();
        let remap = |idx: usize| remap_row(&old, &old_ids, &self.line_annotations, &new_ids, idx);
        let new_cursor = remap(cursor);
        let new_top = remap(top);
        let new_visual = visual.map(|mut selection| {
            selection.anchor.annotation_idx =
                remap(selection.anchor.annotation_idx).unwrap_or(selection.anchor.annotation_idx);
            selection.head.annotation_idx =
                remap(selection.head.annotation_idx).unwrap_or(selection.head.annotation_idx);
            selection
        });

        let last = self.line_annotations.len().saturating_sub(1);
        if let Some(top) = new_top {
            self.diff_state.scroll_offset = top.min(self.max_scroll_offset());
        }
        let cursor = new_cursor.unwrap_or(cursor).min(last);
        self.diff_state.cursor_line = cursor;
        if cursor_was_visible {
            self.move_cursor_to_annotation(cursor);
        }
        if self.visual_selection.is_some() {
            self.visual_selection = new_visual;
        }
    }

    /// The index into `agent_answers` of the box under the cursor.
    pub fn agent_answer_idx_at_cursor(&self) -> Option<usize> {
        match self.line_annotations.get(self.diff_state.cursor_line)? {
            AnnotatedLine::AgentAnswerLine { answer_idx, .. } => Some(*answer_idx),
            _ => None,
        }
    }

    /// The text that `y` / `Y` copy on a box: the answer so far (or the
    /// reason when it is lost and has no text).
    pub fn agent_answer_copy_text_at_cursor(&self) -> Option<String> {
        let answer = self.agent_answers.get(self.agent_answer_idx_at_cursor()?)?;
        if answer.text.trim().is_empty() {
            return answer.reason.clone().or_else(|| Some(String::new()));
        }
        Some(answer.text.clone())
    }

    /// `y` / `Y` on a box: copy the answer. Returns false when the cursor is
    /// not on a box.
    pub fn copy_agent_answer_at_cursor(&mut self) -> bool {
        let Some(text) = self.agent_answer_copy_text_at_cursor() else {
            return false;
        };
        if text.is_empty() {
            self.set_message("The answer has no text yet");
            return true;
        }
        match self.copy_to_clipboard(&text) {
            Ok(copy) => self.set_copy_status(&copy, copy.message("Answer")),
            Err(e) => self.set_warning(format!("{e}")),
        }
        true
    }

    /// `<leader>i`: copy `Use tuicr <ID>.`, so that the user can tell the
    /// agent which tuicr to use (like `<leader>wi` in nvtour).
    pub fn copy_agent_id(&mut self) {
        let Some(name) = self.agent.name.clone() else {
            self.set_warning("This tuicr has no ID (the agent socket is off)");
            return;
        };
        let text = format!("Use tuicr {name}.");
        match self.copy_to_clipboard(&text) {
            Ok(copy) => self.set_copy_status(&copy, format!("Copied: {text}")),
            Err(e) => self.set_warning(format!("{e}")),
        }
    }

    /// Copy through the configured `clipboard_command` and `clipboard`
    /// method order, like the other copies of the TUI.
    fn copy_to_clipboard(
        &self,
        text: &str,
    ) -> crate::error::Result<crate::output::markdown::ClipboardCopy> {
        crate::output::copy_text_to_clipboard_with(
            text,
            self.clipboard_override.as_deref(),
            self.clipboard_command.as_deref(),
        )
    }

    /// `dd` on a box: remove the answer (an open question's connection is
    /// closed). Returns false when the cursor is not on a box.
    pub fn remove_agent_answer_at_cursor(&mut self) -> bool {
        let Some(answer) = self
            .agent_answer_idx_at_cursor()
            .and_then(|idx| self.agent_answers.get(idx))
        else {
            return false;
        };
        let id = answer.id.clone();
        let label = cut(&answer.question, 40);
        if self.remove_agent_answer(&id) {
            self.set_message(format!("Answer removed: {label}"));
        }
        true
    }

    /// The first annotation row of the box of `agent_answers[idx]`, when it
    /// is rendered.
    pub fn agent_answer_box_row(&self, idx: usize) -> Option<usize> {
        self.line_annotations.iter().position(
            |a| matches!(a, AnnotatedLine::AgentAnswerLine { answer_idx, row: 0, .. } if *answer_idx == idx),
        )
    }

    /// Move the cursor to the box of `agent_answers[idx]`. Returns false when
    /// the box is not rendered.
    pub fn jump_to_agent_answer(&mut self, idx: usize) -> bool {
        let Some(row) = self.agent_answer_box_row(idx) else {
            return false;
        };
        self.move_cursor_to_annotation(row);
        self.center_cursor();
        true
    }

    /// The navigator item of the box of `agent_answers[idx]`.
    pub(crate) fn agent_answer_navigator_item(
        &self,
        answer_idx: usize,
        target_annotation: usize,
    ) -> Option<crate::app::CommentNavigatorItem> {
        let answer = self.agent_answers.get(answer_idx)?;
        Some(crate::app::CommentNavigatorItem {
            key: crate::app::CommentNavigatorKey::Answer { answer_idx },
            kind: crate::app::CommentNavigatorKind::Answer {
                question: cut(&answer.question, 40),
            },
            target_annotation,
            path: Some(answer.anchor.path.clone()),
            line: answer.anchor.line,
            side: Some(answer.anchor.side),
            author: None,
        })
    }
}

/// The row of the new annotations that is the same logical row as
/// `old[idx]`: the same annotation, counted the same number of times from
/// the top. Answer rows match by answer ID (the indices move when an answer
/// is removed). A row that is gone maps to the nearest row above it that is
/// still there.
fn remap_row(
    old: &[AnnotatedLine],
    old_ids: &[String],
    new: &[AnnotatedLine],
    new_ids: &[&str],
    idx: usize,
) -> Option<usize> {
    const MAX_WALK: usize = 2000;
    let mut idx = idx.min(old.len().checked_sub(1)?);
    for _ in 0..MAX_WALK {
        if let Some(found) = find_same(old, old_ids, new, new_ids, idx) {
            return Some(found);
        }
        idx = idx.checked_sub(1)?;
    }
    None
}

fn find_same(
    old: &[AnnotatedLine],
    old_ids: &[String],
    new: &[AnnotatedLine],
    new_ids: &[&str],
    idx: usize,
) -> Option<usize> {
    let key = old.get(idx)?;
    let ordinal = old[..idx].iter().filter(|a| *a == key).count();
    let same = |candidate: &AnnotatedLine| match (key, candidate) {
        (
            AnnotatedLine::AgentAnswerLine {
                answer_idx: a,
                row: r,
                ..
            },
            AnnotatedLine::AgentAnswerLine {
                answer_idx: b,
                row: s,
                ..
            },
        ) => {
            r == s
                && old_ids
                    .get(*a)
                    .is_some_and(|id| new_ids.get(*b) == Some(&id.as_str()))
        }
        (AnnotatedLine::AgentAnswerLine { .. }, _) | (_, AnnotatedLine::AgentAnswerLine { .. }) => {
            false
        }
        _ => key == candidate,
    };
    new.iter()
        .enumerate()
        .filter(|(_, a)| same(a))
        .nth(ordinal)
        .map(|(i, _)| i)
}

#[cfg(all(test, unix))]
mod tests;
