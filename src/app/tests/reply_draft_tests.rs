//! TUI behavior of reply drafts to remote review threads: the editor, the
//! rows a draft adds inside its thread (or in the review section when the
//! thread is not shown), and the places that must agree on the row count.
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::submit_flow_tests::{make_reply_app, reply_draft};
use crate::app::{
    AnnotatedLine, App, CommentNavigatorKey, CommentNavigatorKind, DiffViewMode, InputMode,
    SummaryCommentTarget,
};
use crate::forge::remote_comments::{
    PrCommentsVisibility, RemoteCommentSide, RemoteReviewComment, RemoteReviewThread,
};
use crate::input::Action;
use crate::model::review::CommentLocation;

/// A thread on `src/lib.rs:11` (the addition line of the fixture diff) with
/// one root comment.
fn thread(id: &str, author: &str, body: &str, resolved: bool) -> RemoteReviewThread {
    RemoteReviewThread {
        id: id.to_string(),
        path: "src/lib.rs".to_string(),
        line: Some(11),
        side: RemoteCommentSide::Right,
        is_resolved: resolved,
        is_outdated: false,
        comments: vec![RemoteReviewComment {
            id: format!("{id}-root"),
            author: Some(author.to_string()),
            body: body.to_string(),
            created_at: None,
            in_reply_to: None,
            url: "https://example.com/c".to_string(),
            is_draft: false,
        }],
    }
}

/// Reply-capable PR app with thread `PRRT_1` from alice.
fn app_with_thread(mode: DiffViewMode) -> App {
    let mut app = make_reply_app(true);
    app.diff_view_mode = mode;
    app.forge_review_threads = vec![thread("PRRT_1", "alice", "root remark", false)];
    app.rebuild_annotations();
    app
}

fn both_modes() -> [DiffViewMode; 2] {
    [DiffViewMode::Unified, DiffViewMode::SideBySide]
}

/// Draw the whole UI on a tall terminal so nothing scrolls, and return the
/// text of each terminal row.
fn render_rows(app: &mut App) -> Vec<String> {
    let backend = TestBackend::new(140, 80);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal
        .draw(|frame| crate::ui::render(frame, app))
        .expect("draw");
    let buffer = terminal.backend().buffer().clone();
    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
        })
        .collect()
}

fn row_with(rows: &[String], needle: &str) -> usize {
    rows.iter()
        .position(|row| row.contains(needle))
        .unwrap_or_else(|| panic!("no row contains {needle:?} in:\n{}", rows.join("\n")))
}

fn cursor_on_first(app: &mut App, pick: impl Fn(&AnnotatedLine) -> bool) {
    app.diff_state.cursor_line = app
        .line_annotations
        .iter()
        .position(pick)
        .expect("annotation present");
}

fn on_thread_row(a: &AnnotatedLine) -> bool {
    matches!(a, AnnotatedLine::RemoteThreadLine { .. })
}

fn on_draft_row(a: &AnnotatedLine) -> bool {
    matches!(a, AnnotatedLine::ReplyDraft { .. })
}

/// Save a reply written through the editor, the way the keys do.
fn write_reply(app: &mut App, text: &str) {
    cursor_on_first(app, on_thread_row);
    assert!(app.reply_to_thread_at_cursor(false));
    app.comment_buffer = text.to_string();
    app.save_comment();
}

#[test]
fn should_open_reply_editor_on_remote_thread_row() {
    // given the cursor on a row of a remote thread, on a forge that replies
    for mode in both_modes() {
        let mut app = app_with_thread(mode);
        cursor_on_first(&mut app, on_thread_row);
        // when `c` is pressed
        crate::handler::handle_diff_action(&mut app, Action::AddLineComment);
        // then the editor targets that thread and no other box claims it
        assert_eq!(app.input_mode, InputMode::Comment, "{mode:?}");
        let target = app.comment_reply_to.clone().expect("reply target");
        assert_eq!(target.thread_id, "PRRT_1");
        assert_eq!(target.root_comment_id.as_deref(), Some("PRRT_1-root"));
        assert_eq!(target.root_author.as_deref(), Some("alice"));
        assert_eq!(target.path.as_deref(), Some("src/lib.rs"));
        assert_eq!(target.line, Some(11));
        assert!(app.comment_line.is_none());
        assert!(!app.comment_is_file_level);
        assert!(!app.comment_is_review_level);
        assert!(app.editing_comment_id.is_none());

        // and saving stores a reply, not a line comment, without a commit id
        app.comment_buffer = "agreed".to_string();
        app.save_comment();
        assert_eq!(app.input_mode, InputMode::Normal);
        assert!(app.comment_reply_to.is_none());
        assert_eq!(app.session.reply_comments.len(), 1);
        let reply = &app.session.reply_comments[0];
        assert_eq!(reply.content, "agreed");
        assert_eq!(reply.commit_id, None);
        assert_eq!(
            reply.reply_to.as_deref().map(|t| t.thread_id.as_str()),
            Some("PRRT_1")
        );
        assert!(
            app.session
                .files
                .values()
                .all(|review| review.line_comments.is_empty() && review.file_comments.is_empty()),
            "a reply must not become a new inline comment"
        );
        assert!(
            app.line_annotations
                .iter()
                .any(|a| matches!(a, AnnotatedLine::ReplyDraft { .. }))
        );
    }
}

#[test]
fn should_keep_c_on_a_diff_line_as_a_new_line_comment() {
    // given the cursor on a diff line of a PR with a thread
    let mut app = app_with_thread(DiffViewMode::Unified);
    cursor_on_first(&mut app, |a| {
        matches!(
            a,
            AnnotatedLine::DiffLine {
                new_lineno: Some(11),
                ..
            }
        )
    });
    // when
    crate::handler::handle_diff_action(&mut app, Action::AddLineComment);
    // then it is a normal line comment
    assert_eq!(app.input_mode, InputMode::Comment);
    assert!(app.comment_reply_to.is_none());
    assert!(app.comment_line.is_some());
}

#[test]
fn should_open_suggestion_reply_on_remote_thread_row() {
    // given the cursor on a thread row
    let mut app = app_with_thread(DiffViewMode::Unified);
    cursor_on_first(&mut app, on_thread_row);
    // when `s` is pressed
    crate::handler::handle_diff_action(&mut app, Action::AddSuggestion);
    // then the reply starts as a suggestion fence for the thread's line
    assert_eq!(app.input_mode, InputMode::Comment);
    assert!(app.comment_reply_to.is_some());
    assert_eq!(app.comment_buffer, "```suggestion\nb\n```");
}

#[test]
fn should_show_unsupported_message_for_reply_on_unsupported_forge() {
    // given a forge that cannot reply
    let mut app = make_reply_app(false);
    app.forge_review_threads = vec![thread("PRRT_1", "alice", "root remark", false)];
    app.rebuild_annotations();
    cursor_on_first(&mut app, on_thread_row);
    // when `c` is pressed on the thread
    crate::handler::handle_diff_action(&mut app, Action::AddLineComment);
    // then no editor opens and the user is told why
    assert_eq!(app.input_mode, InputMode::Normal);
    assert!(app.comment_reply_to.is_none());
    let message = app.message.as_ref().expect("message").content.clone();
    assert!(
        message.contains("replies to threads are not supported yet"),
        "{message}"
    );
}

#[test]
fn should_note_that_a_reply_to_a_resolved_thread_stays_resolved() {
    // given a resolved thread shown under `:comments all`
    let mut app = app_with_thread(DiffViewMode::Unified);
    app.forge_review_threads = vec![thread("PRRT_1", "alice", "root remark", true)];
    app.session.remote_comments_visibility = PrCommentsVisibility::All;
    app.rebuild_annotations();
    cursor_on_first(&mut app, on_thread_row);
    // when
    assert!(app.reply_to_thread_at_cursor(false));
    // then
    let message = app.message.as_ref().expect("message").content.clone();
    assert!(message.contains("stays resolved"), "{message}");
}

#[test]
fn should_render_reply_draft_inside_thread_before_footer() {
    for mode in both_modes() {
        // given a thread with a saved reply
        let mut app = app_with_thread(mode);
        write_reply(&mut app, "my reply text");
        // the first draw sets the viewport width the annotations depend on
        let rows = render_rows(&mut app);
        // then the annotations put the draft rows between the thread's rows
        // and its footer row
        let mut kinds: Vec<&str> = app
            .line_annotations
            .iter()
            .filter_map(|a| match a {
                AnnotatedLine::RemoteThreadLine { .. } => Some("thread"),
                AnnotatedLine::ReplyDraft { .. } => Some("draft"),
                _ => None,
            })
            .collect();
        kinds.dedup();
        assert_eq!(kinds, vec!["thread", "draft", "thread"], "{mode:?}");
        // and the rendered rows follow the same order
        let remote = row_with(&rows, "root remark");
        let header = row_with(&rows, "↳ [");
        let body = row_with(&rows, "my reply text");
        let footer = rows
            .iter()
            .enumerate()
            .skip(body)
            .find(|(_, row)| row.contains('╰'))
            .map(|(idx, _)| idx)
            .expect("thread footer after the draft");
        assert!(
            remote < header && header < body && body < footer,
            "{mode:?}"
        );
        assert!(rows[header].contains("(draft)"), "{}", rows[header]);
        assert_eq!(footer, body + 1, "the footer closes the draft box");
    }
}

#[test]
fn should_show_thread_with_draft_when_filter_hides_resolved() {
    for mode in both_modes() {
        // given a resolved thread, hidden by the default `:comments unresolved`
        let mut app = app_with_thread(mode);
        app.forge_review_threads = vec![thread("PRRT_1", "alice", "root remark", true)];
        app.rebuild_annotations();
        assert!(
            !render_rows(&mut app)
                .iter()
                .any(|row| row.contains("root remark")),
            "{mode:?}: resolved thread leaked"
        );
        // when a reply draft to it exists
        app.session
            .reply_comments
            .push(reply_draft("PRRT_1", "still here"));
        app.rebuild_annotations();
        // then the thread is shown (muted) together with the draft
        let rows = render_rows(&mut app);
        assert!(
            rows.iter().any(|row| row.contains("root remark")),
            "{mode:?}"
        );
        assert!(
            rows.iter().any(|row| row.contains("still here")),
            "{mode:?}"
        );
        // and `:comments hide` still shows it
        app.session.remote_comments_visibility = PrCommentsVisibility::Hide;
        app.rebuild_annotations();
        let rows = render_rows(&mut app);
        assert!(
            rows.iter().any(|row| row.contains("still here")),
            "{mode:?}"
        );
        // and deleting the draft hides the thread again
        app.session.reply_comments.clear();
        app.rebuild_annotations();
        assert!(
            !render_rows(&mut app)
                .iter()
                .any(|row| row.contains("root remark")),
            "{mode:?}"
        );
    }
}

#[test]
fn should_count_thread_with_draft_on_collapsed_file_header() {
    // given a resolved thread, hidden by `:comments unresolved`, on a
    // collapsed file
    let mut app = app_with_thread(DiffViewMode::Unified);
    app.forge_review_threads = vec![thread("PRRT_1", "alice", "root remark", true)];
    app.diff_state.current_file_idx = 0;
    app.diff_state.cursor_line = app.calculate_file_scroll_offset(0);
    assert!(app.toggle_file_collapse());
    assert_eq!(app.collapsed_file_comment_count(0), 0);
    // when a reply draft to it exists, the thread renders once expanded
    app.session
        .reply_comments
        .push(reply_draft("PRRT_1", "still here"));
    app.rebuild_annotations();
    // then the collapsed header counts it, also under `:comments hide`
    assert_eq!(app.collapsed_file_comment_count(0), 1);
    app.session.remote_comments_visibility = PrCommentsVisibility::Hide;
    app.rebuild_annotations();
    assert_eq!(app.collapsed_file_comment_count(0), 1);
}

#[test]
fn should_render_orphan_reply_in_review_section() {
    for mode in both_modes() {
        // given a draft to a thread that is not loaded
        let mut app = app_with_thread(mode);
        app.forge_review_threads.clear();
        app.session
            .reply_comments
            .push(reply_draft("PRRT_gone", "orphan body"));
        app.rebuild_annotations();
        assert_eq!(app.orphan_reply_indices, vec![0], "{mode:?}");
        // then it is a standalone box before the first file
        let first_draft = app
            .line_annotations
            .iter()
            .position(on_draft_row)
            .expect("draft rows");
        let first_file = app
            .line_annotations
            .iter()
            .position(|a| matches!(a, AnnotatedLine::FileHeader { .. }))
            .expect("file header");
        assert!(first_draft < first_file, "{mode:?}");
        let rows = render_rows(&mut app);
        let header = row_with(&rows, "thread not shown");
        assert!(rows[header].contains("reply to @alice on src/lib.rs:L11"));
        assert!(row_with(&rows, "orphan body") > header);
        // and the review-comments header appears for it
        assert!(
            app.line_annotations
                .iter()
                .any(|a| matches!(a, AnnotatedLine::ReviewCommentsHeader)),
            "{mode:?}"
        );
    }
}

#[test]
fn should_keep_draft_in_thread_shown_under_the_file_header() {
    for mode in both_modes() {
        // given a thread on a line that no hunk shows: it renders under the
        // file header (`remote_threads_outside_hunks`)
        let mut app = app_with_thread(mode);
        app.forge_review_threads[0].line = Some(500);
        app.session
            .reply_comments
            .push(reply_draft("PRRT_1", "far away"));
        // when
        app.rebuild_annotations();
        // then the draft stays in that thread, also in the render
        assert!(app.orphan_reply_indices.is_empty(), "{mode:?}");
        assert!(
            app.reply_drafts_by_thread.contains_key("PRRT_1"),
            "{mode:?}"
        );
        assert_eq!(app.total_lines(), app.line_annotations.len(), "{mode:?}");
        let rows = render_rows(&mut app);
        assert!(
            !rows.iter().any(|row| row.contains("thread not shown")),
            "{mode:?}"
        );
        assert!(rows.iter().any(|row| row.contains("far away")), "{mode:?}");
    }
}

#[test]
fn should_keep_old_side_context_thread_draft_in_thread_in_both_views() {
    for mode in both_modes() {
        // given an old-side thread on a context line, which both views anchor
        let mut app = app_with_thread(mode);
        app.forge_review_threads[0].line = Some(10);
        app.forge_review_threads[0].side = RemoteCommentSide::Left;
        app.session
            .reply_comments
            .push(reply_draft("PRRT_1", "left side"));
        // when/then the draft is shown in the thread
        app.rebuild_annotations();
        assert!(app.orphan_reply_indices.is_empty(), "{mode:?}");
        assert_eq!(app.total_lines(), app.line_annotations.len(), "{mode:?}");
    }
}

#[test]
fn should_edit_and_delete_reply_draft() {
    for mode in both_modes() {
        // given a saved reply
        let mut app = app_with_thread(mode);
        write_reply(&mut app, "first draft");
        // when `i` on the draft row
        cursor_on_first(&mut app, on_draft_row);
        assert!(app.enter_edit_mode(true), "{mode:?}");
        // then the editor holds the draft
        assert_eq!(app.input_mode, InputMode::Comment);
        assert_eq!(app.comment_buffer, "first draft");
        let draft_id = app.session.reply_comments[0].id.clone();
        assert_eq!(app.editing_comment_id.as_deref(), Some(draft_id.as_str()));
        assert!(app.comment_reply_to.is_some());
        // and the edit is rendered in place, inside the thread
        let rows = render_rows(&mut app);
        let edit = row_with(&rows, "Edit");
        assert!(row_with(&rows, "root remark") < edit, "{mode:?}");
        // when saved
        app.comment_buffer = "second draft".to_string();
        app.save_comment();
        // then the draft is updated, not duplicated
        assert_eq!(app.session.reply_comments.len(), 1);
        assert_eq!(app.session.reply_comments[0].content, "second draft");
        assert_eq!(app.session.reply_comments[0].id, draft_id);

        // when `dd` on the draft row
        cursor_on_first(&mut app, on_draft_row);
        assert!(app.delete_comment_at_cursor());
        // then it is gone and so are its rows
        assert!(app.session.reply_comments.is_empty());
        assert!(!app.line_annotations.iter().any(on_draft_row));
    }
}

#[test]
fn should_refuse_to_edit_or_delete_a_submitted_reply() {
    // given a reply that was already submitted
    let mut app = app_with_thread(DiffViewMode::Unified);
    let mut draft = reply_draft("PRRT_1", "posted");
    draft.lifecycle_state = crate::model::comment::CommentLifecycleState::Submitted;
    app.session.reply_comments.push(draft);
    app.rebuild_annotations();
    cursor_on_first(&mut app, on_draft_row);
    // then the cursor reports a locked comment
    assert!(app.cursor_on_locked_comment());
    assert_eq!(
        app.comment_content_at_cursor().as_deref(),
        Some("posted"),
        "Y still yanks it"
    );
}

#[test]
fn should_keep_annotation_and_render_heights_equal_with_reply() {
    for mode in both_modes() {
        // given a thread with a draft, an orphan draft, and a multi-line body
        let mut app = app_with_thread(mode);
        app.session
            .reply_comments
            .push(reply_draft("PRRT_1", "one\ntwo\n\nfour"));
        app.session
            .reply_comments
            .push(reply_draft("PRRT_gone", "orphan\nbody"));
        app.set_diff_wrap(false);
        app.rebuild_annotations();

        // then height math, annotations and the renderer agree
        render_rows(&mut app);
        assert_eq!(app.line_annotations.len(), app.total_lines(), "{mode:?}");
        assert_eq!(
            app.diff_row_to_annotation.len(),
            app.line_annotations.len(),
            "{mode:?}: rendered rows vs annotations"
        );

        // when a draft is being edited, the box replaces its rows
        cursor_on_first(&mut app, on_draft_row);
        assert!(app.enter_edit_mode(true));
        app.comment_buffer = "a\nb\nc\nd\ne\nf".to_string();
        render_rows(&mut app);
        let (_, box_len, replaced) = app
            .comment_input_annotation_offset
            .expect("input box offset");
        assert_eq!(
            app.diff_row_to_annotation.len(),
            app.line_annotations.len() + box_len - replaced,
            "{mode:?}: editing a thread draft"
        );
        assert!(replaced > 0);
        app.exit_comment_mode();

        // when the orphan draft is being edited
        let orphan_row = app
            .line_annotations
            .iter()
            .position(|a| matches!(a, AnnotatedLine::ReplyDraft { reply_idx: 1 }))
            .expect("orphan rows");
        app.diff_state.cursor_line = orphan_row;
        assert!(app.enter_edit_mode(true));
        app.comment_buffer = "x\ny\nz".to_string();
        render_rows(&mut app);
        let (_, box_len, replaced) = app
            .comment_input_annotation_offset
            .expect("input box offset");
        assert_eq!(
            app.diff_row_to_annotation.len(),
            app.line_annotations.len() + box_len - replaced,
            "{mode:?}: editing an orphan draft"
        );
        app.exit_comment_mode();

        // when a new reply is typed, the box is added inside the thread
        cursor_on_first(&mut app, on_thread_row);
        assert!(app.reply_to_thread_at_cursor(false));
        app.comment_buffer = "new\nreply".to_string();
        render_rows(&mut app);
        let (box_start, box_len, replaced) = app
            .comment_input_annotation_offset
            .expect("input box offset");
        assert_eq!(replaced, 0);
        assert_eq!(
            app.diff_row_to_annotation.len(),
            app.line_annotations.len() + box_len,
            "{mode:?}: new reply box"
        );
        // and the box sits after the thread's draft rows, before its footer
        let rows = render_rows(&mut app);
        let footer = rows
            .iter()
            .enumerate()
            .skip(row_with(&rows, "Add"))
            .find(|(_, row)| row.contains('╰'))
            .map(|(idx, _)| idx)
            .expect("footer");
        assert!(box_start < footer);
    }
}

#[test]
fn should_keep_annotation_and_render_heights_equal_with_wrapped_reply() {
    for mode in both_modes() {
        // given wrapping on and a narrow terminal, where long bodies wrap
        let mut app = app_with_thread(mode);
        app.set_diff_wrap(true);
        app.forge_review_threads[0].comments[0].body = "root words ".repeat(30);
        app.session
            .reply_comments
            .push(reply_draft("PRRT_1", &"draft words ".repeat(20)));
        app.session
            .reply_comments
            .push(reply_draft("PRRT_gone", &"orphan words ".repeat(20)));
        app.rebuild_annotations();
        // when rendered at 50 columns
        let backend = TestBackend::new(50, 200);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| crate::ui::render(frame, &mut app))
            .expect("draw");
        // then every annotation's computed height equals what was drawn
        let mut observed: Vec<(usize, usize)> = Vec::new();
        for &ann in &app.diff_row_to_annotation {
            match observed.last_mut() {
                Some(group) if group.0 == ann => group.1 += 1,
                _ => observed.push((ann, 1)),
            }
        }
        observed.pop();
        assert!(!observed.is_empty());
        for (idx, rows) in observed {
            assert_eq!(
                crate::ui::row_height::annotation_row_height(&app, idx),
                rows,
                "{mode:?}: annotation {idx} {:?}",
                app.line_annotations.get(idx)
            );
        }
    }
}

#[test]
fn should_list_reply_in_summary_and_jump_to_it() {
    for mode in both_modes() {
        // given a draft inside a shown thread
        let mut app = app_with_thread(mode);
        write_reply(&mut app, "summary reply");
        let comment_id = app.session.reply_comments[0].id.clone();
        // when the summary entry is opened
        assert!(app.jump_to_summary_comment(SummaryCommentTarget::Reply {
            comment_id: comment_id.clone()
        }));
        // then the cursor lands on the draft
        assert!(
            matches!(
                app.line_annotations.get(app.diff_state.cursor_line),
                Some(AnnotatedLine::ReplyDraft { reply_idx: 0 })
            ),
            "{mode:?}"
        );
        // and a draft that no longer exists warns instead
        assert!(!app.jump_to_summary_comment(SummaryCommentTarget::Reply {
            comment_id: "missing".to_string()
        }));
    }
}

#[test]
fn should_keep_reply_attached_after_thread_refetch_reorders_threads() {
    for mode in both_modes() {
        // given two threads on different lines and a draft to the second
        let mut app = app_with_thread(mode);
        let mut other = thread("PRRT_2", "bob", "other remark", false);
        other.line = Some(10);
        other.side = RemoteCommentSide::Right;
        app.forge_review_threads = vec![
            thread("PRRT_1", "alice", "root remark", false),
            other.clone(),
        ];
        app.session
            .reply_comments
            .push(reply_draft("PRRT_2", "for bob"));
        app.rebuild_annotations();
        let owner_of_draft = |app: &App| {
            let draft = app
                .line_annotations
                .iter()
                .position(on_draft_row)
                .expect("draft rows");
            match app.line_annotations[draft - 1] {
                AnnotatedLine::RemoteThreadLine { thread_idx, .. } => {
                    app.forge_review_threads[thread_idx].id.clone()
                }
                ref other => panic!("row before the draft is {other:?}"),
            }
        };
        assert_eq!(owner_of_draft(&app), "PRRT_2");
        // when a refetch returns the threads in another order
        app.forge_review_threads.reverse();
        app.rebuild_annotations();
        // then the draft still follows its own thread
        assert_eq!(owner_of_draft(&app), "PRRT_2", "{mode:?}");
        assert!(app.orphan_reply_indices.is_empty());
    }
}

#[test]
fn should_mark_thread_with_draft_in_navigator_and_list_orphan_separately() {
    // given a thread with a draft and an orphan draft
    let mut app = app_with_thread(DiffViewMode::Unified);
    app.session
        .reply_comments
        .push(reply_draft("PRRT_1", "in thread"));
    app.session
        .reply_comments
        .push(reply_draft("PRRT_gone", "alone"));
    app.rebuild_annotations();
    // when
    let items = app.build_comment_navigator_items();
    // then the thread stays one item and carries the draft marker
    let remote: Vec<_> = items
        .iter()
        .filter(|item| matches!(item.key, CommentNavigatorKey::Remote { .. }))
        .collect();
    assert_eq!(remote.len(), 1);
    assert_eq!(
        remote[0].kind,
        CommentNavigatorKind::Remote {
            muted: false,
            has_draft: true
        }
    );
    // and the orphan is its own local item
    let orphans: Vec<_> = items
        .iter()
        .filter(|item| matches!(item.key, CommentNavigatorKey::Reply { reply_idx: 1 }))
        .collect();
    assert_eq!(orphans.len(), 1);
    assert!(matches!(orphans[0].kind, CommentNavigatorKind::Local(_)));
}

#[test]
fn should_find_reply_location_at_cursor_by_absolute_index() {
    // given two drafts to one thread
    let mut app = app_with_thread(DiffViewMode::Unified);
    app.session
        .reply_comments
        .push(reply_draft("PRRT_1", "one"));
    app.session
        .reply_comments
        .push(reply_draft("PRRT_1", "two"));
    app.rebuild_annotations();
    // when the cursor is on the second draft
    app.diff_state.cursor_line = app
        .line_annotations
        .iter()
        .position(|a| matches!(a, AnnotatedLine::ReplyDraft { reply_idx: 1 }))
        .expect("second draft");
    // then edit/yank resolve it
    assert_eq!(app.comment_content_at_cursor().as_deref(), Some("two"));
    assert!(app.thread_idx_at_cursor().is_some());
    let _ = CommentLocation::Reply { index: 1 };
}
