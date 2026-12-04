//! `:answers`: the list of the answers from pi (docs/AGENT_ASK.md section
//! 7), in place of the diff like `:summary` (`InputMode::Answers`). Per
//! answer: the heading, the place, the question and the first lines of the
//! answer. `j`/`k` select, `Enter` jumps to the inline box, `d` removes,
//! `Esc` closes. `:answers clear` removes all.

use chrono::Local;
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};

use super::answer_box::{ANSWER_ICON, heading_text};
use super::answers::{AgentAnswer, Placement};
use crate::app::{App, InputMode};
use crate::input::Action;
use crate::ui::comment_panel::wrap_segments;
use crate::ui::styles;

/// The lines of the answer that the list shows.
const ANSWER_PREVIEW_LINES: usize = 3;

/// The state of the list.
#[derive(Debug, Default, Clone)]
pub struct AnswersViewState {
    pub selected: usize,
    pub scroll_offset: usize,
    pub viewport_height: usize,
    /// `[start, end)` lines of each answer at the last draw.
    pub ranges: Vec<(usize, usize)>,
    pub total_lines: usize,
    /// The selection moved (or the list opened): the next draw scrolls it
    /// into view. A scroll by the wheel or a page key leaves it unset, so
    /// the draw does not scroll back.
    pub follow_selection: bool,
}

/// A list line and the answer it belongs to.
pub type ListLine = (Line<'static>, Option<usize>);

/// The list lines, each with the answer it belongs to, and the line range
/// of each answer.
pub fn list_lines(app: &App, width: usize) -> (Vec<ListLine>, Vec<(usize, usize)>) {
    let theme = &app.theme;
    if app.agent_answers.is_empty() {
        return (
            vec![(
                Line::from(Span::styled(
                    "No answers. Ask pi with <leader>a or :ask.",
                    styles::dim_style(theme),
                )),
                None,
            )],
            Vec::new(),
        );
    }
    let now = Local::now();
    let body_width = width.saturating_sub(3).max(1);
    let mut lines = Vec::new();
    let mut ranges = Vec::new();
    for (idx, answer) in app.agent_answers.iter().enumerate() {
        let start = lines.len();
        let shown = app.agent_answer_box_row(idx).is_some();
        let heading = Line::from(vec![
            Span::styled(
                format!("{}. ", idx + 1),
                Style::default()
                    .fg(theme.fg_secondary)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{ANSWER_ICON} {}", heading_text(answer, now)),
                Style::default()
                    .fg(theme.branch_name)
                    .add_modifier(Modifier::BOLD),
            ),
        ]);
        lines.push((heading, Some(idx)));
        let mut place = vec![Span::raw("   "), Span::raw(answer.place_label.clone())];
        if !shown {
            place.push(Span::styled(
                format!(" ({})", not_shown_reason(answer)),
                styles::dim_style(theme),
            ));
        }
        lines.push((Line::from(place), Some(idx)));
        for row in wrap_segments(answer.question.trim(), body_width.saturating_sub(2)) {
            lines.push((
                Line::from(Span::styled(
                    format!("   > {row}"),
                    Style::default()
                        .fg(theme.fg_secondary)
                        .add_modifier(Modifier::ITALIC),
                )),
                Some(idx),
            ));
        }
        let text: Vec<&str> = answer
            .text
            .trim()
            .split('\n')
            .filter(|line| !line.trim().is_empty())
            .flat_map(|line| wrap_segments(line, body_width))
            .collect();
        for row in text.iter().take(ANSWER_PREVIEW_LINES) {
            lines.push((Line::from(format!("   {row}")), Some(idx)));
        }
        if text.len() > ANSWER_PREVIEW_LINES {
            lines.push((
                Line::from(Span::styled(
                    format!("   … {} more lines", text.len() - ANSWER_PREVIEW_LINES),
                    styles::dim_style(theme),
                )),
                Some(idx),
            ));
        }
        ranges.push((start, lines.len()));
        lines.push((Line::default(), None));
    }
    (lines, ranges)
}

/// Why the box of an answer is not in the diff.
fn not_shown_reason(answer: &AgentAnswer) -> &'static str {
    match answer.placement {
        Placement::Changed => "not shown, the diff changed",
        Placement::Inline | Placement::NotInDiff => "not shown in the diff",
    }
}

/// Draw the list in `area` (the place of the diff).
pub fn render_answers(frame: &mut Frame, app: &mut App, area: Rect) {
    let title = format!(
        " Answers from pi ({}) — j/k select, Enter jump, d remove, Esc return ",
        app.agent_answers.len()
    );
    let block = Block::default()
        .title(title)
        .title_alignment(Alignment::Center)
        .borders(Borders::ALL)
        .style(styles::panel_style(&app.theme))
        .border_style(styles::border_style(&app.theme, true));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    // Keep the diff geometry current (as `:summary`), so a jump lands right.
    app.diff_state.viewport_height = inner.height as usize;
    app.diff_inner_area = Some(inner);
    app.sync_viewport_width(inner.width as usize);

    let (lines, ranges) = list_lines(app, inner.width as usize);
    let view = &mut app.agent.answers_view;
    view.viewport_height = inner.height as usize;
    view.total_lines = lines.len();
    view.ranges = ranges;
    view.selected = view.selected.min(view.ranges.len().saturating_sub(1));
    view.scroll_offset = view
        .scroll_offset
        .min(view.total_lines.saturating_sub(view.viewport_height));
    if std::mem::take(&mut view.follow_selection) {
        app.ensure_answer_selection_visible();
    }

    let view = &app.agent.answers_view;
    let selected = view.selected;
    let selected_style = styles::selected_style(&app.theme);
    let visible: Vec<Line> = lines
        .into_iter()
        .skip(view.scroll_offset)
        .take(view.viewport_height)
        .map(|(line, owner)| {
            if owner == Some(selected) {
                line.style(selected_style)
            } else {
                line
            }
        })
        .collect();
    frame.render_widget(
        Paragraph::new(visible).style(styles::panel_style(&app.theme)),
        inner,
    );
}

impl App {
    /// `:answers`: open the list.
    pub fn enter_answers_mode(&mut self) {
        self.input_mode = InputMode::Answers;
        let view = &mut self.agent.answers_view;
        view.selected = 0;
        view.scroll_offset = 0;
        view.ranges.clear();
        view.follow_selection = true;
    }

    pub fn exit_answers_mode(&mut self) {
        self.input_mode = InputMode::Normal;
        self.agent.answers_view.ranges.clear();
    }

    /// `j`/`k`: select the next or the previous answer.
    pub fn answers_select(&mut self, delta: isize) {
        let count = self.agent_answers.len();
        let view = &mut self.agent.answers_view;
        view.selected = view
            .selected
            .saturating_add_signed(delta)
            .min(count.saturating_sub(1));
        view.follow_selection = true;
        self.ensure_answer_selection_visible();
    }

    /// The wheel and the page keys: scroll the list by `delta` lines. When
    /// the selected answer leaves the view, the first answer in the view is
    /// selected (the last one when scrolling up).
    pub fn answers_scroll(&mut self, delta: isize) {
        let view = &mut self.agent.answers_view;
        let max = view.total_lines.saturating_sub(view.viewport_height);
        view.scroll_offset = view.scroll_offset.saturating_add_signed(delta).min(max);
        let (top, bottom) = (
            view.scroll_offset,
            view.scroll_offset + view.viewport_height,
        );
        let in_view = |&(start, end): &(usize, usize)| end > top && start < bottom;
        if view.ranges.get(view.selected).is_some_and(in_view) {
            return;
        }
        let mut visible = view.ranges.iter().enumerate().filter(|(_, r)| in_view(r));
        let pick = if delta >= 0 {
            visible.next()
        } else {
            visible.next_back()
        };
        if let Some((idx, _)) = pick {
            view.selected = idx;
        }
    }

    fn ensure_answer_selection_visible(&mut self) {
        let view = &mut self.agent.answers_view;
        let Some(&(start, end)) = view.ranges.get(view.selected) else {
            return;
        };
        let height = view.viewport_height;
        if height == 0 {
            return;
        }
        if start < view.scroll_offset || end - start >= height {
            view.scroll_offset = start;
        } else if end > view.scroll_offset + height {
            view.scroll_offset = end - height;
        }
        view.scroll_offset = view
            .scroll_offset
            .min(view.total_lines.saturating_sub(height));
    }

    /// `Enter`: close the list and jump to the box of the selected answer.
    /// When the box is not rendered, the list stays with a message.
    pub fn answers_jump_selected(&mut self) {
        let idx = self.agent.answers_view.selected;
        let Some(answer) = self.agent_answers.get(idx) else {
            return;
        };
        let warning = format!(
            "answer {}: {}",
            not_shown_reason(answer),
            answer.place_label
        );
        let path = answer.anchor.path.clone();
        if self.agent_answer_box_row(idx).is_none() && self.is_single_file_view {
            // Single-file view shows one file: go to the answer's file.
            if let Some(file_idx) = self
                .diff_files
                .iter()
                .position(|f| f.display_path().to_string_lossy() == path)
            {
                self.jump_to_file(file_idx);
            }
        }
        if self.agent_answer_box_row(idx).is_none() {
            self.set_warning(warning);
            return;
        }
        self.exit_answers_mode();
        self.focused_panel = crate::app::FocusedPanel::Diff;
        self.jump_to_agent_answer(idx);
    }

    /// `d`: remove the selected answer.
    pub fn answers_remove_selected(&mut self) {
        let idx = self.agent.answers_view.selected;
        let Some(id) = self.agent_answers.get(idx).map(|a| a.id.clone()) else {
            return;
        };
        if self.remove_agent_answer(&id) {
            self.set_message("Answer removed");
        }
        let count = self.agent_answers.len();
        let view = &mut self.agent.answers_view;
        view.selected = view.selected.min(count.saturating_sub(1));
    }

    /// `:answers clear`: remove all answers.
    pub fn clear_answers_command(&mut self) {
        let count = self.clear_agent_answers();
        let word = if count == 1 { "answer" } else { "answers" };
        self.set_message(format!("Removed {count} {word}"));
    }
}

/// The keys of the list (`InputMode::Answers`).
pub fn handle_answers_action(app: &mut App, action: Action) {
    match action {
        Action::CursorDown(n) => app.answers_select(n as isize),
        Action::CursorUp(n) => app.answers_select(-(n as isize)),
        Action::HalfPageDown => app.answers_scroll(half_page(app)),
        Action::HalfPageUp => app.answers_scroll(-half_page(app)),
        Action::PageDown => app.answers_scroll(page(app)),
        Action::PageUp => app.answers_scroll(-page(app)),
        Action::MouseScrollDown(n) => app.answers_scroll(n as isize),
        Action::MouseScrollUp(n) => app.answers_scroll(-(n as isize)),
        Action::GoToTop => app.answers_select(isize::MIN),
        Action::GoToBottom => app.answers_select(isize::MAX),
        Action::SubmitInput => app.answers_jump_selected(),
        Action::AnswersRemove => app.answers_remove_selected(),
        Action::ExitMode => app.exit_answers_mode(),
        Action::Quit => app.should_quit = true,
        _ => {}
    }
}

fn page(app: &App) -> isize {
    app.agent.answers_view.viewport_height.max(1) as isize
}

fn half_page(app: &App) -> isize {
    (page(app) / 2).max(1)
}
