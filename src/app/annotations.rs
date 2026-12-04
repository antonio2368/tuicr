use super::*;

/// The expanded context lines of the gaps (`App::expanded_top` / `_bottom`).
type ExpandedLines = HashMap<GapId, Vec<DiffLine>>;

impl App {
    /// Ensure the file line count cache is populated for a given file.
    pub(in crate::app) fn ensure_file_line_count_cached(&mut self, file_idx: usize) {
        if !self.eof_gap_enabled() || self.file_line_count_cache.contains_key(&file_idx) {
            return;
        }
        if let Some(file) = self.diff_files.get(file_idx) {
            let old_path = file.old_path.clone();
            let new_path = file.new_path.clone();
            let status = file.status;

            let count = if let (DiffSource::PullRequest(pr), Some(backend)) =
                (&self.diff_source, self.forge_backend.as_ref())
            {
                let provider =
                    ForgeContextProvider::for_pr(backend.as_ref(), &pr.key, pr.base_sha.clone());
                provider
                    .file_line_count(old_path.as_ref(), new_path.as_ref(), status)
                    .ok()
            } else {
                let path = new_path.or(old_path).unwrap_or_default();
                let ref_commit = self.ref_commit().map(|s| s.to_string());
                self.vcs
                    .file_line_count(&path, status, ref_commit.as_deref())
                    .ok()
            };

            if let Some(c) = count {
                self.file_line_count_cache.insert(file_idx, c);
            }
        }
    }

    /// Populate the file line count cache for all eligible files.
    /// Only enabled for diff sources where the worktree/index is the correct snapshot.
    pub(in crate::app) fn populate_file_line_count_cache(&mut self) {
        self.file_line_count_cache.clear();
        if !self.eof_gap_enabled() {
            return;
        }
        let eligible: Vec<usize> = (0..self.diff_files.len())
            .filter(|&file_idx| {
                let file = &self.diff_files[file_idx];
                // A commit message is synthetic: no revision holds a file by
                // its name, so counting its lines would only cost the forge a
                // request in PR mode.
                !file.is_commit_message
                    && !file.hunks.is_empty()
                    && file.status != FileStatus::Deleted
            })
            .collect();
        if let (DiffSource::PullRequest(pr), Some(backend)) =
            (&self.diff_source, self.forge_backend.as_ref())
        {
            // One batched read: a PR can touch hundreds of files, and reading
            // them one at a time held up the first frame.
            let provider =
                ForgeContextProvider::for_pr(backend.as_ref(), &pr.key, pr.base_sha.clone());
            let files: Vec<_> = eligible
                .iter()
                .map(|&file_idx| {
                    let file = &self.diff_files[file_idx];
                    (file.old_path.as_ref(), file.new_path.as_ref(), file.status)
                })
                .collect();
            let counts = provider.file_line_counts(&files);
            for (file_idx, count) in eligible.into_iter().zip(counts) {
                if let Some(count) = count {
                    self.file_line_count_cache.insert(file_idx, count);
                }
            }
        } else {
            for file_idx in eligible {
                self.ensure_file_line_count_cached(file_idx);
            }
        }
    }

    /// Rebuild the line annotations cache. Call this when:
    /// - Diff files change (load/reload)
    /// - Expansion state changes (expand/collapse gap)
    /// - Comments are added/removed
    /// - Diff view mode changes
    pub fn rebuild_annotations(&mut self) {
        if self.file_line_count_cache.is_empty() {
            self.populate_file_line_count_cache();
        }
        // Which files are code-generated has to be known before the walk
        // below decides whose body to emit. Detection is hooked here rather
        // than at each of the fifteen `self.diff_files = ...` assignments
        // because every one of them rebuilds annotations afterwards, and a
        // missed call site would desynchronize the annotations from the
        // render. Repeat calls over an unchanged file set do no work.
        self.detect_generated_files();

        self.line_annotations.clear();
        self.colored_hunks.clear();

        // Join reply drafts to the threads that show them before anything
        // asks whether a thread is visible: a thread with a draft is always
        // shown (see `thread_render_decision`).
        self.refresh_reply_draft_index();
        let reply_rows = self.reply_draft_rows_by_thread();

        // Pre-index remote threads by (path, line, side) for quick lookup
        // during the file/hunk walk. Threads whose visibility is
        // suppressed don't appear in this map at all, so no annotations
        // are emitted for them.
        let remote_index = self.build_remote_thread_index();
        // The inline boxes of the answers from pi (this fork), with their
        // rows at the current width.
        let answer_index = self.agent_answer_index(None);
        self.note_answer_layout(&answer_index);
        // Commit-selection filter: comments scoped to a commit outside the
        // current inline selection are hidden. `None` => no selector, show all.
        let commit_set = self.selected_commit_set();

        let pr_line_count = crate::ui::pr_info_panel::pr_info_render_height(self);
        for line_idx in 0..pr_line_count {
            self.line_annotations
                .push(AnnotatedLine::PrInfoLine { line_idx });
        }

        // The review-comments header is omitted in single-file view and
        // until the section has content (see the matching guard in
        // `src/ui/diff_unified.rs`), so the annotation list mirrors the
        // render.
        if self.show_review_comments_header() {
            self.line_annotations
                .push(AnnotatedLine::ReviewCommentsHeader);
        }
        for (summary_idx, summary) in self.forge_review_summaries.iter().enumerate() {
            let summary_lines = crate::ui::comment_panel::remote_summary_display_lines(
                &self.theme,
                summary,
                self.diff_state.viewport_width.saturating_sub(1),
                self.render_markdown,
            );
            for _ in 0..summary_lines {
                self.line_annotations
                    .push(AnnotatedLine::RemoteReviewSummaryLine { summary_idx });
            }
        }
        for (comment_idx, comment) in self.session.review_comments.iter().enumerate() {
            let comment_lines = self.comment_display_lines(comment, self.diff_state.viewport_width);
            for _ in 0..comment_lines {
                self.line_annotations
                    .push(AnnotatedLine::ReviewComment { comment_idx });
            }
        }

        // Reply drafts whose thread is not shown get a standalone box here.
        for &reply_idx in &self.orphan_reply_indices {
            let Some(comment) = self.session.reply_comments.get(reply_idx) else {
                continue;
            };
            let rows = self.comment_display_lines(comment, self.diff_state.viewport_width);
            for _ in 0..rows {
                self.line_annotations
                    .push(AnnotatedLine::ReplyDraft { reply_idx });
            }
        }

        // Emit annotation entries for remote review-level threads (line: None).
        for (thread_idx, thread) in self.forge_review_threads.iter().enumerate() {
            if thread.line.is_some() {
                continue;
            }
            if self.thread_render_decision(thread).is_none() {
                continue;
            }
            Self::push_remote_thread_annotations(
                &mut self.line_annotations,
                thread_idx,
                thread,
                reply_rows.get(&thread.id).map_or(&[][..], Vec::as_slice),
                &self.theme,
                self.diff_state.viewport_width.saturating_sub(1),
                self.render_markdown,
            );
        }

        if let Some(info) = &self.pr_info
            && !info.issue_comments.is_empty()
        {
            if !self.is_single_file_view {
                self.line_annotations
                    .push(AnnotatedLine::IssueCommentsHeader);
            }
            for (comment_idx, comment) in info.issue_comments.iter().enumerate() {
                let comment_lines = crate::ui::pr_info_panel::issue_comment_display_lines(
                    comment,
                    self.diff_state.viewport_width,
                    &self.theme,
                    self.render_markdown,
                );
                for _ in 0..comment_lines {
                    self.line_annotations
                        .push(AnnotatedLine::IssueComment { comment_idx });
                }
            }
        }

        for (file_idx, file) in self.diff_files.iter().enumerate() {
            // Single-file view renders only the currently focused file,
            // so the annotation stream must skip every other file or
            // click handling lands on lines that aren't visible.
            if self.is_single_file_view && file_idx != self.diff_state.current_file_idx {
                continue;
            }
            // Hidden by an include/exclude filter: emit no annotations, the
            // same way the renderers emit no lines.
            if !self.file_passes_filter(file) {
                continue;
            }
            let path = file.display_path();
            let file_answers = answer_index.file(path);

            // File header (only when shown — same gate as the renderer).
            if !self.is_single_file_view {
                self.line_annotations
                    .push(AnnotatedLine::FileHeader { file_idx });
            }

            // Reviewed and generated files normally collapse to their header in
            // continuous view, and `Space` can collapse or expand any file. A
            // summary jump, `--line`, or a new comment reveals its target file
            // without clearing the persisted marker. Single-file view also
            // shows reviewed file bodies, under a banner that needs a matching
            // annotation row.
            if self.should_collapse_file(file_idx) {
                continue;
            }
            if self.session.is_file_reviewed(path) && self.is_single_file_view {
                self.line_annotations
                    .push(AnnotatedLine::ReviewedBanner { file_idx });
            }

            // File comments
            if let Some(review) = self.session.files.get(path) {
                for (comment_idx, comment) in review.file_comments.iter().enumerate() {
                    if !Self::comment_visible_with(comment, commit_set.as_ref()) {
                        continue;
                    }
                    let comment_lines =
                        self.comment_display_lines(comment, self.diff_state.viewport_width);
                    for _ in 0..comment_lines {
                        self.line_annotations.push(AnnotatedLine::FileComment {
                            file_idx,
                            comment_idx,
                        });
                    }
                }
            }

            // Remote threads anchored on a line that has no row in any hunk
            // (e.g. a Gerrit comment on an unchanged line far from a change)
            // would otherwise never render. Show them under the file header.
            for thread_idx in self.remote_threads_outside_hunks(file) {
                let thread = &self.forge_review_threads[thread_idx];
                Self::push_remote_thread_annotations(
                    &mut self.line_annotations,
                    thread_idx,
                    thread,
                    reply_rows.get(&thread.id).map_or(&[][..], Vec::as_slice),
                    &self.theme,
                    self.diff_state.viewport_width.saturating_sub(1),
                    self.render_markdown,
                );
            }

            // Answers from pi about the file as a whole, after the file
            // comments and the threads outside hunks.
            if let Some(answers) = file_answers {
                crate::agent::answer_box::push_answer_annotations(
                    &mut self.line_annotations,
                    file_idx,
                    answers.file_only(),
                );
            }

            if file.is_binary || file.hunks.is_empty() {
                self.line_annotations
                    .push(AnnotatedLine::BinaryOrEmpty { file_idx });
            } else {
                // Get line comments for this file
                let line_comments = self
                    .session
                    .files
                    .get(path)
                    .map(|r| &r.line_comments)
                    .cloned()
                    .unwrap_or_default();

                for (hunk_idx, hunk) in file.hunks.iter().enumerate() {
                    // Calculate gap before this hunk
                    let prev_hunk = if hunk_idx > 0 {
                        file.hunks.get(hunk_idx - 1)
                    } else {
                        None
                    };
                    let gap = calculate_gap(
                        prev_hunk.map(|h| (&h.new_start, &h.new_count)),
                        hunk.new_start,
                    );

                    let gap_id = GapId { file_idx, hunk_idx };

                    if gap > 0 && self.should_render_gap_before_hunk(file_idx, hunk_idx) {
                        let top_len = self.expanded_top.get(&gap_id).map_or(0, |v| v.len());
                        let bot_len = self.expanded_bottom.get(&gap_id).map_or(0, |v| v.len());
                        let remaining = (gap as usize).saturating_sub(top_len + bot_len);
                        let is_top_of_file = hunk_idx == 0;

                        // Sequential line_idx counter across top + bottom
                        let mut ctx_idx = 0;

                        // --- Top expanded lines (↓ direction) ---
                        for _ in 0..top_len {
                            self.line_annotations.push(AnnotatedLine::ExpandedContext {
                                gap_id: gap_id.clone(),
                                line_idx: ctx_idx,
                            });
                            Self::push_expanded_answers(
                                &mut self.line_annotations,
                                (&self.expanded_top, &self.expanded_bottom),
                                file_answers,
                                &gap_id,
                                ctx_idx,
                            );
                            ctx_idx += 1;
                        }

                        // --- Expanders / hidden lines ---
                        if remaining > 0 {
                            if is_top_of_file {
                                // Top-of-file: HiddenLines (if > batch) + ↑
                                if remaining > GAP_EXPAND_BATCH {
                                    self.line_annotations.push(AnnotatedLine::HiddenLines {
                                        gap_id: gap_id.clone(),
                                        count: remaining,
                                    });
                                }
                                self.line_annotations.push(AnnotatedLine::Expander {
                                    gap_id: gap_id.clone(),
                                    direction: ExpandDirection::Up,
                                });
                            } else if remaining >= GAP_EXPAND_BATCH {
                                // Between-hunk, large: ↓ + HiddenLines + ↑
                                self.line_annotations.push(AnnotatedLine::Expander {
                                    gap_id: gap_id.clone(),
                                    direction: ExpandDirection::Down,
                                });
                                self.line_annotations.push(AnnotatedLine::HiddenLines {
                                    gap_id: gap_id.clone(),
                                    count: remaining,
                                });
                                self.line_annotations.push(AnnotatedLine::Expander {
                                    gap_id: gap_id.clone(),
                                    direction: ExpandDirection::Up,
                                });
                            } else {
                                // Between-hunk, small: merged ↕
                                self.line_annotations.push(AnnotatedLine::Expander {
                                    gap_id: gap_id.clone(),
                                    direction: ExpandDirection::Both,
                                });
                            }
                        }

                        // --- Bottom expanded lines (↑ direction) ---
                        for _ in 0..bot_len {
                            self.line_annotations.push(AnnotatedLine::ExpandedContext {
                                gap_id: gap_id.clone(),
                                line_idx: ctx_idx,
                            });
                            Self::push_expanded_answers(
                                &mut self.line_annotations,
                                (&self.expanded_top, &self.expanded_bottom),
                                file_answers,
                                &gap_id,
                                ctx_idx,
                            );
                            ctx_idx += 1;
                        }
                    }

                    // Hunk header
                    self.line_annotations
                        .push(AnnotatedLine::HunkHeader { file_idx, hunk_idx });
                    if self.should_collapse_hunk(file_idx, hunk_idx) {
                        continue;
                    }

                    // Diff lines - handle differently based on view mode
                    match self.diff_view_mode {
                        DiffViewMode::Unified => {
                            Self::build_unified_diff_annotations(
                                &mut self.line_annotations,
                                file_idx,
                                hunk_idx,
                                &hunk.lines,
                                &line_comments,
                                path,
                                &self.forge_review_threads,
                                &remote_index,
                                &reply_rows,
                                file_answers,
                                self.diff_state.viewport_width,
                                commit_set.as_ref(),
                                &self.theme,
                                self.render_markdown,
                            );
                        }
                        DiffViewMode::SideBySide => {
                            Self::build_side_by_side_annotations(
                                &mut self.line_annotations,
                                file_idx,
                                hunk_idx,
                                &hunk.lines,
                                &line_comments,
                                path,
                                &self.forge_review_threads,
                                &remote_index,
                                &reply_rows,
                                file_answers,
                                self.diff_state.viewport_width,
                                commit_set.as_ref(),
                                &self.theme,
                                self.render_markdown,
                            );
                        }
                    }
                }

                // End-of-file gap (after all hunks, not for deleted files)
                if file.status != FileStatus::Deleted
                    && let Some(last_hunk) = file.hunks.last()
                {
                    let eof_start = last_hunk.new_start + last_hunk.new_count;
                    if let Some(&total) = self.file_line_count_cache.get(&file_idx)
                        && eof_start <= total
                    {
                        let gap = (total - eof_start + 1) as usize;
                        let eof_gap_id = GapId {
                            file_idx,
                            hunk_idx: file.hunks.len(),
                        };

                        let top_len = self.expanded_top.get(&eof_gap_id).map_or(0, |v| v.len());
                        let bot_len = self.expanded_bottom.get(&eof_gap_id).map_or(0, |v| v.len());
                        let remaining = gap.saturating_sub(top_len + bot_len);

                        let mut ctx_idx = 0;

                        // Top expanded lines (↓ direction)
                        for _ in 0..top_len {
                            self.line_annotations.push(AnnotatedLine::ExpandedContext {
                                gap_id: eof_gap_id.clone(),
                                line_idx: ctx_idx,
                            });
                            Self::push_expanded_answers(
                                &mut self.line_annotations,
                                (&self.expanded_top, &self.expanded_bottom),
                                file_answers,
                                &eof_gap_id,
                                ctx_idx,
                            );
                            ctx_idx += 1;
                        }

                        // Expanders / hidden lines
                        if remaining > 0 {
                            self.line_annotations.push(AnnotatedLine::Expander {
                                gap_id: eof_gap_id.clone(),
                                direction: ExpandDirection::Down,
                            });
                            if remaining > GAP_EXPAND_BATCH {
                                self.line_annotations.push(AnnotatedLine::HiddenLines {
                                    gap_id: eof_gap_id.clone(),
                                    count: remaining,
                                });
                            }
                        }

                        // Bottom expanded lines (↑ direction)
                        for _ in 0..bot_len {
                            self.line_annotations.push(AnnotatedLine::ExpandedContext {
                                gap_id: eof_gap_id.clone(),
                                line_idx: ctx_idx,
                            });
                            Self::push_expanded_answers(
                                &mut self.line_annotations,
                                (&self.expanded_top, &self.expanded_bottom),
                                file_answers,
                                &eof_gap_id,
                                ctx_idx,
                            );
                            ctx_idx += 1;
                        }
                    }
                }
            }

            // Spacing line
            self.line_annotations.push(AnnotatedLine::Spacing);
        }

        self.refresh_search_matches();
    }

    /// The answer boxes after expanded context line `ctx_idx` of `gap_id`
    /// (top lines first, then the bottom ones, as the annotations count).
    fn push_expanded_answers(
        annotations: &mut Vec<AnnotatedLine>,
        expanded: (&ExpandedLines, &ExpandedLines),
        answers: Option<&crate::agent::answer_box::FileAnswers>,
        gap_id: &GapId,
        ctx_idx: usize,
    ) {
        let Some(answers) = answers else {
            return;
        };
        let (top, bottom) = expanded;
        let top_len = top.get(gap_id).map_or(0, Vec::len);
        let line = if ctx_idx < top_len {
            top.get(gap_id).and_then(|v| v.get(ctx_idx))
        } else {
            bottom.get(gap_id).and_then(|v| v.get(ctx_idx - top_len))
        };
        let Some(line) = line else {
            return;
        };
        crate::agent::answer_box::push_answer_annotations(
            annotations,
            gap_id.file_idx,
            &answers.at(line.old_lineno, line.new_lineno),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn push_comments(
        annotations: &mut Vec<AnnotatedLine>,
        file_idx: usize,
        line_no: Option<u32>,
        line_comments: &std::collections::HashMap<u32, Vec<crate::model::Comment>>,
        side: LineSide,
        viewport_width: usize,
        commit_set: Option<&std::collections::HashSet<String>>,
        theme: &crate::theme::Theme,
        render_markdown: bool,
    ) {
        let Some(ln) = line_no else {
            return;
        };

        let Some(comments) = line_comments.get(&ln) else {
            return;
        };

        for (idx, comment) in comments.iter().enumerate() {
            let matches_side =
                comment.side == Some(side) || (side == LineSide::New && comment.side.is_none());

            if !matches_side {
                continue;
            }

            // Hide comments scoped to a commit outside the current selection.
            // Uses the shared predicate so height math and rendering agree.
            if !Self::comment_visible_with(comment, commit_set) {
                continue;
            }

            let content_area = viewport_width.saturating_sub(10);
            let comment_lines = 2 + crate::ui::comment_panel::comment_body_display_lines(
                theme,
                &comment.content,
                content_area,
                render_markdown,
            );
            for _ in 0..comment_lines {
                annotations.push(AnnotatedLine::LineComment {
                    file_idx,
                    line: ln,
                    comment_idx: idx,
                    side,
                });
            }
        }
    }

    /// Whether a remote thread renders, and if so whether muted. A thread
    /// that has a local reply draft is always shown, also when the
    /// `:comments` filter hides it, so a filter never hides a draft; it then
    /// uses the muted style.
    pub(crate) fn thread_render_decision(
        &self,
        thread: &crate::forge::remote_comments::RemoteReviewThread,
    ) -> Option<bool> {
        self.session
            .remote_comments_visibility
            .render_decision(thread)
            .or_else(|| {
                self.reply_drafts_by_thread
                    .contains_key(&thread.id)
                    .then_some(true)
            })
    }

    /// Display paths of the files under the file-tree filters. Every
    /// line-anchored thread on one of them renders: on its hunk row, or under
    /// the file header when no hunk row has its line
    /// (`remote_threads_outside_hunks`). Collapsed files and single-file view
    /// do not matter here, because the thread (and its drafts) reappear with
    /// the file.
    fn thread_file_paths(&self) -> HashSet<String> {
        self.diff_files
            .iter()
            .filter(|file| self.file_passes_filter(file))
            .map(|file| file.display_path().to_string_lossy().into_owned())
            .collect()
    }

    /// Join reply drafts to threads by thread id. Drafts whose thread is
    /// shown go to `reply_drafts_by_thread`; the rest are orphans. A thread is
    /// shown when it is loaded and either review-level or on a displayed file.
    fn refresh_reply_draft_index(&mut self) {
        self.reply_drafts_by_thread.clear();
        self.orphan_reply_indices.clear();
        if self.session.reply_comments.is_empty() {
            return;
        }
        let mut by_thread: HashMap<String, Vec<usize>> = HashMap::new();
        let mut orphans = Vec::new();
        for (idx, comment) in self.session.reply_comments.iter().enumerate() {
            match comment.reply_to.as_deref() {
                Some(target) => by_thread
                    .entry(target.thread_id.clone())
                    .or_default()
                    .push(idx),
                None => orphans.push(idx),
            }
        }
        let file_paths = self.thread_file_paths();
        by_thread.retain(|thread_id, indices| {
            let shown = self
                .forge_review_threads
                .iter()
                .find(|thread| &thread.id == thread_id)
                .is_some_and(|thread| thread.line.is_none() || file_paths.contains(&thread.path));
            if !shown {
                orphans.extend(indices.iter().copied());
            }
            shown
        });
        orphans.sort_unstable();
        self.reply_drafts_by_thread = by_thread;
        self.orphan_reply_indices = orphans;
    }

    /// `(reply_idx, rendered rows)` of each in-thread draft, per thread id,
    /// at the current viewport width.
    fn reply_draft_rows_by_thread(&self) -> ReplyRows {
        self.reply_drafts_by_thread
            .iter()
            .map(|(thread_id, indices)| {
                let rows = indices
                    .iter()
                    .filter_map(|&idx| {
                        let comment = self.session.reply_comments.get(idx)?;
                        Some((idx, self.reply_draft_display_lines(comment)))
                    })
                    .collect();
                (thread_id.clone(), rows)
            })
            .collect()
    }

    /// Rows of a reply draft rendered inside its thread (header + body, the
    /// thread's footer closes the box).
    pub(crate) fn reply_draft_display_lines(&self, comment: &Comment) -> usize {
        crate::ui::comment_panel::reply_draft_display_lines(
            &self.theme,
            comment,
            self.diff_state.viewport_width,
            self.render_markdown,
        )
    }

    /// Rows that the in-thread reply drafts of one thread add to it.
    pub(crate) fn thread_reply_draft_rows(&self, thread_id: &str) -> usize {
        self.reply_drafts_by_thread
            .get(thread_id)
            .map_or(0, |indices| {
                indices
                    .iter()
                    .filter_map(|&idx| self.session.reply_comments.get(idx))
                    .map(|comment| self.reply_draft_display_lines(comment))
                    .sum()
            })
    }

    /// Total rows of a rendered thread: its comments plus in-thread drafts.
    pub(crate) fn thread_display_lines(
        &self,
        thread: &crate::forge::remote_comments::RemoteReviewThread,
    ) -> usize {
        crate::ui::comment_panel::remote_thread_display_lines(
            &self.theme,
            thread,
            self.diff_state.viewport_width.saturating_sub(1),
            self.render_markdown,
        ) + self.thread_reply_draft_rows(&thread.id)
    }

    /// Per-file map of `(line, side)` -> indices into `forge_review_threads`.
    /// Sides use the `RemoteCommentSide` mapping: `Right` -> `LineSide::New`,
    /// `Left` -> `LineSide::Old`.
    fn build_remote_thread_index(&self) -> RemoteThreadIndex {
        use crate::forge::remote_comments::RemoteCommentSide;
        let mut by_file: std::collections::HashMap<
            String,
            std::collections::HashMap<(u32, LineSide), Vec<usize>>,
        > = std::collections::HashMap::new();

        for (thread_idx, thread) in self.forge_review_threads.iter().enumerate() {
            if self.thread_render_decision(thread).is_none() {
                continue;
            }
            let Some(line) = thread.line else { continue };
            let side = match thread.side {
                RemoteCommentSide::Right => LineSide::New,
                RemoteCommentSide::Left => LineSide::Old,
            };
            by_file
                .entry(thread.path.clone())
                .or_default()
                .entry((line, side))
                .or_default()
                .push(thread_idx);
        }

        RemoteThreadIndex { by_file }
    }

    /// Indices into `forge_review_threads` of the visible line-anchored threads
    /// on `file` whose anchor has no row in any hunk under the current view
    /// mode. Forges such as Gerrit accept comments on any line of the file, so
    /// a thread can land on an unchanged line outside every hunk; with no row
    /// to attach to it would never render. These threads render under the
    /// file header instead (their box is labelled with the line), mirroring
    /// how review-level threads render away from any diff row.
    ///
    /// The anchor rules must match the per-row lookups in
    /// `build_unified_diff_annotations` / `build_side_by_side_annotations` and
    /// both renderers, so a thread renders exactly once: both views anchor
    /// old-side threads on every row with an old line number.
    ///
    /// Visibility is `thread_render_decision`, so a thread with a local reply
    /// draft shows here also under `:comments hide`, as on a hunk row.
    pub(crate) fn remote_threads_outside_hunks(&self, file: &DiffFile) -> Vec<usize> {
        use crate::forge::remote_comments::RemoteCommentSide;
        if self.forge_review_threads.is_empty() {
            return Vec::new();
        }
        let path = file.display_path().to_string_lossy();
        let has_row = |line: u32, side: RemoteCommentSide| {
            file.hunks
                .iter()
                .flat_map(|hunk| hunk.lines.iter())
                .any(|diff_line| match side {
                    RemoteCommentSide::Right => diff_line.new_lineno == Some(line),
                    RemoteCommentSide::Left => diff_line.old_lineno == Some(line),
                })
        };
        self.forge_review_threads
            .iter()
            .enumerate()
            .filter(|(_, thread)| thread.path == *path)
            .filter(|(_, thread)| self.thread_render_decision(thread).is_some())
            .filter(|(_, thread)| thread.line.is_some_and(|line| !has_row(line, thread.side)))
            .map(|(thread_idx, _)| thread_idx)
            .collect()
    }

    /// Push one annotation for every rendered row in a remote thread, retaining
    /// the comment that owns each header, body, separator, and footer row.
    /// Reply-draft rows (`(reply_idx, rows)`) go after the last comment row
    /// and before the footer, the same order the renderers use.
    fn push_remote_thread_annotations(
        annotations: &mut Vec<AnnotatedLine>,
        thread_idx: usize,
        thread: &crate::forge::remote_comments::RemoteReviewThread,
        drafts: &[(usize, usize)],
        theme: &crate::theme::Theme,
        width: usize,
        render_markdown: bool,
    ) {
        let indices = crate::ui::comment_panel::remote_thread_display_comment_indices(
            theme,
            thread,
            width,
            render_markdown,
        );
        let footer_row = indices.len().saturating_sub(1);
        for (row, comment_idx) in indices.into_iter().enumerate() {
            if row == footer_row {
                for &(reply_idx, rows) in drafts {
                    for _ in 0..rows {
                        annotations.push(AnnotatedLine::ReplyDraft { reply_idx });
                    }
                }
            }
            annotations.push(AnnotatedLine::RemoteThreadLine {
                thread_idx,
                comment_idx,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_remote_threads(
        annotations: &mut Vec<AnnotatedLine>,
        threads: &[crate::forge::remote_comments::RemoteReviewThread],
        index: &RemoteThreadIndex,
        reply_rows: &ReplyRows,
        path: &std::path::Path,
        line: u32,
        side: LineSide,
        theme: &crate::theme::Theme,
        viewport_width: usize,
        render_markdown: bool,
    ) {
        let Some(file_index) = index.by_file.get(path.to_string_lossy().as_ref()) else {
            return;
        };
        let Some(thread_indices) = file_index.get(&(line, side)) else {
            return;
        };
        for thread_idx in thread_indices {
            if let Some(thread) = threads.get(*thread_idx) {
                Self::push_remote_thread_annotations(
                    annotations,
                    *thread_idx,
                    thread,
                    reply_rows.get(&thread.id).map_or(&[][..], Vec::as_slice),
                    theme,
                    viewport_width.saturating_sub(1),
                    render_markdown,
                );
            }
        }
    }

    /// Build annotations for unified diff mode (one annotation per diff line)
    #[allow(clippy::too_many_arguments)]
    fn build_unified_diff_annotations(
        annotations: &mut Vec<AnnotatedLine>,
        file_idx: usize,
        hunk_idx: usize,
        lines: &[crate::model::DiffLine],
        line_comments: &std::collections::HashMap<u32, Vec<crate::model::Comment>>,
        path: &std::path::Path,
        remote_threads: &[crate::forge::remote_comments::RemoteReviewThread],
        remote_index: &RemoteThreadIndex,
        reply_rows: &ReplyRows,
        answers: Option<&crate::agent::answer_box::FileAnswers>,
        viewport_width: usize,
        commit_set: Option<&std::collections::HashSet<String>>,
        theme: &crate::theme::Theme,
        render_markdown: bool,
    ) {
        for (line_idx, diff_line) in lines.iter().enumerate() {
            annotations.push(AnnotatedLine::DiffLine {
                file_idx,
                hunk_idx,
                line_idx,
                old_lineno: diff_line.old_lineno,
                new_lineno: diff_line.new_lineno,
            });

            // Line comments on old side (delete lines)
            if let Some(old_ln) = diff_line.old_lineno {
                Self::push_comments(
                    annotations,
                    file_idx,
                    Some(old_ln),
                    line_comments,
                    LineSide::Old,
                    viewport_width,
                    commit_set,
                    theme,
                    render_markdown,
                );
                Self::push_remote_threads(
                    annotations,
                    remote_threads,
                    remote_index,
                    reply_rows,
                    path,
                    old_ln,
                    LineSide::Old,
                    theme,
                    viewport_width,
                    render_markdown,
                );
            }

            // Line comments on new side (added/context lines)
            if let Some(new_ln) = diff_line.new_lineno {
                Self::push_comments(
                    annotations,
                    file_idx,
                    Some(new_ln),
                    line_comments,
                    LineSide::New,
                    viewport_width,
                    commit_set,
                    theme,
                    render_markdown,
                );
                Self::push_remote_threads(
                    annotations,
                    remote_threads,
                    remote_index,
                    reply_rows,
                    path,
                    new_ln,
                    LineSide::New,
                    theme,
                    viewport_width,
                    render_markdown,
                );
            }

            // Answers from pi on this row, after its comments and threads.
            if let Some(answers) = answers {
                crate::agent::answer_box::push_answer_annotations(
                    annotations,
                    file_idx,
                    &answers.at(diff_line.old_lineno, diff_line.new_lineno),
                );
            }
        }
    }

    /// Build annotations for side-by-side diff mode, pairing deletions and additions into aligned rows.
    #[allow(clippy::too_many_arguments)]
    fn build_side_by_side_annotations(
        annotations: &mut Vec<AnnotatedLine>,
        file_idx: usize,
        hunk_idx: usize,
        lines: &[crate::model::DiffLine],
        line_comments: &std::collections::HashMap<u32, Vec<crate::model::Comment>>,
        path: &std::path::Path,
        remote_threads: &[crate::forge::remote_comments::RemoteReviewThread],
        remote_index: &RemoteThreadIndex,
        reply_rows: &ReplyRows,
        answers: Option<&crate::agent::answer_box::FileAnswers>,
        viewport_width: usize,
        commit_set: Option<&std::collections::HashSet<String>>,
        theme: &crate::theme::Theme,
        render_markdown: bool,
    ) {
        let mut i = 0;
        while i < lines.len() {
            let diff_line = &lines[i];

            match diff_line.origin {
                LineOrigin::Context => {
                    annotations.push(AnnotatedLine::SideBySideLine {
                        file_idx,
                        hunk_idx,
                        del_line_idx: Some(i),
                        add_line_idx: Some(i),
                        old_lineno: diff_line.old_lineno,
                        new_lineno: diff_line.new_lineno,
                    });

                    for (line_no, side) in [
                        (diff_line.old_lineno, LineSide::Old),
                        (diff_line.new_lineno, LineSide::New),
                    ] {
                        Self::push_comments(
                            annotations,
                            file_idx,
                            line_no,
                            line_comments,
                            side,
                            viewport_width,
                            commit_set,
                            theme,
                            render_markdown,
                        );
                        if let Some(ln) = line_no {
                            Self::push_remote_threads(
                                annotations,
                                remote_threads,
                                remote_index,
                                reply_rows,
                                path,
                                ln,
                                side,
                                theme,
                                viewport_width,
                                render_markdown,
                            );
                        }
                    }
                    if let Some(answers) = answers {
                        crate::agent::answer_box::push_answer_annotations(
                            annotations,
                            file_idx,
                            &answers.at(diff_line.old_lineno, diff_line.new_lineno),
                        );
                    }

                    i += 1
                }

                LineOrigin::Deletion => {
                    // Find consecutive deletions
                    let del_start = i;
                    let mut del_end = i + 1;
                    while del_end < lines.len() && lines[del_end].origin == LineOrigin::Deletion {
                        del_end += 1;
                    }

                    // Find consecutive additions following deletions
                    let add_start = del_end;
                    let mut add_end = add_start;
                    while add_end < lines.len() && lines[add_end].origin == LineOrigin::Addition {
                        add_end += 1;
                    }

                    let del_count = del_end - del_start;
                    let add_count = add_end - add_start;
                    let max_lines = del_count.max(add_count);

                    for offset in 0..max_lines {
                        let del_idx = if offset < del_count {
                            Some(del_start + offset)
                        } else {
                            None
                        };
                        let add_idx = if offset < add_count {
                            Some(add_start + offset)
                        } else {
                            None
                        };

                        let old_lineno = del_idx.and_then(|idx| lines[idx].old_lineno);
                        let new_lineno = add_idx.and_then(|idx| lines[idx].new_lineno);

                        annotations.push(AnnotatedLine::SideBySideLine {
                            file_idx,
                            hunk_idx,
                            del_line_idx: del_idx,
                            add_line_idx: add_idx,
                            old_lineno,
                            new_lineno,
                        });

                        Self::push_comments(
                            annotations,
                            file_idx,
                            old_lineno,
                            line_comments,
                            LineSide::Old,
                            viewport_width,
                            commit_set,
                            theme,
                            render_markdown,
                        );
                        if let Some(old_ln) = old_lineno {
                            Self::push_remote_threads(
                                annotations,
                                remote_threads,
                                remote_index,
                                reply_rows,
                                path,
                                old_ln,
                                LineSide::Old,
                                theme,
                                viewport_width,
                                render_markdown,
                            );
                        }
                        Self::push_comments(
                            annotations,
                            file_idx,
                            new_lineno,
                            line_comments,
                            LineSide::New,
                            viewport_width,
                            commit_set,
                            theme,
                            render_markdown,
                        );
                        if let Some(new_ln) = new_lineno {
                            Self::push_remote_threads(
                                annotations,
                                remote_threads,
                                remote_index,
                                reply_rows,
                                path,
                                new_ln,
                                LineSide::New,
                                theme,
                                viewport_width,
                                render_markdown,
                            );
                        }
                        if let Some(answers) = answers {
                            crate::agent::answer_box::push_answer_annotations(
                                annotations,
                                file_idx,
                                &answers.at(old_lineno, new_lineno),
                            );
                        }
                    }

                    i = add_end;
                }
                LineOrigin::Addition => {
                    annotations.push(AnnotatedLine::SideBySideLine {
                        file_idx,
                        hunk_idx,
                        del_line_idx: None,
                        add_line_idx: Some(i),
                        old_lineno: None,
                        new_lineno: diff_line.new_lineno,
                    });

                    Self::push_comments(
                        annotations,
                        file_idx,
                        diff_line.new_lineno,
                        line_comments,
                        LineSide::New,
                        viewport_width,
                        commit_set,
                        theme,
                        render_markdown,
                    );
                    if let Some(new_ln) = diff_line.new_lineno {
                        Self::push_remote_threads(
                            annotations,
                            remote_threads,
                            remote_index,
                            reply_rows,
                            path,
                            new_ln,
                            LineSide::New,
                            theme,
                            viewport_width,
                            render_markdown,
                        );
                    }
                    if let Some(answers) = answers {
                        crate::agent::answer_box::push_answer_annotations(
                            annotations,
                            file_idx,
                            &answers.at(None, diff_line.new_lineno),
                        );
                    }

                    i += 1;
                }
            }
        }
    }
}
