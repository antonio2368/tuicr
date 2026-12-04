use std::path::{Path, PathBuf};

use super::*;
use crate::app::{AnnotatedLine, App, DiffSource, DiffViewMode, GapId, InputMode};
use crate::error::{Result, TuicrError};
use crate::forge::remote_comments::{RemoteCommentSide, RemoteReviewComment, RemoteReviewThread};
use crate::model::{
    Comment, CommentType, DiffFile, DiffHunk, DiffLine, FileStatus, LineOrigin, LineSide,
    ReviewSession, SessionDiffSource,
};
use crate::syntax::SyntaxHighlighter;
use crate::theme::Theme;
use crate::vcs::traits::VcsType;
use crate::vcs::{VcsBackend, VcsInfo};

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

fn line(origin: LineOrigin, text: &str, old: Option<u32>, new: Option<u32>) -> DiffLine {
    DiffLine {
        origin,
        content: text.replace('\t', "    "),
        raw_content: text.contains('\t').then(|| text.to_string()),
        old_lineno: old,
        new_lineno: new,
        highlighted_spans: None,
        stage: None,
    }
}

/// `src/lib.rs`: one hunk with a context line, a deletion, an addition and
/// a context line.
fn diff_file() -> DiffFile {
    DiffFile {
        old_path: Some(PathBuf::from("src/lib.rs")),
        new_path: Some(PathBuf::from("src/lib.rs")),
        status: FileStatus::Modified,
        hunks: vec![DiffHunk {
            header: "@@ -10,3 +10,3 @@ fn x".to_string(),
            lines: vec![
                line(LineOrigin::Context, "fn x() {", Some(10), Some(10)),
                line(LineOrigin::Deletion, "\tlet a = 1;", Some(11), None),
                line(LineOrigin::Addition, "\tlet a = 2;", None, Some(11)),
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

/// An app on `/repo` with [`diff_file`] and its annotations built.
pub(crate) fn app_with_lines() -> App {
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
        Box::new(DummyVcs {
            info: vcs_info.clone(),
        }),
        vcs_info,
        Theme::dark(),
        None,
        false,
        vec![diff_file()],
        session,
        DiffSource::WorkingTree,
        InputMode::Normal,
        Vec::new(),
        None,
        None,
    )
    .expect("failed to build test app");
    app.focused_panel = crate::app::FocusedPanel::Diff;
    app.rebuild_annotations();
    app
}

/// A GitHub PR source of `o/r#12` at `head`.
pub(crate) fn pr_source(head: &str) -> DiffSource {
    DiffSource::PullRequest(Box::new(crate::app::PullRequestDiffSource {
        key: crate::forge::traits::PrSessionKey::new(
            crate::forge::traits::ForgeRepository::github("github.com", "o", "r"),
            12,
            head,
        ),
        base_sha: "9f8e7d6c5b4a".to_string(),
        title: "PR".to_string(),
        url: "https://github.com/o/r/pull/12".to_string(),
        head_ref_name: "feature".to_string(),
        base_ref_name: "main".to_string(),
        state: "OPEN".to_string(),
        closed: false,
        merged: false,
    }))
}

fn index_of(app: &App, pred: impl Fn(&AnnotatedLine) -> bool) -> usize {
    app.line_annotations
        .iter()
        .position(pred)
        .expect("annotation not found")
}

fn diff_row(app: &App, line_idx: usize) -> usize {
    index_of(
        app,
        |a| matches!(a, AnnotatedLine::DiffLine { line_idx: l, .. } if *l == line_idx),
    )
}

#[test]
fn cursor_on_an_added_line() {
    let mut app = app_with_lines();
    app.diff_state.cursor_line = diff_row(&app, 2);

    let place = place(&app).expect("a place");

    assert_eq!(place.kind, PlaceKind::Cursor);
    assert_eq!(place.file, "src/lib.rs");
    assert_eq!(place.old_file, None);
    assert_eq!(place.status, "modified");
    assert_eq!(place.side, Some(LineSide::New));
    assert_eq!((place.start, place.end), (Some(11), Some(11)));
    assert_eq!(
        place.lines,
        vec![PlaceLine {
            old: None,
            new: Some(11),
            origin: "+".to_string(),
            text: "\tlet a = 2;".to_string(),
        }]
    );
    let hunk = place.hunk.expect("the hunk");
    assert_eq!(hunk.header, "@@ -10,3 +10,3 @@ fn x");
    assert_eq!(hunk.text, " fn x() {\n-\tlet a = 1;\n+\tlet a = 2;\n }");
    assert_eq!(place.source.kind, "working_tree");
    assert_eq!(place.checkout.as_deref(), Some("/repo"));
    assert_eq!(place.comment, None);
    assert_eq!(place.thread, None);
}

#[test]
fn cursor_on_a_deleted_line_in_side_by_side() {
    let mut app = app_with_lines();
    app.diff_view_mode = DiffViewMode::SideBySide;
    app.rebuild_annotations();
    app.cursor_side = LineSide::Old;
    // The row that pairs the deletion with the addition.
    app.diff_state.cursor_line = index_of(&app, |a| {
        matches!(
            a,
            AnnotatedLine::SideBySideLine {
                del_line_idx: Some(1),
                ..
            }
        )
    });

    let place = place(&app).expect("a place");
    assert_eq!(place.side, Some(LineSide::Old));
    assert_eq!((place.start, place.end), (Some(11), Some(11)));
    assert_eq!(place.lines[0].origin, "-");
    assert_eq!(place.lines[0].old, Some(11));
    assert_eq!(place.lines[0].text, "\tlet a = 1;");

    // The new side of the same row is the addition.
    app.cursor_side = LineSide::New;
    let place = super::place(&app).expect("a place");
    assert_eq!(place.side, Some(LineSide::New));
    assert_eq!(place.lines[0].origin, "+");
}

#[test]
fn cursor_on_an_expanded_context_line() {
    let mut app = app_with_lines();
    let gap_id = GapId {
        file_idx: 0,
        hunk_idx: 0,
    };
    app.expanded_top.insert(
        gap_id.clone(),
        vec![line(LineOrigin::Context, "use std::fmt;", Some(3), Some(3))],
    );
    app.line_annotations = vec![AnnotatedLine::ExpandedContext {
        gap_id,
        line_idx: 0,
    }];
    app.diff_state.cursor_line = 0;

    let place = place(&app).expect("a place");
    assert_eq!(place.side, Some(LineSide::New));
    assert_eq!((place.start, place.end), (Some(3), Some(3)));
    assert_eq!(place.lines[0].origin, " ");
    assert_eq!(place.lines[0].old, Some(3));
    assert_eq!(place.lines[0].new, Some(3));
    assert_eq!(place.hunk, None, "an expanded line is in no hunk");
}

#[test]
fn visual_selection_takes_the_diff_lines_of_the_range() {
    let mut app = app_with_lines();
    let first = diff_row(&app, 0);
    let last = diff_row(&app, 3);
    app.diff_state.cursor_line = first;
    app.enter_visual_mode_at_cursor();
    app.diff_state.cursor_line = last;
    app.extend_visual_to_cursor();

    let place = place(&app).expect("a place");
    assert_eq!(place.kind, PlaceKind::Selection);
    assert_eq!(place.side, Some(LineSide::New));
    assert_eq!((place.start, place.end), (Some(10), Some(12)));
    let origins: Vec<&str> = place.lines.iter().map(|l| l.origin.as_str()).collect();
    assert_eq!(origins, vec![" ", "-", "+", " "]);
    assert!(place.hunk.is_some());
}

#[test]
fn a_selection_is_cut_at_200_lines() {
    let mut app = app_with_lines();
    let lines: Vec<DiffLine> = (1..=250)
        .map(|n| line(LineOrigin::Addition, &format!("line {n}"), None, Some(n)))
        .collect();
    app.diff_files[0].hunks[0].lines = lines;
    app.rebuild_annotations();
    app.diff_state.cursor_line = diff_row(&app, 0);
    app.enter_visual_mode_at_cursor();
    app.diff_state.cursor_line = diff_row(&app, 249);
    app.extend_visual_to_cursor();

    let place = place(&app).expect("a place");
    assert_eq!(place.lines.len(), MAX_PLACE_LINES);
    assert_eq!(place.more_lines, 50);
    assert_eq!((place.start, place.end), (Some(1), Some(250)));
    let hunk = place.hunk.as_ref().expect("the hunk");
    assert_eq!(hunk.text.lines().count(), 250);
    let identity = identity();
    let text = readable_text(&identity, Some(&place), "visual");
    assert!(text.contains("+line 200\n… 50 more lines\n```"), "{text}");
}

#[test]
fn a_hunk_is_cut_at_300_lines() {
    let mut app = app_with_lines();
    let lines: Vec<DiffLine> = (1..=310)
        .map(|n| line(LineOrigin::Addition, &format!("line {n}"), None, Some(n)))
        .collect();
    app.diff_files[0].hunks[0].lines = lines;
    app.rebuild_annotations();
    app.diff_state.cursor_line = diff_row(&app, 0);

    let hunk = place(&app).and_then(|p| p.hunk).expect("the hunk");
    let text: Vec<&str> = hunk.text.lines().collect();
    assert_eq!(text.len(), MAX_HUNK_LINES + 1);
    assert_eq!(text[MAX_HUNK_LINES], "… 10 more lines");
}

fn thread(line: u32) -> RemoteReviewThread {
    RemoteReviewThread {
        id: "T1".to_string(),
        path: "src/lib.rs".to_string(),
        line: Some(line),
        side: RemoteCommentSide::Right,
        is_resolved: false,
        is_outdated: false,
        comments: vec![
            RemoteReviewComment {
                id: "C1".to_string(),
                author: Some("bob".to_string()),
                body: "Why 2?".to_string(),
                created_at: None,
                in_reply_to: None,
                url: String::new(),
                is_draft: false,
            },
            RemoteReviewComment {
                id: "C2".to_string(),
                author: Some("alice".to_string()),
                body: "It is the new limit.".to_string(),
                created_at: None,
                in_reply_to: Some("C1".to_string()),
                url: String::new(),
                is_draft: false,
            },
        ],
    }
}

#[test]
fn cursor_on_a_remote_thread_row_is_the_thread_line() {
    let mut app = app_with_lines();
    app.forge_review_threads = vec![thread(11)];
    app.line_annotations = vec![AnnotatedLine::RemoteThreadLine {
        thread_idx: 0,
        comment_idx: 1,
    }];
    app.diff_state.cursor_line = 0;

    let place = place(&app).expect("a place");
    assert_eq!(place.side, Some(LineSide::New));
    assert_eq!((place.start, place.end), (Some(11), Some(11)));
    assert_eq!(place.lines[0].text, "\tlet a = 2;");
    assert!(place.hunk.is_some());
    let thread = place.thread.expect("the thread");
    assert_eq!(thread.id, "T1");
    assert_eq!(thread.author.as_deref(), Some("bob"));
    assert_eq!(thread.line, Some(11));
    assert_eq!(thread.text, "Why 2?\n\n@alice: It is the new limit.");
}

#[test]
fn cursor_on_a_local_comment_is_the_comment_line() {
    let mut app = app_with_lines();
    let mut comment = Comment::new(
        "Use a constant".to_string(),
        CommentType::None,
        Some(LineSide::Old),
    );
    comment.author = "ann".to_string();
    app.session
        .get_file_mut(&PathBuf::from("src/lib.rs"))
        .expect("file in session")
        .line_comments
        .insert(11, vec![comment]);
    app.line_annotations = vec![AnnotatedLine::LineComment {
        file_idx: 0,
        line: 11,
        side: LineSide::Old,
        comment_idx: 0,
    }];
    app.diff_state.cursor_line = 0;

    let place = place(&app).expect("a place");
    assert_eq!(place.side, Some(LineSide::Old));
    assert_eq!(place.lines[0].origin, "-");
    let comment = place.comment.expect("the comment");
    assert_eq!(comment.comment_type, None);
    assert_eq!(comment.author.as_deref(), Some("ann"));
    assert_eq!(comment.text, "Use a constant");
}

#[test]
fn cursor_on_the_file_header_is_the_file_only() {
    let mut app = app_with_lines();
    app.diff_state.cursor_line = index_of(&app, |a| matches!(a, AnnotatedLine::FileHeader { .. }));

    let place = place(&app).expect("a place");
    assert_eq!(place.file, "src/lib.rs");
    assert_eq!(place.side, None);
    assert_eq!((place.start, place.end), (None, None));
    assert!(place.lines.is_empty());
    assert_eq!(place.hunk, None);
    let text = readable_text(&identity(), Some(&place), "normal");
    assert!(
        text.ends_with("Place: src/lib.rs (file, modified)"),
        "{text}"
    );
}

#[test]
fn overview_modals_and_the_commit_selector_have_no_place() {
    let mut app = app_with_lines();
    app.line_annotations = vec![AnnotatedLine::ReviewCommentsHeader];
    app.diff_state.cursor_line = 0;
    assert_eq!(place(&app), None);

    let mut app = app_with_lines();
    app.diff_state.cursor_line = diff_row(&app, 2);
    app.input_mode = InputMode::Help;
    assert_eq!(place(&app), None);
    app.input_mode = InputMode::Normal;
    app.focused_panel = crate::app::FocusedPanel::CommitSelector;
    assert_eq!(place(&app), None);
}

fn identity() -> Identity {
    Identity {
        name: "dunlin".to_string(),
        pid: 1,
        cwd: "/home/u".to_string(),
        repo_root: "/home/u/x".to_string(),
        target: "PR gh:o/r/pr/12".to_string(),
        slug: "gh:o/r/pr/12".to_string(),
        target_detail: "(head 1a2b3c4, base 9f8e7d6)".to_string(),
    }
}

#[test]
fn readable_text_of_a_selection_with_a_thread() {
    let place = Place {
        kind: PlaceKind::Selection,
        file: "src/app.rs".to_string(),
        old_file: None,
        status: "modified".to_string(),
        side: Some(LineSide::New),
        start: Some(120),
        end: Some(121),
        lines: vec![
            PlaceLine {
                old: None,
                new: Some(120),
                origin: "+".to_string(),
                text: "    let x = 1;".to_string(),
            },
            PlaceLine {
                old: Some(119),
                new: Some(121),
                origin: " ".to_string(),
                text: "    // ``` fence".to_string(),
            },
        ],
        more_lines: 0,
        hunk: Some(PlaceHunk {
            header: "@@ -110,8 +110,12 @@ fn x".to_string(),
            text: "+    let x = 1;".to_string(),
        }),
        comment: None,
        thread: Some(PlaceThread {
            id: "T1".to_string(),
            author: Some("bob".to_string()),
            path: "src/app.rs".to_string(),
            line: Some(121),
            text: "Why?".to_string(),
        }),
        source: PlaceSource {
            kind: "pr".to_string(),
            commits: Vec::new(),
            pr: None,
        },
        checkout: Some("/home/u/x".to_string()),
        end_text: None,
    };

    let text = readable_text(&identity(), Some(&place), "visual");

    assert_eq!(
        text,
        "tuicr dunlin · /home/u/x · PR gh:o/r/pr/12 (head 1a2b3c4, base 9f8e7d6)\n\
         Place: src/app.rs:120-121 (new side, selection)\n\
         ````diff\n\
         +    let x = 1;\n\
         \u{20}    // ``` fence\n\
         ````\n\
         Hunk @@ -110,8 +110,12 @@ fn x:\n\
         ```diff\n\
         +    let x = 1;\n\
         ```\n\
         Thread by @bob on src/app.rs:121: Why?"
    );
}

#[test]
fn readable_text_without_a_place_names_the_mode() {
    let mut id = identity();
    id.repo_root = String::new();
    id.target = "unstaged changes".to_string();
    id.target_detail = String::new();
    assert_eq!(
        readable_text(&id, None, "help"),
        "tuicr dunlin · no local checkout · unstaged changes\nPlace: none (help)"
    );
}

#[test]
fn fences_are_longer_than_any_backtick_run() {
    use crate::app::code_fence;
    assert_eq!(code_fence("plain"), "```");
    assert_eq!(code_fence("a `b` c"), "```");
    assert_eq!(code_fence("````"), "`````");
}

#[test]
fn target_texts() {
    let mut app = app_with_lines();
    assert_eq!(target_text(&app), "working tree");
    app.diff_source = DiffSource::CommitRange(vec![
        "abc1234567".to_string(),
        "bcd2345678".to_string(),
        "def5678901".to_string(),
    ]);
    // The oldest commit is in the range: `A^..B`, not `A..B`.
    assert_eq!(target_text(&app), "commits abc1234^..def5678");
    app.diff_state.cursor_line = diff_row(&app, 0);
    let source = super::place(&app).expect("a place").source;
    assert_eq!(source.kind, "commits");
    // Newest first.
    assert_eq!(
        source.commits,
        vec!["def5678901", "bcd2345678", "abc1234567"]
    );
    app.diff_source = DiffSource::CommitRange(vec!["abc1234567".to_string()]);
    assert_eq!(target_text(&app), "commit abc1234");
}

#[test]
fn a_pr_without_a_local_checkout_names_no_root() {
    let mut app = app_with_lines();
    // PR mode: the root is the synthetic forge identity, and the backend
    // has no local checkout.
    app.vcs_info.root_path = PathBuf::from("forge:github.com/o/r");
    app.diff_source = pr_source("1a2b3c4d5e6f");
    assert_eq!(checkout(&app), None);
    let id = Identity::new(
        &app,
        "dunlin",
        1,
        Path::new("/home/u/elsewhere"),
        String::new(),
    );
    assert_eq!(id.repo_root, "");
    app.diff_state.cursor_line = diff_row(&app, 2);
    let place = place(&app).expect("a place");
    assert_eq!(place.checkout, None);

    let text = readable_text(&id, Some(&place), "normal");
    assert!(
        text.starts_with(
            "tuicr dunlin · no local checkout · PR gh:o/r/pr/12 (head 1a2b3c4, base 9f8e7d6)\n"
        ),
        "{text}"
    );
    assert!(!text.contains("forge:"), "{text}");
    assert!(!text.contains("/home/u/elsewhere"), "{text}");
}

fn commit(id: &str) -> crate::vcs::traits::CommitInfo {
    crate::vcs::traits::CommitInfo {
        id: id.to_string(),
        short_id: id[..7].to_string(),
        branch_name: None,
        summary: String::new(),
        body: None,
        author: String::new(),
        time: chrono::Utc::now(),
    }
}

#[test]
fn the_readable_text_names_the_selected_commits() {
    let mut app = app_with_lines();
    app.diff_source = DiffSource::CommitRange(vec![
        "abc1234567".to_string(),
        "bcd2345678".to_string(),
        "def5678901".to_string(),
    ]);
    // The selector lists the newest first.
    app.review_commits = vec![
        commit("def5678901"),
        commit("bcd2345678"),
        commit("abc1234567"),
    ];
    app.commit_selection_range = Some((0, 2));
    let text = |app: &App| {
        readable_text(
            &Identity::new(app, "dunlin", 1, Path::new("/"), String::new()),
            None,
            "normal",
        )
    };
    // The whole range: nothing more.
    assert!(
        text(&app).starts_with("tuicr dunlin · /repo · commits abc1234^..def5678\n"),
        "{}",
        text(&app)
    );
    app.commit_selection_range = Some((0, 1));
    assert!(
        text(&app).starts_with(
            "tuicr dunlin · /repo · commits abc1234^..def5678 (selected commits bcd2345^..def5678)\n"
        ),
        "{}",
        text(&app)
    );
    app.commit_selection_range = Some((2, 2));
    assert!(
        text(&app).contains("(selected commit abc1234)"),
        "{}",
        text(&app)
    );

    // A PR subset.
    app.diff_source = pr_source("1a2b3c4d5e6f");
    app.pr_commits = ["c3c3c3c3c3", "b2b2b2b2b2", "a1a1a1a1a1"]
        .iter()
        .map(|oid| crate::forge::traits::PullRequestCommit {
            oid: oid.to_string(),
            short_oid: oid[..7].to_string(),
            summary: String::new(),
            body: None,
            author: String::new(),
            timestamp: None,
        })
        .collect();
    app.commit_selection_range = Some((1, 1));
    assert!(
        text(&app)
            .contains("PR gh:o/r/pr/12 (head 1a2b3c4, base 9f8e7d6; selected commit b2b2b2b)"),
        "{}",
        text(&app)
    );
}

#[test]
fn a_long_hunk_is_sent_around_the_place() {
    let mut app = app_with_lines();
    let lines: Vec<DiffLine> = (1..=1000)
        .map(|n| line(LineOrigin::Context, &format!("line {n}"), Some(n), Some(n)))
        .collect();
    app.diff_files[0].hunks[0].lines = lines;
    app.rebuild_annotations();
    app.diff_state.cursor_line = diff_row(&app, 699);
    let hunk = place(&app).expect("a place").hunk.expect("a hunk");
    let text: Vec<&str> = hunk.text.lines().collect();
    assert_eq!(text.len(), MAX_HUNK_LINES + 2, "the window and two notes");
    assert_eq!(text[0], "… 549 earlier lines");
    assert_eq!(text[1], " line 550");
    assert!(text.contains(&" line 700"));
    assert_eq!(text[MAX_HUNK_LINES], " line 849");
    assert_eq!(text[MAX_HUNK_LINES + 1], "… 151 more lines");

    // Near the start: the first lines, as before.
    app.diff_state.cursor_line = diff_row(&app, 3);
    let hunk = place(&app).expect("a place").hunk.expect("a hunk");
    assert!(hunk.text.starts_with(" line 1\n"));
    assert!(hunk.text.ends_with("… 700 more lines"));
}
