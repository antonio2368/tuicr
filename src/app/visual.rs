use super::*;

impl App {
    pub fn copy_visual_selection(&mut self) -> Result<usize> {
        let Some(sel) = self.visual_selection else {
            return Ok(0);
        };
        let (start, end) = sel.ordered();
        let side = sel.anchor.side;
        let mut out = String::new();
        let mut emitted = 0usize;
        for idx in start.annotation_idx..=end.annotation_idx {
            let snippet = if let Some(content) = self.content_for_side(idx, side) {
                let total = content.chars().count();
                let (lo, hi) = sel.char_range(idx, total);
                char_slice(content, lo, Some(hi)).to_string()
            } else if let Some(text) = self.atomic_text_for_annotation(idx) {
                text
            } else {
                continue;
            };
            if emitted > 0 {
                out.push('\n');
            }
            out.push_str(&snippet);
            emitted += 1;
        }
        if out.is_empty() {
            return Ok(0);
        }
        let count = out.chars().count();
        crate::output::copy_text_to_clipboard(&out)
            .map_err(|e| TuicrError::Clipboard(format!("{e}")))?;
        Ok(count)
    }

    pub fn enter_visual_mode_at_cursor(&mut self) {
        let idx = self.diff_state.cursor_line;
        let side = self
            .get_line_at_cursor()
            .map(|(_, s)| s)
            .unwrap_or(LineSide::New);
        let len = self.annotation_content_len(idx, side);
        let anchor = SelPoint {
            annotation_idx: idx,
            char_offset: 0,
            side,
        };
        let head = SelPoint {
            annotation_idx: idx,
            char_offset: len,
            side,
        };
        self.input_mode = InputMode::VisualSelect;
        self.visual_selection = Some(VisualSelection { anchor, head });
    }

    pub fn exit_visual_mode(&mut self) {
        self.input_mode = InputMode::Normal;
        self.visual_selection = None;
    }

    pub fn get_visual_selection(&self) -> Option<&VisualSelection> {
        if self.input_mode != InputMode::VisualSelect {
            return None;
        }
        self.visual_selection.as_ref()
    }

    pub fn annotation_content_len(&self, idx: usize, side: LineSide) -> usize {
        self.content_for_side(idx, side)
            .map(|s| s.chars().count())
            .unwrap_or(0)
    }

    pub fn extend_visual_to_cursor(&mut self) {
        let Some(sel) = self.visual_selection else {
            return;
        };
        let anchor_idx = sel.anchor.annotation_idx;
        let cursor_idx = self.diff_state.cursor_line;
        let side = sel.anchor.side;
        let anchor_len = self.annotation_content_len(anchor_idx, side);
        let cursor_len = self.annotation_content_len(cursor_idx, side);
        let (anchor_char, head_char) = if cursor_idx >= anchor_idx {
            (0, cursor_len)
        } else {
            (anchor_len, 0)
        };
        self.visual_selection = Some(VisualSelection {
            anchor: SelPoint {
                annotation_idx: anchor_idx,
                char_offset: anchor_char,
                side,
            },
            head: SelPoint {
                annotation_idx: cursor_idx,
                char_offset: head_char,
                side,
            },
        });
    }

    pub fn visual_selection_line_range(&self) -> Option<(LineRange, LineSide)> {
        let sel = self.get_visual_selection()?;
        let (start, end) = sel.ordered();
        let start_line = self.annotation_line_for_side(start.annotation_idx, start.side);
        let end_line = self.annotation_line_for_side(end.annotation_idx, end.side);
        let start_ln = start_line?;
        let end_ln = end_line?;
        Some((LineRange::new(start_ln, end_ln), start.side))
    }

    fn annotation_line_for_side(&self, idx: usize, side: LineSide) -> Option<u32> {
        match self.line_annotations.get(idx)? {
            AnnotatedLine::DiffLine {
                old_lineno,
                new_lineno,
                ..
            }
            | AnnotatedLine::SideBySideLine {
                old_lineno,
                new_lineno,
                ..
            } => match side {
                LineSide::New => *new_lineno,
                LineSide::Old => *old_lineno,
            },
            _ => None,
        }
    }

    pub fn enter_comment_from_visual(&mut self) {
        if let Some((range, side)) = self.visual_selection_line_range() {
            self.comment_line_range = Some((range, side));
            self.comment_line = Some((range.end, side));
            self.input_mode = InputMode::Comment;
            if self.diff_view_mode != DiffViewMode::SideBySide {
                self.diff_state.scroll_x = 0;
            }
            self.comment_buffer.clear();
            self.comment_cursor = 0;
            self.comment_type = self.default_comment_type();
            self.comment_is_review_level = false;
            self.comment_is_file_level = false;
            self.comment_reply_to = None;
            self.visual_selection = None;
        } else {
            self.set_warning("Invalid visual selection");
            self.exit_visual_mode();
        }
    }

    /// Open a suggestion comment for the current source line.
    ///
    /// Unlike a normal comment, a suggestion replaces source text. It uses the
    /// source side resolved for the focused diff row.
    pub fn enter_suggestion_for_current_line(&mut self) -> bool {
        let Some((_, side)) = self.get_line_at_cursor() else {
            return false;
        };
        let Some((_, line, content)) =
            self.suggestion_source_line_at(self.diff_state.cursor_line, side)
        else {
            return false;
        };
        self.enter_suggestion_comment(LineRange::single(line), side, content.to_string());
        true
    }

    /// Open a suggestion comment for the selected complete source lines.
    /// Partial character selections deliberately expand to whole lines: the
    /// range anchor and replacement body must describe the same text.
    pub fn enter_suggestion_from_visual(&mut self) -> bool {
        let Some(selection) = self.get_visual_selection() else {
            return false;
        };
        if selection.anchor.side != selection.head.side {
            return false;
        }

        let side = selection.anchor.side;
        let (start, end) = selection.ordered();
        let Some((expected_file_idx, first_line, _)) =
            self.suggestion_source_line_at(start.annotation_idx, side)
        else {
            return false;
        };
        let Some((_, last_line, _)) = self.suggestion_source_line_at(end.annotation_idx, side)
        else {
            return false;
        };
        let mut previous_line = None;
        let mut content = Vec::new();

        for idx in start.annotation_idx..=end.annotation_idx {
            match self.suggestion_source_line_at(idx, side) {
                Some((line_file_idx, line, text)) => {
                    if line_file_idx != expected_file_idx
                        || previous_line.is_some_and(|previous| line != previous + 1)
                    {
                        return false;
                    }
                    previous_line = Some(line);
                    content.push(text);
                }
                // A visual cursor crosses presentation-only rows and rows on
                // the other SBS side. They have no replacement text, but may
                // sit between otherwise contiguous source lines.
                None if annotation_file_idx(&self.line_annotations[idx])
                    == Some(expected_file_idx) => {}
                // Remote-thread rows have no file index in the annotation
                // model, but render inline with their anchored source line.
                // A following file header still prevents cross-file ranges.
                None if matches!(
                    &self.line_annotations[idx],
                    AnnotatedLine::RemoteThreadLine { .. } | AnnotatedLine::ReplyDraft { .. }
                ) => {}
                None => return false,
            }
        }

        self.enter_suggestion_comment(
            LineRange::new(first_line, last_line),
            side,
            content.join("\n"),
        );
        true
    }

    /// Return the actual source text and anchor for one annotation and side.
    /// This does not use `content_for_side`, because that function intentionally
    /// falls back to the other SBS pane for rendering and copying.
    fn suggestion_source_line_at(&self, idx: usize, side: LineSide) -> Option<(usize, u32, &str)> {
        let annotation = self.line_annotations.get(idx)?;
        match annotation {
            AnnotatedLine::DiffLine {
                file_idx,
                hunk_idx,
                line_idx,
                old_lineno,
                new_lineno,
            } => {
                let line = match side {
                    LineSide::Old => (*old_lineno)?,
                    LineSide::New => (*new_lineno)?,
                };
                let content = self
                    .diff_files
                    .get(*file_idx)?
                    .hunks
                    .get(*hunk_idx)?
                    .lines
                    .get(*line_idx)?
                    .source_content();
                Some((*file_idx, line, content))
            }
            AnnotatedLine::SideBySideLine {
                file_idx,
                hunk_idx,
                del_line_idx,
                add_line_idx,
                old_lineno,
                new_lineno,
            } => {
                let (line_idx, line) = match side {
                    LineSide::Old => ((*del_line_idx)?, (*old_lineno)?),
                    LineSide::New => ((*add_line_idx)?, (*new_lineno)?),
                };
                let content = self
                    .diff_files
                    .get(*file_idx)?
                    .hunks
                    .get(*hunk_idx)?
                    .lines
                    .get(line_idx)?
                    .source_content();
                Some((*file_idx, line, content))
            }
            _ => None,
        }
    }

    /// Source text of the line a remote thread is anchored on, when that line
    /// is in the diff. Used to seed a suggestion reply.
    pub(in crate::app) fn thread_source_line(&self, thread_idx: usize) -> Option<String> {
        let thread = self.forge_review_threads.get(thread_idx)?;
        let line = thread.line?;
        let side = thread.side.line_side();
        let file = self
            .diff_files
            .iter()
            .find(|file| file.display_path().to_string_lossy() == thread.path.as_str())?;
        file.hunks
            .iter()
            .flat_map(|hunk| hunk.lines.iter())
            .find(|diff_line| match side {
                LineSide::Old => diff_line.old_lineno == Some(line),
                LineSide::New => diff_line.new_lineno == Some(line),
            })
            .map(|diff_line| diff_line.source_content().to_string())
    }

    fn enter_suggestion_comment(&mut self, range: LineRange, side: LineSide, content: String) {
        let (buffer, snippet_start) = suggestion_buffer(&content);
        self.input_mode = InputMode::Comment;
        self.diff_state.scroll_x = 0;
        self.comment_buffer = buffer;
        self.comment_cursor = snippet_start;
        self.comment_preferred_column = None;
        self.comment_vim_editor = None;
        self.comment_vim_command = None;
        self.comment_vim_pending = CommentVimPending::None;
        // A suggestion is defined by its fenced body. Keep the user's normal
        // comment-type default instead of requiring a special configured type.
        self.comment_type = self.default_comment_type();
        self.comment_is_review_level = false;
        self.comment_is_file_level = false;
        self.comment_line = Some((range.end, side));
        self.comment_line_range = Some((range, side));
        self.editing_comment_id = None;
        self.comment_reply_to = None;
        self.visual_selection = None;
    }
}

/// Suggestion fence around `content`, and the byte offset where the snippet
/// starts (the text cursor position).
pub(in crate::app) fn suggestion_buffer(content: &str) -> (String, usize) {
    let fence = suggestion_fence(content);
    let snippet_start = fence.len() + "suggestion\n".len();
    (
        format!("{fence}suggestion\n{content}\n{fence}"),
        snippet_start,
    )
}

/// Use a fence longer than every backtick run in the replacement. This keeps
/// embedded Markdown fences editable without closing the suggestion block.
fn suggestion_fence(content: &str) -> String {
    let mut longest_run = 0;
    let mut current_run = 0;
    for ch in content.chars() {
        if ch == '`' {
            current_run += 1;
            longest_run = longest_run.max(current_run);
        } else {
            current_run = 0;
        }
    }
    "`".repeat((longest_run + 1).max(3))
}
