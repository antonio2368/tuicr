//! The bridge picker of the ask (`InputMode::AskBridgePicker`): a small
//! modal with one line per live pi session, `vega  ~/projects/x`.

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Flex, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph},
};

use super::bridges::{self, Bridge};
use crate::app::App;
use crate::ui::styles;

/// The line of one bridge in the picker: the name, two spaces, the cwd.
pub fn picker_line(bridge: &Bridge, name_width: usize) -> String {
    format!(
        "{:<name_width$}  {}",
        bridge.display_name(),
        bridges::tilde(&bridge.cwd)
    )
}

pub fn render_bridge_picker(frame: &mut Frame, app: &App) {
    let Some(pending) = app.agent.pending_ask.as_ref() else {
        return;
    };
    let theme = &app.theme;
    let outer = app.diff_area.unwrap_or(frame.area());
    let name_width = pending
        .choices
        .iter()
        .map(|b| b.display_name().chars().count())
        .max()
        .unwrap_or(0);
    let lines: Vec<String> = pending
        .choices
        .iter()
        .map(|b| picker_line(b, name_width))
        .collect();
    let footer = "j/k move \u{00b7} \u{21b5} ask and pin \u{00b7} esc cancel";
    let content_width = lines
        .iter()
        .map(|l| l.chars().count())
        .chain([footer.chars().count(), 24])
        .max()
        .unwrap_or(24) as u16;
    let width = (content_width + 4).min(outer.width);
    let height = (lines.len() as u16 + 3).min(outer.height);
    let area = centered(width, height, outer);
    frame.render_widget(Clear, area);

    let block = Block::default()
        .title(" Ask which pi session? ")
        .title_alignment(Alignment::Center)
        .borders(Borders::ALL)
        .style(styles::popup_style(theme))
        .border_style(styles::border_style(theme, true));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [list_area, footer_area] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);

    let items: Vec<ListItem> = lines.into_iter().map(ListItem::new).collect();
    let list = List::new(items)
        .style(styles::panel_style(theme))
        .highlight_style(styles::selected_style(theme));
    let mut state = ListState::default().with_selected(Some(pending.selected));
    frame.render_stateful_widget(list, list_area, &mut state);

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            footer,
            Style::default()
                .fg(theme.fg_secondary)
                .add_modifier(Modifier::DIM),
        ))),
        footer_area,
    );
}

fn centered(width: u16, height: u16, area: Rect) -> Rect {
    let [area] = Layout::vertical([Constraint::Length(height)])
        .flex(Flex::Center)
        .areas(area);
    let [area] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(area);
    area
}
