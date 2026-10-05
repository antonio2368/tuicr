//! Tests for choosing the comment side in side-by-side view: `<leader>h` /
//! `<leader>l` walk the panes and set `cursor_side`, and `get_line_at_cursor`
//! resolves that preference (clamped to the sides a line actually has). The
//! plain horizontal keys keep scrolling in every view.

use crate::app::*;
use crate::input::Action;
use crate::model::{DiffHunk, DiffLine, FileStatus, LineOrigin};
use crate::vcs::traits::VcsType;

struct TestReviewsDir {
    _dir: tempfile::TempDir,
}

impl TestReviewsDir {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("failed to create test reviews dir");
        crate::persistence::storage::set_test_reviews_dir(Some(dir.path().to_path_buf()));
        Self { _dir: dir }
    }
}

impl Drop for TestReviewsDir {
    fn drop(&mut self) {
        crate::persistence::storage::set_test_reviews_dir(None);
    }
}

struct DummyVcs {
    info: VcsInfo,
}

impl VcsBackend for DummyVcs {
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
        _start_line: u32,
        _end_line: u32,
    ) -> Result<Vec<DiffLine>> {
        Ok(Vec::new())
    }
    fn file_line_count(
        &self,
        _file_path: &Path,
        _file_status: FileStatus,
        _ref_commit: Option<&str>,
    ) -> Result<u32> {
        Ok(0)
    }
}

fn build_app() -> App {
    let vcs_info = VcsInfo {
        root_path: PathBuf::from("/tmp"),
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
    App::build(
        Box::new(DummyVcs {
            info: vcs_info.clone(),
        }),
        vcs_info,
        Theme::dark(),
        None,
        false,
        Vec::new(),
        session,
        DiffSource::WorkingTree,
        InputMode::Normal,
        Vec::new(),
        None,
        None,
    )
    .expect("failed to build test app")
}

fn sbs_line(old_lineno: Option<u32>, new_lineno: Option<u32>) -> AnnotatedLine {
    AnnotatedLine::SideBySideLine {
        file_idx: 0,
        hunk_idx: 0,
        del_line_idx: old_lineno.map(|_| 0),
        add_line_idx: new_lineno.map(|_| 0),
        old_lineno,
        new_lineno,
    }
}

fn diff_line(content: &str, old_lineno: Option<u32>, new_lineno: Option<u32>) -> DiffLine {
    DiffLine {
        origin: LineOrigin::Context,
        content: content.replace('\t', "    "),
        raw_content: Some(content.to_string()),
        old_lineno,
        new_lineno,
        highlighted_spans: None,
    }
}

fn diff_file(lines: Vec<DiffLine>) -> DiffFile {
    DiffFile {
        old_path: Some(PathBuf::from("src/lib.rs")),
        new_path: Some(PathBuf::from("src/lib.rs")),
        status: FileStatus::Modified,
        hunks: vec![DiffHunk {
            header: "@@ -1,1 +1,1 @@".to_string(),
            lines,
            old_start: 1,
            old_count: 1,
            new_start: 1,
            new_count: 1,
        }],
        is_binary: false,
        is_too_large: false,
        is_commit_message: false,
        content_hash: 0,
    }
}

fn annotation(line_idx: usize, old_lineno: Option<u32>, new_lineno: Option<u32>) -> AnnotatedLine {
    AnnotatedLine::DiffLine {
        file_idx: 0,
        hunk_idx: 0,
        line_idx,
        old_lineno,
        new_lineno,
    }
}

#[test]
fn context_line_honors_cursor_side_in_side_by_side() {
    let mut app = build_app();
    app.diff_view_mode = DiffViewMode::SideBySide;
    app.line_annotations = vec![sbs_line(Some(10), Some(20))];
    app.diff_state.cursor_line = 0;

    app.cursor_side = LineSide::New;
    assert_eq!(app.get_line_at_cursor(), Some((20, LineSide::New)));

    app.cursor_side = LineSide::Old;
    assert_eq!(app.get_line_at_cursor(), Some((10, LineSide::Old)));
}

#[test]
fn addition_line_clamps_to_new_even_when_old_preferred() {
    let mut app = build_app();
    app.diff_view_mode = DiffViewMode::SideBySide;
    app.line_annotations = vec![sbs_line(None, Some(20))];
    app.diff_state.cursor_line = 0;

    app.cursor_side = LineSide::Old; // no old side on this line
    assert_eq!(app.get_line_at_cursor(), Some((20, LineSide::New)));
}

#[test]
fn deletion_line_clamps_to_old_even_when_new_preferred() {
    let mut app = build_app();
    app.diff_view_mode = DiffViewMode::SideBySide;
    app.line_annotations = vec![sbs_line(Some(10), None)];
    app.diff_state.cursor_line = 0;

    app.cursor_side = LineSide::New; // no new side on this line
    assert_eq!(app.get_line_at_cursor(), Some((10, LineSide::Old)));
}

#[test]
fn unified_view_ignores_cursor_side_and_prefers_new() {
    let mut app = build_app();
    app.diff_view_mode = DiffViewMode::Unified;
    app.line_annotations = vec![sbs_line(Some(10), Some(20))];
    app.diff_state.cursor_line = 0;

    app.cursor_side = LineSide::Old; // ignored in unified
    assert_eq!(app.effective_cursor_side(), LineSide::New);
    assert_eq!(app.get_line_at_cursor(), Some((20, LineSide::New)));
}

#[test]
fn suggestion_for_current_line_uses_raw_source_and_default_type() {
    let mut app = build_app();
    app.diff_files = vec![diff_file(vec![diff_line(
        "\tlet value = 1;",
        Some(7),
        Some(7),
    )])];
    app.line_annotations = vec![annotation(0, Some(7), Some(7))];

    assert!(app.enter_suggestion_for_current_line());
    assert_eq!(app.input_mode, InputMode::Comment);
    assert_eq!(app.comment_buffer, "```suggestion\n\tlet value = 1;\n```");
    assert_eq!(app.comment_cursor, "```suggestion\n".len());
    assert!(app.comment_type.is_none());
    assert_eq!(
        app.comment_line_range,
        Some((LineRange::single(7), LineSide::New))
    );
}

#[test]
fn suggestion_can_be_edited_and_saved_as_a_ranged_line_comment() {
    let _reviews = TestReviewsDir::new();
    let mut app = build_app();
    app.diff_files = vec![diff_file(vec![diff_line("original", Some(7), Some(7))])];
    App::register_diff_files(&mut app.session, &app.diff_files, false);
    app.line_annotations = vec![annotation(0, Some(7), Some(7))];

    assert!(app.enter_suggestion_for_current_line());
    app.comment_buffer = "```suggestion\nreplacement\n```".to_string();
    app.comment_cursor = app.comment_buffer.len();
    app.save_comment();

    let comments = &app
        .session
        .files
        .get(&PathBuf::from("src/lib.rs"))
        .unwrap()
        .line_comments[&7];
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0].content, "```suggestion\nreplacement\n```");
    assert_eq!(comments[0].line_range, Some(LineRange::single(7)));
    assert_eq!(comments[0].side, Some(LineSide::New));
}

#[test]
fn suggestion_uses_the_actual_old_side_content_in_side_by_side_view() {
    let mut app = build_app();
    app.diff_view_mode = DiffViewMode::SideBySide;
    app.cursor_side = LineSide::Old;
    app.diff_files = vec![diff_file(vec![
        diff_line("old value", Some(3), None),
        diff_line("new value", None, Some(8)),
    ])];
    app.line_annotations = vec![AnnotatedLine::SideBySideLine {
        file_idx: 0,
        hunk_idx: 0,
        del_line_idx: Some(0),
        add_line_idx: Some(1),
        old_lineno: Some(3),
        new_lineno: Some(8),
    }];

    assert!(app.enter_suggestion_for_current_line());
    assert_eq!(app.comment_buffer, "```suggestion\nold value\n```");
    assert_eq!(
        app.comment_line_range,
        Some((LineRange::single(3), LineSide::Old))
    );
}

#[test]
fn visual_suggestion_accepts_reversed_mixed_unified_diff_selection() {
    let mut app = build_app();
    app.diff_files = vec![diff_file(vec![
        diff_line("before", Some(10), Some(10)),
        diff_line("removed", Some(11), None),
        diff_line("replacement", None, Some(11)),
        diff_line("after", Some(12), Some(12)),
    ])];
    app.line_annotations = vec![
        annotation(0, Some(10), Some(10)),
        annotation(1, Some(11), None),
        annotation(2, None, Some(11)),
        annotation(3, Some(12), Some(12)),
    ];
    app.input_mode = InputMode::VisualSelect;
    app.visual_selection = Some(VisualSelection {
        anchor: SelPoint {
            annotation_idx: 3,
            char_offset: 1,
            side: LineSide::New,
        },
        head: SelPoint {
            annotation_idx: 0,
            char_offset: 2,
            side: LineSide::New,
        },
    });

    assert!(app.enter_suggestion_from_visual());
    assert_eq!(
        app.comment_buffer,
        "```suggestion\nbefore\nreplacement\nafter\n```"
    );
    assert_eq!(
        app.comment_line_range,
        Some((LineRange::new(10, 12), LineSide::New))
    );
}

#[test]
fn visual_suggestion_skips_inline_remote_thread_rows() {
    let mut app = build_app();
    app.diff_files = vec![diff_file(vec![
        diff_line("first", Some(10), Some(10)),
        diff_line("second", Some(11), Some(11)),
    ])];
    app.line_annotations = vec![
        annotation(0, Some(10), Some(10)),
        AnnotatedLine::RemoteThreadLine {
            thread_idx: 0,
            comment_idx: 0,
        },
        annotation(1, Some(11), Some(11)),
    ];
    app.input_mode = InputMode::VisualSelect;
    app.visual_selection = Some(VisualSelection {
        anchor: SelPoint {
            annotation_idx: 0,
            char_offset: 0,
            side: LineSide::New,
        },
        head: SelPoint {
            annotation_idx: 2,
            char_offset: 0,
            side: LineSide::New,
        },
    });

    assert!(app.enter_suggestion_from_visual());
    assert_eq!(app.comment_buffer, "```suggestion\nfirst\nsecond\n```");
}

#[test]
fn visual_suggestion_rejects_cross_file_and_noncontiguous_ranges() {
    let mut cross_file = build_app();
    cross_file.diff_files = vec![
        diff_file(vec![diff_line("first", Some(1), Some(1))]),
        diff_file(vec![diff_line("second", Some(2), Some(2))]),
    ];
    cross_file.line_annotations = vec![
        annotation(0, Some(1), Some(1)),
        AnnotatedLine::DiffLine {
            file_idx: 1,
            hunk_idx: 0,
            line_idx: 0,
            old_lineno: Some(2),
            new_lineno: Some(2),
        },
    ];
    cross_file.input_mode = InputMode::VisualSelect;
    cross_file.visual_selection = Some(VisualSelection {
        anchor: SelPoint {
            annotation_idx: 0,
            char_offset: 0,
            side: LineSide::New,
        },
        head: SelPoint {
            annotation_idx: 1,
            char_offset: 0,
            side: LineSide::New,
        },
    });
    assert!(!cross_file.enter_suggestion_from_visual());

    let mut noncontiguous = build_app();
    noncontiguous.diff_files = vec![diff_file(vec![
        diff_line("first", Some(1), Some(1)),
        diff_line("third", Some(3), Some(3)),
    ])];
    noncontiguous.line_annotations = vec![
        annotation(0, Some(1), Some(1)),
        annotation(1, Some(3), Some(3)),
    ];
    noncontiguous.input_mode = InputMode::VisualSelect;
    noncontiguous.visual_selection = Some(VisualSelection {
        anchor: SelPoint {
            annotation_idx: 0,
            char_offset: 0,
            side: LineSide::New,
        },
        head: SelPoint {
            annotation_idx: 1,
            char_offset: 0,
            side: LineSide::New,
        },
    });
    assert!(!noncontiguous.enter_suggestion_from_visual());
}

#[test]
fn suggestion_uses_a_longer_fence_when_source_contains_backticks() {
    let mut app = build_app();
    app.diff_files = vec![diff_file(vec![diff_line("```inner", None, Some(1))])];
    app.line_annotations = vec![annotation(0, None, Some(1))];

    assert!(app.enter_suggestion_for_current_line());
    assert_eq!(app.comment_buffer, "````suggestion\n```inner\n````");
}

#[test]
fn horizontal_keys_scroll_in_side_by_side_and_leave_side_unchanged() {
    let mut app = build_app();
    app.diff_view_mode = DiffViewMode::SideBySide;
    app.cursor_side = LineSide::New;
    app.diff_state.wrap_lines = false;
    app.diff_state.max_content_width = 200;
    app.diff_state.viewport_width = 80;

    // Reviewers expect the horizontal keys to scroll in every view; the side is
    // switched with the `<leader>` panel walk instead.
    crate::handler::handle_diff_action(&mut app, Action::ScrollRight(4));
    assert_eq!(app.diff_state.scroll_x, 4);
    assert_eq!(app.cursor_side, LineSide::New);

    crate::handler::handle_diff_action(&mut app, Action::ScrollLeft(4));
    assert_eq!(app.diff_state.scroll_x, 0);
    assert_eq!(app.cursor_side, LineSide::New);
}

#[test]
fn line_comment_preserves_horizontal_scroll() {
    let mut app = build_app();
    app.diff_view_mode = DiffViewMode::SideBySide;
    app.diff_state.scroll_x = 12;

    app.enter_comment_mode(false, Some((20, LineSide::New)));

    assert_eq!(app.diff_state.scroll_x, 12);
}

#[test]
fn range_comment_preserves_horizontal_scroll() {
    let mut app = build_app();
    app.diff_view_mode = DiffViewMode::SideBySide;
    app.diff_state.scroll_x = 12;
    app.input_mode = InputMode::VisualSelect;
    app.line_annotations = vec![sbs_line(Some(10), Some(20))];
    app.visual_selection = Some(VisualSelection::collapsed(SelPoint {
        annotation_idx: 0,
        char_offset: 0,
        side: LineSide::New,
    }));

    app.enter_comment_from_visual();

    assert_eq!(app.diff_state.scroll_x, 12);
    assert_eq!(app.input_mode, InputMode::Comment);
}

#[test]
fn leader_walk_steps_through_the_side_by_side_panes() {
    let mut app = build_app();
    app.diff_view_mode = DiffViewMode::SideBySide;
    app.show_file_list = true;
    app.focused_panel = FocusedPanel::Diff;
    app.cursor_side = LineSide::New;

    // new -> old inside the diff, then out to the file list.
    app.focus_pane_left();
    assert_eq!(app.focused_panel, FocusedPanel::Diff);
    assert_eq!(app.cursor_side, LineSide::Old);

    app.focus_pane_left();
    assert_eq!(app.focused_panel, FocusedPanel::FileList);
    assert_eq!(app.cursor_side, LineSide::Old);

    // ... and back: file list -> diff (side kept) -> new.
    app.focus_pane_right();
    assert_eq!(app.focused_panel, FocusedPanel::Diff);
    assert_eq!(app.cursor_side, LineSide::Old);

    app.focus_pane_right();
    assert_eq!(app.cursor_side, LineSide::New);

    // Already rightmost: stays put.
    app.focus_pane_right();
    assert_eq!(app.focused_panel, FocusedPanel::Diff);
    assert_eq!(app.cursor_side, LineSide::New);
}

#[test]
fn leader_walk_ignores_the_sides_in_unified_view() {
    let mut app = build_app();
    app.diff_view_mode = DiffViewMode::Unified;
    app.show_file_list = true;
    app.focused_panel = FocusedPanel::Diff;
    app.cursor_side = LineSide::New;

    // Unified has a single pane, so the walk leaves the diff immediately.
    app.focus_pane_left();
    assert_eq!(app.focused_panel, FocusedPanel::FileList);
    assert_eq!(app.cursor_side, LineSide::New);

    app.focus_pane_right();
    assert_eq!(app.focused_panel, FocusedPanel::Diff);
    assert_eq!(app.cursor_side, LineSide::New);
}

#[test]
fn horizontal_keys_scroll_in_unified_and_leave_side_unchanged() {
    let mut app = build_app();
    app.diff_view_mode = DiffViewMode::Unified;
    app.cursor_side = LineSide::New;
    app.diff_state.wrap_lines = false;
    app.diff_state.max_content_width = 100;
    app.diff_state.viewport_width = 10;

    crate::handler::handle_diff_action(&mut app, Action::ScrollRight(4));
    assert_eq!(app.diff_state.scroll_x, 4);
    assert_eq!(app.cursor_side, LineSide::New);
}
