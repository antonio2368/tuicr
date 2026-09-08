//! Compact Markdown rendering for comment bodies and pull-request descriptions.
//!
//! Editing continues to show the Markdown source. This module is only used by
//! read-only presentation surfaces when `App::render_markdown` is enabled.

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::path::Path;

use crate::theme::Theme;
use crate::ui::text_utils::wrap_spans;

#[derive(Clone, Copy)]
struct ListState {
    next: Option<u64>,
}

struct Renderer<'a> {
    theme: &'a Theme,
    source_path: Option<&'a Path>,
    base: Style,
    styles: Vec<Style>,
    lines: Vec<Line<'static>>,
    current: Vec<Span<'static>>,
    lists: Vec<ListState>,
    pending_prefix: Option<String>,
    quote_depth: usize,
    table_cell: usize,
    in_table: bool,
    code_language: Option<String>,
    code_buffer: String,
}

impl<'a> Renderer<'a> {
    fn new(theme: &'a Theme, base: Style, source_path: Option<&'a Path>) -> Self {
        Self {
            theme,
            source_path,
            base,
            styles: vec![base],
            lines: Vec::new(),
            current: Vec::new(),
            lists: Vec::new(),
            pending_prefix: None,
            quote_depth: 0,
            table_cell: 0,
            in_table: false,
            code_language: None,
            code_buffer: String::new(),
        }
    }

    fn style(&self) -> Style {
        *self.styles.last().unwrap_or(&self.base)
    }

    fn push_style(&mut self, style: Style) {
        self.styles.push(self.style().patch(style));
    }

    fn pop_style(&mut self) {
        if self.styles.len() > 1 {
            self.styles.pop();
        }
    }

    fn ensure_prefix(&mut self) {
        if !self.current.is_empty() {
            return;
        }
        if self.quote_depth > 0 {
            self.current.push(Span::styled(
                "│ ".repeat(self.quote_depth),
                Style::default().fg(self.theme.fg_dim),
            ));
        }
        if let Some(prefix) = self.pending_prefix.take() {
            self.current.push(Span::styled(
                prefix,
                Style::default()
                    .fg(self.theme.comment_note)
                    .add_modifier(Modifier::BOLD),
            ));
        }
    }

    fn text(&mut self, text: &str) {
        let mut parts = text.split('\n').peekable();
        while let Some(part) = parts.next() {
            if !part.is_empty() {
                self.ensure_prefix();
                self.current
                    .push(Span::styled(part.to_string(), self.style()));
            }
            if parts.peek().is_some() {
                self.flush(true);
            }
        }
    }

    fn flush(&mut self, force: bool) {
        if !self.current.is_empty() || force {
            self.lines
                .push(Line::from(std::mem::take(&mut self.current)));
        }
    }

    fn blank(&mut self) {
        self.flush(false);
        if self
            .lines
            .last()
            .is_some_and(|line| line.spans.iter().any(|span| !span.content.is_empty()))
        {
            self.lines.push(Line::default());
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {}
            Tag::Heading { .. } => self.push_style(
                Style::default()
                    .fg(self.theme.diff_hunk_header)
                    .add_modifier(Modifier::BOLD),
            ),
            Tag::BlockQuote(_) => self.quote_depth += 1,
            Tag::CodeBlock(kind) => {
                self.blank();
                let language = match kind {
                    CodeBlockKind::Fenced(language) => {
                        language.split_whitespace().next().unwrap_or("").to_string()
                    }
                    CodeBlockKind::Indented => String::new(),
                };
                self.code_language = Some(language);
                self.code_buffer.clear();
            }
            Tag::List(start) => {
                if self.lists.is_empty() {
                    self.blank();
                } else {
                    self.flush(false);
                }
                self.lists.push(ListState { next: start });
            }
            Tag::Item => {
                self.flush(false);
                let indent = "  ".repeat(self.lists.len().saturating_sub(1));
                let marker = match self.lists.last_mut() {
                    Some(ListState { next: Some(number) }) => {
                        let marker = format!("{number}. ");
                        *number += 1;
                        marker
                    }
                    _ => "• ".to_string(),
                };
                self.pending_prefix = Some(format!("{indent}{marker}"));
            }
            Tag::Emphasis => self.push_style(Style::default().add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.push_style(Style::default().add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => {
                self.push_style(Style::default().add_modifier(Modifier::CROSSED_OUT))
            }
            Tag::Link { .. } => self.push_style(
                Style::default()
                    .fg(self.theme.comment_note)
                    .add_modifier(Modifier::UNDERLINED),
            ),
            Tag::Image { .. } => {
                self.ensure_prefix();
                self.current.push(Span::styled(
                    "image: ",
                    Style::default().fg(self.theme.fg_dim),
                ));
                self.push_style(
                    Style::default()
                        .fg(self.theme.comment_note)
                        .add_modifier(Modifier::UNDERLINED),
                );
            }
            Tag::Table(_) => {
                self.blank();
                self.in_table = true;
                self.table_cell = 0;
            }
            Tag::TableHead | Tag::TableRow => {
                self.flush(false);
                self.table_cell = 0;
            }
            Tag::TableCell => {
                self.ensure_prefix();
                if self.table_cell == 0 {
                    self.current
                        .push(Span::styled("│ ", Style::default().fg(self.theme.fg_dim)));
                } else {
                    self.current
                        .push(Span::styled(" │ ", Style::default().fg(self.theme.fg_dim)));
                }
                self.table_cell += 1;
            }
            Tag::FootnoteDefinition(label) => {
                self.text(&format!("[{label}] "));
            }
            Tag::DefinitionListTitle => self.push_style(
                Style::default()
                    .fg(self.theme.diff_hunk_header)
                    .add_modifier(Modifier::BOLD),
            ),
            Tag::DefinitionListDefinition => self.pending_prefix = Some("  ".to_string()),
            Tag::Superscript
            | Tag::Subscript
            | Tag::HtmlBlock
            | Tag::MetadataBlock(_)
            | Tag::DefinitionList => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.flush(false);
                if self.lists.is_empty() && self.quote_depth == 0 && !self.in_table {
                    self.blank();
                }
            }
            TagEnd::Item => self.flush(false),
            TagEnd::Heading(_) => {
                self.pop_style();
                self.flush(false);
                self.blank();
            }
            TagEnd::BlockQuote(_) => {
                self.flush(false);
                self.quote_depth = self.quote_depth.saturating_sub(1);
                if self.quote_depth == 0 {
                    self.blank();
                }
            }
            TagEnd::CodeBlock => {
                self.flush_code_block();
                self.blank();
            }
            TagEnd::List(_) => {
                self.flush(false);
                self.lists.pop();
                if self.lists.is_empty() {
                    self.blank();
                }
            }
            TagEnd::Emphasis
            | TagEnd::Strong
            | TagEnd::Strikethrough
            | TagEnd::Link
            | TagEnd::Image => self.pop_style(),
            TagEnd::TableHead | TagEnd::TableRow => {
                self.current
                    .push(Span::styled(" │", Style::default().fg(self.theme.fg_dim)));
                self.flush(false);
            }
            TagEnd::DefinitionListTitle => {
                self.pop_style();
                self.flush(false);
            }
            TagEnd::Table => {
                self.in_table = false;
                self.blank();
            }
            TagEnd::TableCell
            | TagEnd::FootnoteDefinition
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListDefinition
            | TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::HtmlBlock
            | TagEnd::MetadataBlock(_) => {}
        }
    }

    fn flush_code_block(&mut self) {
        let Some(language) = self.code_language.take() else {
            return;
        };
        let mut code_lines: Vec<String> = self
            .code_buffer
            .split('\n')
            .map(ToString::to_string)
            .collect();
        if self.code_buffer.ends_with('\n') && code_lines.last().is_some_and(String::is_empty) {
            code_lines.pop();
        }
        if code_lines.is_empty() {
            code_lines.push(String::new());
        }

        let highlighted = self
            .theme
            .syntax_highlighter()
            .highlight_markdown_code_block(&language, &code_lines, self.source_path);
        for (idx, line) in code_lines.into_iter().enumerate() {
            let spans = highlighted
                .get(idx)
                .and_then(|line| line.as_ref())
                .map(|runs| {
                    runs.iter()
                        .map(|(style, text)| {
                            Span::styled(
                                text.clone(),
                                style.patch(Style::default().bg(self.theme.status_bar_bg)),
                            )
                        })
                        .collect()
                })
                .unwrap_or_else(|| {
                    vec![Span::styled(
                        line,
                        self.base.patch(
                            Style::default()
                                .fg(self.theme.fg_secondary)
                                .bg(self.theme.status_bar_bg),
                        ),
                    )]
                });
            self.lines.push(Line::from(spans));
        }
        self.code_buffer.clear();
    }

    fn html(&mut self, html: &str) {
        if html.contains("<!--") {
            return;
        }

        let mut rest = html;
        while let Some(start) = rest.find("<summary>") {
            let after = &rest[start + "<summary>".len()..];
            let Some(end) = after.find("</summary>") else {
                break;
            };
            let label = &after[..end];
            self.blank();
            self.current.push(Span::styled(
                format!("▾ {label}"),
                Style::default()
                    .fg(self.theme.diff_hunk_header)
                    .add_modifier(Modifier::BOLD),
            ));
            self.flush(false);
            self.blank();
            rest = &after[end + "</summary>".len()..];
        }

        if html.contains("<br") {
            self.flush(true);
        }
    }
}

/// Parse Markdown into styled terminal lines and wrap every logical line to
/// `width`. Source delimiters are omitted; editing surfaces still show them.
pub(crate) fn render(
    content: &str,
    width: usize,
    theme: &Theme,
    base_style: Style,
) -> Vec<Line<'static>> {
    render_with_path(content, width, theme, base_style, None)
}

/// Render Markdown with optional reviewed-file syntax for suggestion fences.
/// The path affects presentation only; `content` and its fence tokens stay
/// source-exact.
pub(crate) fn render_with_path(
    content: &str,
    width: usize,
    theme: &Theme,
    base_style: Style,
    source_path: Option<&Path>,
) -> Vec<Line<'static>> {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_GFM);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_TASKLISTS);

    let mut renderer = Renderer::new(theme, base_style, source_path);
    for event in Parser::new_ext(content, options) {
        match event {
            Event::Start(tag) => renderer.start(tag),
            Event::End(tag) => renderer.end(tag),
            Event::Text(text) if renderer.code_language.is_some() => {
                renderer.code_buffer.push_str(&text);
            }
            Event::Text(text) => renderer.text(&text),
            // GitHub hides HTML tags and comment blocks in the rendered
            // description. `<details>` is expanded in the terminal and its
            // `<summary>` becomes a visible section label.
            Event::Html(html) | Event::InlineHtml(html) => renderer.html(&html),
            Event::Code(code) => {
                renderer.push_style(
                    Style::default()
                        .fg(theme.comment_suggestion)
                        .bg(theme.status_bar_bg),
                );
                renderer.text(&code);
                renderer.pop_style();
            }
            Event::InlineMath(math) => renderer.text(&math),
            Event::DisplayMath(math) => {
                renderer.flush(false);
                renderer.text(&math);
                renderer.flush(false);
            }
            Event::FootnoteReference(label) => renderer.text(&format!("[{label}]")),
            // Reflow source-wrapped prose to the terminal width. Blank lines
            // between block elements are preserved separately by `blank()`.
            Event::SoftBreak => renderer.text(" "),
            Event::HardBreak => renderer.flush(true),
            Event::Rule => {
                renderer.blank();
                renderer.current.push(Span::styled(
                    "─".repeat(width.clamp(1, 40)),
                    Style::default().fg(theme.fg_dim),
                ));
                renderer.flush(false);
                renderer.blank();
            }
            Event::TaskListMarker(checked) => renderer.text(if checked { "☑ " } else { "☐ " }),
        }
    }
    renderer.flush(false);

    while renderer
        .lines
        .last()
        .is_some_and(|line| line.spans.is_empty())
    {
        renderer.lines.pop();
    }

    if renderer.lines.is_empty() {
        renderer.lines.push(Line::default());
    }

    renderer
        .lines
        .into_iter()
        .flat_map(|line| {
            wrap_spans(&line.spans, width.max(1))
                .into_iter()
                .map(Line::from)
                .collect::<Vec<_>>()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line<'_>]) -> Vec<String> {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn renders_common_markdown_without_source_delimiters() {
        let lines = render(
            "# Title\n\n**bold** and `code`\n\n- one\n- two",
            80,
            &Theme::dark(),
            Style::default(),
        );
        assert_eq!(
            text(&lines),
            ["Title", "", "bold and code", "", "• one", "• two"]
        );
    }

    #[test]
    fn wraps_rendered_content_to_the_requested_width() {
        let lines = render(
            "A paragraph with several words",
            12,
            &Theme::dark(),
            Style::default(),
        );
        assert!(lines.len() > 1);
        assert!(text(&lines).iter().all(|line| line.chars().count() <= 12));
    }

    #[test]
    fn reflows_soft_wrapped_source_within_one_paragraph() {
        let lines = render(
            "first line\nsecond line\nthird line",
            80,
            &Theme::dark(),
            Style::default(),
        );
        assert_eq!(text(&lines), ["first line second line third line"]);
    }

    #[test]
    fn leaves_space_between_top_level_blocks() {
        let lines = render(
            "## Problem\n\nFirst paragraph.\n\nSecond paragraph.\n\n## Solution\n\n- one\n- two",
            80,
            &Theme::dark(),
            Style::default(),
        );
        assert_eq!(
            text(&lines),
            [
                "Problem",
                "",
                "First paragraph.",
                "",
                "Second paragraph.",
                "",
                "Solution",
                "",
                "• one",
                "• two",
            ]
        );
    }

    #[test]
    fn hides_html_comment_blocks() {
        let lines = render(
            "<!-- hidden metadata -->\n\n## Visible",
            80,
            &Theme::dark(),
            Style::default(),
        );
        assert_eq!(text(&lines), ["Visible"]);
    }

    #[test]
    fn expands_details_with_a_visible_summary_and_spaced_body() {
        let lines = render(
            "<details>\n<summary>Validation</summary>\n\nFirst paragraph.\n\nSecond paragraph.\n\n</details>",
            80,
            &Theme::dark(),
            Style::default(),
        );
        assert_eq!(
            text(&lines),
            [
                "▾ Validation",
                "",
                "First paragraph.",
                "",
                "Second paragraph.",
            ]
        );
    }

    #[test]
    fn renders_gfm_tasks_and_tables() {
        let lines = render(
            "- [x] done\n\n| a | b |\n|---|---|\n| 1 | 2 |",
            80,
            &Theme::dark(),
            Style::default(),
        );
        let text = text(&lines).join("\n");
        assert!(text.contains("• ☑ done"));
        assert!(text.contains("│ a │ b │"));
        assert!(text.contains("│ 1 │ 2 │"));
    }

    #[test]
    fn renders_fenced_sql_without_showing_the_fences() {
        let lines = render(
            "```sql\nSELECT * FROM file('victim.csv', 'CSV', 'x UInt8')\nSETTINGS rename_files_after_processing = 'processed_%a';\n```",
            100,
            &Theme::dark(),
            Style::default(),
        );
        let text = text(&lines).join("\n");
        assert!(!text.contains("```"));
        assert!(!text.lines().any(|line| line.trim() == "sql"));
        assert!(text.contains("SELECT * FROM file('victim.csv', 'CSV', 'x UInt8')"));
        assert!(text.contains("SETTINGS rename_files_after_processing = 'processed_%a';"));
        assert!(lines.iter().any(|line| line.spans.len() > 1));
    }

    #[test]
    fn renders_suggestion_contents_with_the_reviewed_file_syntax() {
        let theme = Theme::dark();
        let suggestion = "```suggestion\nfn main() { println!(\"ok\"); }\n```";
        let declared = "```rust\nfn main() { println!(\"ok\"); }\n```";

        let inferred = render_with_path(
            suggestion,
            100,
            &theme,
            Style::default(),
            Some(Path::new("src/main.rs")),
        );
        let explicit = render(declared, 100, &theme, Style::default());

        assert_eq!(text(&inferred), text(&explicit));
        assert_eq!(inferred[0].spans, explicit[0].spans);
    }

    #[test]
    fn preserves_long_suggestion_fence_source_while_rendering() {
        let source = "````suggestion:-1+2\nfn main() {}\n````";
        let lines = render_with_path(
            source,
            100,
            &Theme::dark(),
            Style::default(),
            Some(Path::new("main.rs")),
        );

        assert_eq!(text(&lines), ["fn main() {}"]);
        assert!(source.starts_with("````suggestion:-1+2"));
        assert!(source.ends_with("````"));
    }
}
