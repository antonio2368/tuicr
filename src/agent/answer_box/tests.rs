use std::path::{Path, PathBuf};

use chrono::Duration as ChronoDuration;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;

use super::*;
use crate::agent::answers::AnswerAnchor;
use crate::app::{DiffSource, DiffViewMode, ExpandDirection, FocusedPanel, GapId, InputMode};
use crate::error::{Result, TuicrError};
use crate::forge::remote_comments::{RemoteCommentSide, RemoteReviewComment, RemoteReviewThread};
use crate::handler::handle_command_action;
use crate::input::Action;
use crate::model::{
    Comment, CommentType, DiffFile, DiffHunk, DiffLine, FileStatus, LineOrigin, ReviewSession,
    SessionDiffSource,
};
use crate::syntax::SyntaxHighlighter;
use crate::vcs::traits::VcsType;
use crate::vcs::{VcsBackend, VcsInfo};

/// A file of 40 lines: `line N` everywhere, so gaps can be expanded.
struct ContextVcs {
    info: VcsInfo,
}

impl VcsBackend for ContextVcs {
    fn info(&self) -> &VcsInfo {
        &self.info
    }
    fn get_working_tree_diff(&self, _highlighter: &SyntaxHighlighter) -> Result<Vec<DiffFile>> {
        Err(TuicrError::NoChanges)
    }
    fn fetch_context_lines(
        &self,
        _file_path: &Path,
        _file_status: FileStatus,
        _ref_commit: Option<&str>,
        start_line: u32,
        end_line: u32,
    ) -> Result<Vec<DiffLine>> {
        Ok((start_line..=end_line.min(40))
            .map(|n| line(LineOrigin::Context, &format!("line {n}"), Some(n), Some(n)))
            .collect())
    }
    fn file_line_count(
        &self,
        _file_path: &Path,
        _file_status: FileStatus,
        _ref_commit: Option<&str>,
    ) -> Result<u32> {
        Ok(40)
    }
}

fn line(origin: LineOrigin, text: &str, old: Option<u32>, new: Option<u32>) -> DiffLine {
    DiffLine {
        origin,
        content: text.to_string(),
        raw_content: None,
        old_lineno: old,
        new_lineno: new,
        highlighted_spans: None,
        stage: None,
    }
}

/// `path`: one hunk at 10-12 with a context line, a deletion and an
/// addition of line 11, and a context line.
fn file(path: &str) -> DiffFile {
    DiffFile {
        old_path: Some(PathBuf::from(path)),
        new_path: Some(PathBuf::from(path)),
        status: FileStatus::Modified,
        hunks: vec![DiffHunk {
            header: "@@ -10,3 +10,3 @@ fn x".to_string(),
            lines: vec![
                line(LineOrigin::Context, "fn x() {", Some(10), Some(10)),
                line(LineOrigin::Deletion, "    let a = 1;", Some(11), None),
                line(LineOrigin::Addition, "    let a = 2;", None, Some(11)),
                line(LineOrigin::Context, "}", Some(12), Some(12)),
            ],
            old_start: 10,
            old_count: 3,
            new_start: 10,
            new_count: 3,
        }],
        is_binary: false,
        is_too_large: false,
        is_commit_message: false,
        content_hash: 0,
    }
}

fn anchor(path: &str, line: Option<u32>, side: LineSide) -> AnswerAnchor {
    AnswerAnchor {
        path: path.to_string(),
        line,
        side,
        text: None,
    }
}

const DONE_TEXT: &str = "**Because** it is cheaper.\n\n- one\n- two\n\n```rust\nlet a = 2;\n```";

/// Two files, a remote thread and a local comment on line 11 of
/// `src/lib.rs`, 3 lines of the top gap expanded (7-9), and these answers:
///
/// 0. new 11, done (markdown)
/// 1. new 11, answering (partial)
/// 2. old 11 (the deleted line), sending
/// 3. new 8 (an expanded context line), done
/// 4. the file only, lost
/// 5. `gone.rs:3` (no such file): not rendered
/// 6. new 30 (in no hunk): not rendered
fn app_with_answers() -> App {
    let vcs_info = VcsInfo {
        root_path: PathBuf::from("/repo"),
        head_commit: "head".to_string(),
        branch_name: Some("main".to_string()),
        vcs_type: VcsType::Git,
    };
    let session = ReviewSession::new(
        vcs_info.root_path.clone(),
        vcs_info.head_commit.clone(),
        vcs_info.branch_name.clone(),
        SessionDiffSource::WorkingTree,
    );
    let mut app = App::build(
        Box::new(ContextVcs {
            info: vcs_info.clone(),
        }),
        vcs_info,
        crate::theme::Theme::dark(),
        None,
        false,
        vec![file("src/lib.rs"), file("src/other.rs")],
        session,
        DiffSource::WorkingTree,
        InputMode::Normal,
        Vec::new(),
        None,
        None,
    )
    .expect("failed to build test app");
    app.focused_panel = FocusedPanel::Diff;
    app.set_diff_wrap(false);
    let lib = PathBuf::from("src/lib.rs");
    let file_idx = app
        .diff_files
        .iter()
        .position(|f| f.display_path() == &lib)
        .unwrap();
    app.session.get_file_mut(&lib).unwrap().add_line_comment(
        11,
        Comment::new(
            "a local note".to_string(),
            CommentType::from_id("note"),
            Some(LineSide::New),
        ),
    );
    app.forge_review_threads = vec![RemoteReviewThread {
        id: "T1".into(),
        path: "src/lib.rs".into(),
        line: Some(11),
        side: RemoteCommentSide::Right,
        is_resolved: false,
        is_outdated: false,
        comments: vec![RemoteReviewComment {
            id: "C1".into(),
            author: Some("alice".into()),
            body: "remote thread body".into(),
            created_at: None,
            in_reply_to: None,
            url: "https://example.com/c1".into(),
            is_draft: false,
        }],
    }];
    app.expand_gap(
        GapId {
            file_idx,
            hunk_idx: 0,
        },
        ExpandDirection::Up,
        Some(3),
    )
    .unwrap();

    let mut answers = vec![
        AgentAnswer::for_test(
            "a000000",
            "why is a 2 now?",
            anchor("src/lib.rs", Some(11), LineSide::New),
            AnswerState::Done,
            DONE_TEXT,
        ),
        AgentAnswer::for_test(
            "a000001",
            "and the other one?",
            anchor("src/lib.rs", Some(11), LineSide::New),
            AnswerState::Answering,
            "It is",
        ),
        AgentAnswer::for_test(
            "a000002",
            "why was it 1?",
            anchor("src/lib.rs", Some(11), LineSide::Old),
            AnswerState::Sending,
            "",
        ),
        AgentAnswer::for_test(
            "a000003",
            "what is line 8?",
            anchor("src/lib.rs", Some(8), LineSide::New),
            AnswerState::Done,
            "Context.",
        ),
        AgentAnswer::for_test(
            "a000004",
            "what does the file do?",
            anchor("src/lib.rs", None, LineSide::New),
            AnswerState::Lost,
            "",
        ),
        AgentAnswer::for_test(
            "a000005",
            "gone?",
            anchor("gone.rs", Some(3), LineSide::New),
            AnswerState::Done,
            "Gone.",
        ),
        AgentAnswer::for_test(
            "a000006",
            "far away?",
            anchor("src/lib.rs", Some(30), LineSide::New),
            AnswerState::Done,
            "Far.",
        ),
    ];
    answers[4].reason = Some("pi quit".to_string());
    let asked = answers[0].asked_at;
    for answer in &mut answers {
        answer.asked_at = asked;
    }
    app.agent_answers = answers;
    app.stamp_agent_answers();
    app.agent_answers_changed();
    app
}

/// Draw the diff in `mode` on a `w`×`h` terminal; returns the screen rows.
fn render(app: &mut App, mode: DiffViewMode, w: u16, h: u16) -> Vec<String> {
    if app.diff_view_mode != mode {
        app.diff_view_mode = mode;
        app.rebuild_annotations();
    }
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal
        .draw(|frame| match mode {
            DiffViewMode::Unified => {
                crate::ui::diff_unified::render_unified_diff(frame, app, Rect::new(0, 0, w, h))
            }
            DiffViewMode::SideBySide => crate::ui::diff_side_by_side::render_side_by_side_diff(
                frame,
                app,
                Rect::new(0, 0, w, h),
            ),
        })
        .unwrap();
    let buffer = terminal.backend().buffer().clone();
    (0..h)
        .map(|y| {
            (0..w)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect()
}

fn answer_rows(app: &App, idx: usize) -> Vec<usize> {
    app.line_annotations
        .iter()
        .enumerate()
        .filter(|(_, a)| matches!(a, AnnotatedLine::AgentAnswerLine { answer_idx, .. } if *answer_idx == idx))
        .map(|(i, _)| i)
        .collect()
}

fn shown_answers(app: &App) -> Vec<usize> {
    let mut shown: Vec<usize> = app
        .line_annotations
        .iter()
        .filter_map(|a| match a {
            AnnotatedLine::AgentAnswerLine { answer_idx, .. } => Some(*answer_idx),
            _ => None,
        })
        .collect();
    shown.dedup();
    shown
}

/// The rendered rows and the annotations agree: as many rows as
/// annotations, and each answer row shows its part of the box.
fn assert_rows_match(app: &App, screen: &[String]) {
    assert_eq!(app.total_lines(), app.line_annotations.len());
    // The block border takes the first and the last row.
    assert_eq!(
        app.diff_row_to_annotation.len(),
        app.line_annotations.len(),
        "every annotation row is drawn once (the screen is taller)"
    );
    for (screen_row, &ann) in app.diff_row_to_annotation.iter().enumerate() {
        let text = &screen[screen_row + 1];
        match &app.line_annotations[ann] {
            AnnotatedLine::AgentAnswerLine {
                answer_idx, row, ..
            } => {
                let rows = answer_rows(app, *answer_idx).len();
                if *row == 0 {
                    assert!(text.contains(ANSWER_ICON), "row {screen_row}: {text}");
                } else if *row + 1 == rows {
                    assert!(text.contains('╰'), "row {screen_row}: {text}");
                } else {
                    assert!(text.contains('│'), "row {screen_row}: {text}");
                }
            }
            other => assert!(
                !text.contains(ANSWER_ICON),
                "row {screen_row} ({other:?}) shows an answer: {text}"
            ),
        }
    }
}

#[test]
fn rows_match_the_annotations_in_both_views_and_after_a_width_change() {
    let mut app = app_with_answers();
    for mode in [DiffViewMode::Unified, DiffViewMode::SideBySide] {
        for width in [100, 60, 100] {
            let screen = render(&mut app, mode, width, 200);
            assert_rows_match(&app, &screen);
            // The file box, the expanded line 8, then line 11: in unified the
            // deleted line has its own row; side by side it shares the row
            // with the added line 11.
            let expected = match mode {
                DiffViewMode::Unified => vec![4, 3, 2, 0, 1],
                DiffViewMode::SideBySide => vec![4, 3, 0, 1, 2],
            };
            assert_eq!(shown_answers(&app), expected, "{mode:?}");
        }
    }
}

#[test]
fn a_box_comes_after_the_comments_and_threads_of_its_row() {
    let mut app = app_with_answers();
    for mode in [DiffViewMode::Unified, DiffViewMode::SideBySide] {
        render(&mut app, mode, 100, 200);
        let last_thread = app
            .line_annotations
            .iter()
            .rposition(|a| matches!(a, AnnotatedLine::RemoteThreadLine { .. }))
            .unwrap();
        let last_comment = app
            .line_annotations
            .iter()
            .rposition(|a| matches!(a, AnnotatedLine::LineComment { .. }))
            .unwrap();
        let first = answer_rows(&app, 0)[0];
        assert!(first > last_thread && first > last_comment, "{mode:?}");
        // The expanded line 8 is followed by its box.
        let rows = answer_rows(&app, 3);
        assert!(matches!(
            app.line_annotations[rows[0] - 1],
            AnnotatedLine::ExpandedContext { .. }
        ));
        // The file box follows the file header.
        let rows = answer_rows(&app, 4);
        assert!(matches!(
            app.line_annotations[rows[0] - 1],
            AnnotatedLine::FileHeader { .. }
        ));
    }
}

#[test]
fn rows_match_with_wrap_and_markdown_off() {
    let mut app = app_with_answers();
    app.render_markdown = false;
    app.agent_answers[0].set_text("word ".repeat(60));
    app.agent_answers_changed();
    for mode in [DiffViewMode::Unified, DiffViewMode::SideBySide] {
        let screen = render(&mut app, mode, 70, 200);
        assert_rows_match(&app, &screen);
        app.set_diff_wrap(true);
        render(&mut app, mode, 70, 200);
        assert_eq!(app.total_lines(), app.line_annotations.len());
        for ann in answer_rows(&app, 0) {
            assert_eq!(crate::ui::row_height::annotation_row_height(&app, ann), 1);
        }
        app.set_diff_wrap(false);
    }
}

#[test]
fn an_answer_whose_anchor_is_not_rendered_has_no_box_but_is_listed() {
    let mut app = app_with_answers();
    render(&mut app, DiffViewMode::Unified, 100, 200);
    assert!(answer_rows(&app, 5).is_empty());
    assert!(answer_rows(&app, 6).is_empty());
    let (lines, ranges) = crate::agent::answers_view::list_lines(&app, 100);
    assert_eq!(ranges.len(), 7);
    let text: Vec<String> = lines
        .iter()
        .map(|(line, _)| line.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect();
    let joined = text.join("\n");
    assert!(
        joined.contains("gone.rs:3 (not shown in the diff)"),
        "{joined}"
    );
    assert!(joined.contains("src/lib.rs:30 (not shown in the diff)"));
    assert!(!joined.contains("src/lib.rs:11 (not shown"));

    // A file filter hides the file: its boxes go too.
    app.diff_state.cursor_line = 0;
    app.agent_answers.truncate(1);
    app.agent_answers_changed();
    assert!(answer_rows(&app, 0).len() > 1);
    app.diff_files
        .retain(|f| f.display_path() != Path::new("src/lib.rs"));
    app.rebuild_annotations();
    assert!(answer_rows(&app, 0).is_empty());
}

fn box_text(answer: &AgentAnswer, now: DateTime<Local>, markdown: bool) -> Vec<String> {
    format_answer_box(&crate::theme::Theme::dark(), answer, now, 60, markdown)
        .iter()
        .map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect()
}

#[test]
fn the_box_shows_the_heading_the_question_and_the_answer() {
    let app = app_with_answers();
    let asked = app.agent_answers[0].asked_at;
    let hhmm = asked.format("%H:%M").to_string();
    let now = asked + ChronoDuration::seconds(42);

    // Done, markdown: no state, the question as a quote, no `**`.
    let done = box_text(&app.agent_answers[0], now, true);
    assert_eq!(
        done[0].trim_end_matches('─').trim_end(),
        format!("    ╭── 🧭 vega · {hhmm}")
    );
    assert_eq!(done[1], "    │  > why is a 2 now?");
    assert!(done[2].contains("Because it is cheaper."), "{done:?}");
    assert!(!done.iter().any(|l| l.contains("**")));
    assert!(done.iter().any(|l| l.contains("let a = 2;")));
    assert!(done.last().unwrap().starts_with("    ╰"));
    assert!(done.iter().all(|l| l.width() < 60), "{done:?}");

    // Partial: the state with the elapsed time, ` …` after the text.
    let partial = box_text(&app.agent_answers[1], now, true);
    assert!(partial[0].contains(&format!("vega · {hhmm} · answering 0:42")));
    assert_eq!(partial[2], "    │  It is …");

    // Sending, no text yet: only the dots.
    let sending = box_text(&app.agent_answers[2], now, true);
    assert!(sending[0].contains("· sending 0:42"));
    assert_eq!(sending[2], "    │  …");
    assert_eq!(sending.len(), 4);

    // Lost: the reason in the heading, no body.
    let lost = box_text(&app.agent_answers[4], now, true);
    assert!(lost[0].contains(&format!("vega · {hhmm} · lost: pi quit")));
    assert_eq!(lost.len(), 3);

    // Plain text: the source as it is, wrapped.
    let plain = box_text(&app.agent_answers[0], now, false);
    assert_eq!(plain[2], "    │  **Because** it is cheaper.");

    // The row count does not depend on the time.
    let later = asked + ChronoDuration::seconds(3600);
    assert_eq!(
        box_text(&app.agent_answers[1], later, true).len(),
        partial.len()
    );
}

#[test]
fn a_long_heading_is_cut_to_the_width() {
    let mut app = app_with_answers();
    app.agent_answers[4].reason = Some("x".repeat(200));
    let lost = box_text(&app.agent_answers[4], Local::now(), true);
    assert!(lost[0].ends_with("… ") || lost[0].contains('…'), "{lost:?}");
    assert!(lost[0].width() < 60);
}

#[test]
fn the_navigator_has_one_row_per_box_and_jumps_to_it() {
    let mut app = app_with_answers();
    render(&mut app, DiffViewMode::Unified, 100, 200);
    let items = app.build_comment_navigator_items();
    let answers: Vec<_> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| matches!(item.kind, crate::app::CommentNavigatorKind::Answer { .. }))
        .collect();
    assert_eq!(answers.len(), 5, "one row per rendered box");
    let (nav_idx, item) = answers
        .iter()
        .find(|(_, item)| item.key == crate::app::CommentNavigatorKey::Answer { answer_idx: 3 })
        .unwrap();
    assert_eq!(
        item.kind,
        crate::app::CommentNavigatorKind::Answer {
            question: "what is line 8?".to_string()
        }
    );
    app.diff_state.cursor_line = 0;
    app.focused_panel = FocusedPanel::Comments;
    app.comment_navigator_state.select(*nav_idx);
    assert!(app.jump_to_selected_comment());
    assert_eq!(app.diff_state.cursor_line, answer_rows(&app, 3)[0]);
    assert_eq!(app.agent_answer_idx_at_cursor(), Some(3));
}

/// `y` on a box and `<leader>i` copy through `clipboard_command`, like the
/// other copies of the TUI.
#[cfg(unix)]
#[test]
fn answer_and_id_copies_use_the_clipboard_command() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("clip.txt");
    let mut app = app_with_answers();
    app.clipboard_command = Some(format!("cat > '{}'", out.display()));
    app.diff_state.cursor_line = answer_rows(&app, 0)[2];
    assert!(app.copy_agent_answer_at_cursor());
    assert_eq!(std::fs::read_to_string(&out).unwrap(), DONE_TEXT);
    assert_eq!(
        app.message.as_ref().map(|m| m.content.as_str()),
        Some("Answer copied to clipboard")
    );

    app.agent.name = Some("dunlin".to_string());
    app.copy_agent_id();
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "Use tuicr dunlin.");
    assert_eq!(
        app.message.as_ref().map(|m| m.content.as_str()),
        Some("Copied: Use tuicr dunlin.")
    );
}

#[test]
fn y_copies_the_answer_on_a_box_only() {
    let mut app = app_with_answers();
    app.diff_state.cursor_line = answer_rows(&app, 0)[2];
    assert_eq!(
        app.agent_answer_copy_text_at_cursor().as_deref(),
        Some(DONE_TEXT)
    );
    // A lost answer without text copies the reason.
    app.diff_state.cursor_line = answer_rows(&app, 4)[0];
    assert_eq!(
        app.agent_answer_copy_text_at_cursor().as_deref(),
        Some("pi quit")
    );
    // Not on a box: nothing (y exports the review as before).
    app.diff_state.cursor_line = answer_rows(&app, 0)[0] - 1;
    assert_eq!(app.agent_answer_copy_text_at_cursor(), None);
}

#[test]
fn comment_keys_do_not_act_on_a_box() {
    let mut app = app_with_answers();
    let comments = app.session.comment_count();
    app.diff_state.cursor_line = answer_rows(&app, 0)[1];
    crate::handler::handle_diff_action(&mut app, Action::EditComment);
    assert_eq!(app.input_mode, InputMode::Normal);
    assert!(
        app.message
            .as_ref()
            .is_some_and(|m| m.content.starts_with("Answer from pi — read only"))
    );
    crate::handler::handle_diff_action(&mut app, Action::AddLineComment);
    assert_eq!(app.input_mode, InputMode::Normal);
    crate::handler::handle_diff_action(&mut app, Action::AddSuggestion);
    assert_eq!(app.input_mode, InputMode::Normal);
    assert_eq!(app.session.comment_count(), comments);
}

#[test]
fn dd_on_a_box_removes_the_answer() {
    let mut app = app_with_answers();
    app.diff_state.cursor_line = answer_rows(&app, 1)[1];
    let comments = app.session.comment_count();
    assert!(app.delete_comment_at_cursor());
    assert_eq!(app.agent_answers.len(), 6);
    assert!(app.agent_answers.iter().all(|a| a.id != "a000001"));
    assert_eq!(app.session.comment_count(), comments, "no comment removed");
    // The cursor goes to the row above the removed box: the box of answer 0.
    assert!(matches!(
        app.line_annotations[app.diff_state.cursor_line],
        AnnotatedLine::AgentAnswerLine { answer_idx: 0, .. }
    ));
}

#[test]
fn the_cursor_stays_on_its_row_when_a_box_above_grows() {
    let mut app = app_with_answers();
    render(&mut app, DiffViewMode::Unified, 100, 30);
    let target = app
        .line_annotations
        .iter()
        .position(|a| {
            matches!(
                a,
                AnnotatedLine::DiffLine {
                    new_lineno: Some(12),
                    ..
                }
            )
        })
        .unwrap();
    app.diff_state.cursor_line = target;
    app.diff_state.scroll_offset = target - 5;
    let before = app.line_annotations[target].clone();
    let top_before = app.line_annotations[app.diff_state.scroll_offset].clone();
    let rows_before = answer_rows(&app, 1).len();

    app.agent_answers[1].set_text("It is\n\nlonger\n\nand longer");
    app.agent_answers_changed();
    assert!(answer_rows(&app, 1).len() > rows_before, "the box grew");
    let cursor = app.diff_state.cursor_line;
    assert_eq!(app.line_annotations[cursor], before);
    assert_eq!(
        app.line_annotations[app.diff_state.scroll_offset], top_before,
        "the top row of the view stays"
    );

    // On a box row: the cursor stays on that row of the box.
    let on_box = answer_rows(&app, 1)[2];
    app.diff_state.cursor_line = on_box;
    let more = format!("{}\n\nmore", app.agent_answers[0].text);
    app.agent_answers[0].set_text(more);
    app.agent_answers_changed();
    assert!(matches!(
        app.line_annotations[app.diff_state.cursor_line],
        AnnotatedLine::AgentAnswerLine {
            answer_idx: 1,
            row: 2,
            ..
        }
    ));

    // A change that keeps the height does not rebuild.
    let annotations = app.line_annotations.clone();
    app.agent_answers[1].set_text("It is\n\nlonger\n\nand longes");
    app.agent_answers_changed();
    assert_eq!(app.line_annotations, annotations);
}

#[test]
fn answers_list_keys() {
    use crate::agent::answers_view::handle_answers_action;
    let mut app = app_with_answers();
    render(&mut app, DiffViewMode::Unified, 100, 200);
    let run = |app: &mut App, command: &str| {
        app.enter_command_mode();
        app.command_buffer = command.to_string();
        handle_command_action(app, Action::SubmitInput);
    };
    let draw = |app: &mut App| {
        let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
        terminal
            .draw(|frame| {
                crate::agent::answers_view::render_answers(frame, app, Rect::new(0, 0, 100, 40))
            })
            .unwrap();
    };
    run(&mut app, "answers");
    assert_eq!(app.input_mode, InputMode::Answers);
    draw(&mut app);
    handle_answers_action(&mut app, Action::CursorDown(1));
    handle_answers_action(&mut app, Action::CursorDown(1));
    handle_answers_action(&mut app, Action::CursorUp(1));
    assert_eq!(app.agent.answers_view.selected, 1);

    // Enter jumps to the box.
    handle_answers_action(&mut app, Action::SubmitInput);
    assert_eq!(app.input_mode, InputMode::Normal);
    assert_eq!(app.agent_answer_idx_at_cursor(), Some(1));
    assert_eq!(app.diff_state.cursor_line, answer_rows(&app, 1)[0]);

    // An answer without a box: a message, the list stays.
    run(&mut app, "answers");
    draw(&mut app);
    handle_answers_action(&mut app, Action::GoToBottom);
    handle_answers_action(&mut app, Action::CursorUp(1));
    assert_eq!(app.agent.answers_view.selected, 5);
    handle_answers_action(&mut app, Action::SubmitInput);
    assert_eq!(app.input_mode, InputMode::Answers);
    assert_eq!(
        app.message.as_ref().map(|m| m.content.as_str()),
        Some("answer not shown in the diff: gone.rs:3")
    );

    // d removes the selected one.
    handle_answers_action(&mut app, Action::AnswersRemove);
    assert_eq!(app.agent_answers.len(), 6);
    assert!(app.agent_answers.iter().all(|a| a.id != "a000005"));
    assert_eq!(app.agent.answers_view.selected, 5);
    draw(&mut app);

    // Esc closes.
    handle_answers_action(&mut app, Action::ExitMode);
    assert_eq!(app.input_mode, InputMode::Normal);

    // :answers clear removes all.
    run(&mut app, "answers clear");
    assert!(app.agent_answers.is_empty());
    assert_eq!(
        app.message.as_ref().map(|m| m.content.as_str()),
        Some("Removed 6 answers")
    );
    assert!(shown_answers(&app).is_empty());
}

#[test]
fn the_d_key_maps_to_remove_in_the_list() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut app = app_with_answers();
    app.input_mode = InputMode::Answers;
    let map = |app: &App, code| {
        crate::handler::map_normal_path_key(app, KeyEvent::new(code, KeyModifiers::NONE))
    };
    assert_eq!(map(&app, KeyCode::Char('d')), Action::AnswersRemove);
    assert_eq!(map(&app, KeyCode::Char('j')), Action::CursorDown(1));
    assert_eq!(map(&app, KeyCode::Esc), Action::ExitMode);
}

#[test]
fn answers_are_not_exported_or_saved() {
    let app = app_with_answers();
    let export = crate::output::generate_export_content(
        &app.session,
        &app.diff_source,
        &app.comment_types,
        &app.export,
        &app.forge_review_threads,
        None,
        &crate::output::ExportDiff::default(),
    )
    .unwrap();
    assert!(export.contains("a local note"), "{export}");
    for answer in &app.agent_answers {
        assert!(!export.contains(&answer.question), "{export}");
    }
    assert!(!export.contains("cheaper"));
    let saved = serde_json::to_string(&app.session).unwrap();
    assert!(!saved.contains("cheaper"));
    assert!(!saved.contains("why is a 2 now?"));
    assert!(app.session.reply_comments.is_empty());
}

fn list_text(app: &App) -> String {
    let (lines, _) = crate::agent::answers_view::list_lines(app, 100);
    lines
        .iter()
        .map(|(line, _)| {
            line.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_reload_that_shifts_the_anchor_line_hides_the_box() {
    let mut app = app_with_answers();
    assert!(!answer_rows(&app, 0).is_empty());
    // `:e` after a line was added above line 11: line 11 is now another
    // line, and `let a = 2;` moved to line 12.
    let lib = app
        .diff_files
        .iter()
        .position(|f| f.display_path() == Path::new("src/lib.rs"))
        .unwrap();
    app.diff_files[lib].hunks[0].lines = vec![
        line(LineOrigin::Context, "fn x() {", Some(10), Some(10)),
        line(LineOrigin::Deletion, "    let a = 1;", Some(11), None),
        line(LineOrigin::Addition, "    // a new line", None, Some(11)),
        line(LineOrigin::Addition, "    let a = 2;", None, Some(12)),
        line(LineOrigin::Context, "}", Some(12), Some(13)),
    ];
    app.rebuild_annotations();
    assert!(answer_rows(&app, 0).is_empty(), "not under the wrong line");
    assert!(answer_rows(&app, 1).is_empty());
    // The old side did not change: its box stays.
    assert!(!answer_rows(&app, 2).is_empty());
    let text = list_text(&app);
    assert!(
        text.contains("src/lib.rs:11 (not shown, the diff changed)"),
        "{text}"
    );

    // Enter in the list stays there with the reason.
    app.enter_answers_mode();
    app.answers_jump_selected();
    assert_eq!(app.input_mode, InputMode::Answers);
    assert_eq!(
        app.message.as_ref().map(|m| m.content.as_str()),
        Some("answer not shown, the diff changed: src/lib.rs:11")
    );
}

#[test]
fn another_target_or_a_new_pr_head_hides_the_boxes() {
    let mut app = app_with_answers();
    assert!(!answer_rows(&app, 0).is_empty());
    // Another target of the same repository.
    app.diff_source = DiffSource::Staged;
    app.rebuild_annotations();
    assert!(shown_answers(&app).is_empty(), "{:?}", shown_answers(&app));
    assert!(list_text(&app).contains("src/lib.rs:8 (not shown, the diff changed)"));
    // Back to the target of the questions: the boxes come back.
    app.diff_source = DiffSource::WorkingTree;
    app.rebuild_annotations();
    assert!(!answer_rows(&app, 0).is_empty());

    // A PR: answers asked at one head are not shown after a push.
    app.diff_source = crate::agent::place::tests::pr_source("1a2b3c4d5e6f");
    app.stamp_agent_answers();
    app.rebuild_annotations();
    assert!(!answer_rows(&app, 0).is_empty());
    app.diff_source = crate::agent::place::tests::pr_source("2b3c4d5e6f7a");
    app.rebuild_annotations();
    assert!(shown_answers(&app).is_empty());
}

#[test]
fn the_rows_of_a_box_are_built_once_until_the_answer_or_the_theme_changes() {
    let mut app = app_with_answers();
    app.diff_state.viewport_width = 100;
    let rows = app.agent_answer_rows(&app.agent_answers[1]);
    // A second count reuses the cached rows: a marker in the cache shows it.
    let width = app.diff_state.viewport_width.saturating_sub(1);
    *app.agent_answers[1].box_cache.borrow_mut() = Some(BoxCache {
        width,
        render_markdown: app.render_markdown,
        rows: vec![Line::from("cached"); 40],
    });
    assert_eq!(app.agent_answer_rows(&app.agent_answers[1]), 41);
    // Another width builds them again.
    app.diff_state.viewport_width += 7;
    assert_ne!(app.agent_answer_rows(&app.agent_answers[1]), 41);
    app.diff_state.viewport_width -= 7;
    assert_eq!(app.agent_answer_rows(&app.agent_answers[1]), rows);

    // An event that changes the text drops them.
    *app.agent_answers[1].box_cache.borrow_mut() = Some(BoxCache {
        width,
        render_markdown: app.render_markdown,
        rows: vec![Line::from("cached"); 40],
    });
    assert!(
        app.agent_answers[1].apply(crate::agent::ask::AskEvent::Partial(
            "It is fine".to_string()
        ))
    );
    assert_eq!(app.agent_answer_rows(&app.agent_answers[1]), rows);

    // A new theme drops them too.
    *app.agent_answers[1].box_cache.borrow_mut() = Some(BoxCache {
        width,
        render_markdown: app.render_markdown,
        rows: vec![Line::from("cached"); 40],
    });
    app.set_theme(crate::theme::Theme::light());
    assert_eq!(app.agent_answer_rows(&app.agent_answers[1]), rows);
}

#[test]
fn a_box_that_is_not_rendered_does_not_rebuild_the_annotations() {
    let mut app = app_with_answers();
    // Collapse `src/lib.rs`: its boxes (answer 1 is open) are not rendered.
    let lib = app
        .diff_files
        .iter()
        .position(|f| f.display_path() == Path::new("src/lib.rs"))
        .unwrap();
    let toggle = |app: &mut App| {
        app.diff_state.current_file_idx = lib;
        app.diff_state.cursor_line = app
            .line_annotations
            .iter()
            .position(|a| matches!(a, AnnotatedLine::FileHeader { file_idx } if *file_idx == lib))
            .unwrap();
        assert!(app.toggle_file_collapse());
    };
    toggle(&mut app);
    assert!(answer_rows(&app, 1).is_empty());
    // A marker row that a build never puts last: a rebuild drops it.
    app.line_annotations
        .push(AnnotatedLine::ReviewCommentsHeader);
    assert!(
        app.agent_answers[1].apply(crate::agent::ask::AskEvent::Partial(
            "It is\n\nmuch\n\nlonger\n\nnow".to_string()
        ))
    );
    app.agent_answers_changed();
    assert_eq!(
        app.line_annotations.last(),
        Some(&AnnotatedLine::ReviewCommentsHeader)
    );
    // A rendered box that grows rebuilds.
    toggle(&mut app);
    let rows = answer_rows(&app, 1).len();
    app.line_annotations
        .push(AnnotatedLine::ReviewCommentsHeader);
    assert!(
        app.agent_answers[1].apply(crate::agent::ask::AskEvent::Partial(
            "It is\n\nmuch\n\nlonger\n\nnow\n\nand more".to_string()
        ))
    );
    app.agent_answers_changed();
    assert_ne!(
        app.line_annotations.last(),
        Some(&AnnotatedLine::ReviewCommentsHeader)
    );
    assert!(answer_rows(&app, 1).len() > rows);
}

#[test]
fn the_wheel_and_the_page_keys_scroll_the_answers_list() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
    let mut app = app_with_answers();
    let draw = |app: &mut App| {
        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
        terminal
            .draw(|frame| {
                crate::agent::answers_view::render_answers(frame, app, Rect::new(0, 0, 100, 12))
            })
            .unwrap();
    };
    app.enter_answers_mode();
    draw(&mut app);
    let wheel = |app: &mut App, kind| {
        crate::handler::handle_mouse_event(
            app,
            MouseEvent {
                kind,
                column: 10,
                row: 5,
                modifiers: KeyModifiers::NONE,
            },
        );
    };
    wheel(&mut app, MouseEventKind::ScrollDown);
    let offset = app.agent.answers_view.scroll_offset;
    assert!(offset > 0, "the wheel scrolls the list");
    // The next draw keeps the scroll, and the selection is in the view.
    draw(&mut app);
    assert_eq!(app.agent.answers_view.scroll_offset, offset);
    let view = &app.agent.answers_view;
    let (start, end) = view.ranges[view.selected];
    assert!(end > view.scroll_offset && start < view.scroll_offset + view.viewport_height);

    crate::handler::handle_key(
        &mut app,
        KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
    );
    assert!(
        app.agent.answers_view.scroll_offset > offset,
        "Ctrl-d pages down"
    );
    crate::handler::handle_key(&mut app, KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
    wheel(&mut app, MouseEventKind::ScrollUp);
    draw(&mut app);
    assert_eq!(app.agent.answers_view.scroll_offset, 0);
    assert_eq!(app.input_mode, InputMode::Answers);
}
