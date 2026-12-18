# AGENTS.md - tuicr

Two purposes: orient coding agents in the tuicr codebase, and explain how to read tuicr's review export (last section).

tuicr is a Rust TUI and library for code review; `src/lib.rs` is the public crate surface. Notes below are only what the code does not say. Read the matching doc before you touch:

- `src/forge/`, PR mode, PR sessions or submit, or code assigning `diff_files` in PR mode: **`docs/FORGES.md`** (contracts, async/session/submit rules, gotchas F*, G*).
- File tree filters, actions and the keymap, input modes and pickers, startup/themes/syntaxes/`tuicr update`, rendering and coloring, diff watch/reloads, session persistence, clipboard/export, TestBackend modal sizing in UI tests, release build linking: **`docs/INTERNALS.md`**.
- e2e scenarios: **`e2e/README.md`** (API, reliability rules, fakes, debugging); areas in `e2e/COVERAGE.md`.

`skills/tuicr/` is the repository-managed agent skill (launches tuicr in a cmux, Rex, tmux, Zellij, or Herdr split pane).

## Testing rules

- Every user-visible bug fix or behaviour change adds or updates an e2e scenario `e2e/scenarios/<area>/<behaviour>.py`, named after the behaviour, with the PR/issue in its header comment. Unit tests are still required.
- **Red first.** Write the scenario before touching the code, run it on the unchanged parent and watch it go red, failing on the assertion that names the behaviour (not a typo, a missing fixture or a timeout in setup). Only then make the change and watch it go green. A scenario you never saw red proves nothing: it may be passing for the wrong reason. Put both results (the red failure line, then the green PASS) in the PR's test plan. For a new feature the red run is the scenario failing because the feature is absent.
- Run: `cargo build --release && TUICR_BIN=target/release/tuicr uv run --python 3.12 e2e/run.py [<area>/<behaviour>…]`. Scenarios are `.py` on `e2e/lib/e2e/` only. A new `e2e/scenarios/<area>/` needs a row in `e2e/COVERAGE.md` (which lists areas, not scenarios; `run.py` refuses to run without the row).
- Forges are always faked (`e2e/fakeforge/`); a scenario touches no real forge, network or credentials.
- Python changes pass the pinned ruff/ty checks in `CONTRIBUTING.md#python-checks` before commit.

## Key invariants and gotchas

Numbered once; forge/PR-mode gotchas (F*, G*) live in `docs/FORGES.md`.

1. **Patch display headers are never authoritative metadata.** Paths/statuses come from Git `--raw -z`, jj templates, Mercurial `status -0`, or forge JSON. `diff_parser` only consumes `@@` hunks, using their declared old/new counts as the grammar. Add no quoting or path-header heuristics.
2. **Anchor restore must scroll**: setting `diff_state.cursor_line` without `move_cursor_to_annotation` leaves the viewport at the top.
3. **`Comment`'s line anchor lives in the `HashMap` key** of `FileReview::line_comments`, not `Comment.line_context` (`Comment::new` leaves it unset). The submit mapper takes an explicit `CommentAnchor`; never infer "file-level" from `line_context.is_none()`.
4. **Comments are commit-scoped via `Comment::commit_id`.** With exactly one commit shown, `App::save_comment` stamps its SHA (except on `-r … --file` drafts, which every selection shows). `Some(sha)` comments are hidden when a different commit (or subset without `sha`) is selected; `None` (legacy, review-level, cumulative-diff) is always visible. `App::comment_visible(&Comment)` is the single predicate, applied in `rebuild_annotations`, both diff renderers, the navigator, and submit preflight. `AnnotatedLine::LineComment`/`FileComment` `comment_idx` is the **absolute** index into the stored value; `delete_comment_at_cursor` and `enter_edit_mode` look it up directly, never re-count by side.
5. **Register diff files before `r`, `R`, or a comment can land on them.** All three look the file up in `ReviewSession.files` by display path (toggles return silently; `add_comment_to_session` errors `session does not contain file`). Any code assigning `self.diff_files` must call `App::register_diff_files`.
6. **A filter is a view over `diff_files`, never a mutation**: `file_idx` stays absolute. `App::file_passes_filter()` is the single on-screen predicate, consulted by `build_visible_items`, `rebuild_annotations`, `file_render_height`/`effective_file_height` (0 lines when hidden), `hunk_positions`, and both diff renderers. Gate any new loop over `diff_files` with it.
7. **The `[TYPE]` prefix uses the config-resolved `label`**, not the `CommentType` id (`CommentType` has no label; `as_str()` is the uppercased id). `app::resolve_comment_type_label` is the single resolver (`resolve_comment_type_raw_label` gives the un-uppercased form for `{label}`); submitted prefixes render through `SubmitContext::type_tag` (`forge.comment_type_format`), which `describe_row` (`src/ui/submit_modals.rs`, the submit preview) reuses; `App::comment_type_label` and the markdown export delegate to it directly. Hence submit takes a `SubmitContext`, not a bare `&ForgeConfig`.
8. **PR mode parks the local backend.** PR mode swaps `vcs`/`vcs_info` for `PrNoopVcs` and a `forge:` root; the checkout's backend is parked in `App::parked_vcs` (or reopened with `detect_vcs` after `tuicr pr`). Anything that lists or loads a local target (selector, session resume) runs inside `with_local_vcs`, which swaps it in and then either restores the PR backend or, if a local review replaced the PR, drops the PR state. Scope local sessions by `local_repo_root`, never `vcs_info.root_path`.
9. **`VcsBackend::remote_url(name)`** (`src/vcs/traits.rs`) defaults to `UnsupportedOperation`; only Git overrides it. An adapter that adds it must also be wired into the Git-only discovery call (`--remote`) in `main.rs`; forge parsing stays in `forge::resolve_remote_repository`, never in the VCS adapter. `supports_sparse_checkout()` is the sparse capability hook.
10. **Global keys and redraw.** `KeyContext::Global` (`src/input/keymap.rs`) holds keys identical in every mode (`Ctrl-l` → `Redraw`); every context inherits it, and `handler::handle_global_key` checks it ahead of the vim comment editor and the text-input maps, so those keys never reach a text buffer. `Redraw` and `Event::Resize` call `App::request_full_redraw`; the main loop then calls `TerminalSession::repaint_from_scratch` inside the synchronized update. Ratatui's `Terminal::clear` stays out of that path: it queries the cursor position, which times out under `--stdout`.
11. **Gates run from the worktree**: `cd` into it before `cargo` (it resolves `Cargo.toml` from `pwd`; otherwise the wrong tree is exercised silently).

## This fork's features

Not upstream; keep them through every upstream merge. Each item says where it lives and what must stay true.

- **Ask the agent (`src/agent/`, Unix only; `docs/AGENT_ASK.md`).** `tuicr where` / `tuicr attach` (`agent::run_cli`, exit codes 0/2/3/4/5), the tuicr ID in the header (`<leader>i` copies `Use tuicr <ID>.`), the ask (`<leader>a`, visual `a`, `:ask`, `:ask <question>`) and the answers (`:answers`, `:answers clear`). Modules: `mod.rs` (`AgentState` on `App`, `run_cli`), `place.rs` (`place(&App)`), `registry.rs` (bird-name registry, pins), `server.rs` (socket thread over the published snapshot), `bridges.rs` (live pi bridges), `ask.rs` (client thread), `answers.rs` (`PendingAsk`, ask/prompt/picker/poll), `answer_box.rs` (inline boxes), `answers_view.rs` (`:answers`), `ui.rs` (bridge picker), `runtime.rs` (start/poll/publish/shutdown, panic cleanup), `stub.rs` (non-Unix no-op). The keys are registered actions (`AskAgent`, `CopyAgentId`, `Answers`, `AnswersClear`, `AnswersRemove`); `:ask <question>` is `ParsedCommand::Ask` next to `:theme <name>`.
- **Ask input modes.** `InputMode::AskPrompt` is the `ask vega: ` one-line prompt: a text input (no key context, keys of `map_prompt_key`, paste goes to it). `InputMode::AskBridgePicker` (context `ask-picker`) picks the pi session. `InputMode::Answers` (context `answers`) is built like `Summary`: `j`/`k` select, the wheel and the page keys scroll (`answers_scroll`), `Enter` jumps to the inline box (or warns `answer not shown in the diff: <place>`), `d` removes, `Esc`/`q` close.
- **Answer boxes.** `AnnotatedLine::AgentAnswerLine { file_idx, answer_idx, row }` is one row of the inline box of `App::agent_answers[answer_idx]`. `src/agent/answer_box.rs` owns the layout: `App::agent_answer_index` maps each anchor `(path, line, side)` of an answer whose `Placement` is `Inline` (same review target, the anchor line has the text of the question; set by `App::prepare_answer_index` at each annotation build) to its boxes with their row counts, and the annotation builder (`rebuild_annotations`, both diff builders, expanded context lines, the file-only slot after the file comments), both renderers (`append_answer_boxes`) and `file_render_body_height` all ask it, so a box sits after every comment and remote thread of its row and the counts agree. `App::agent_answers_changed()` rebuilds only when an answer is added or removed or a rendered box changes its height (the rows after the heading are cached on the answer, `BoxCache`), and keeps the cursor, the view top and a visual selection on the same logical rows. Answers are not comments: never put them in `session.files` or `session.reply_comments` (so they are never saved, exported or submitted); `dd` on a box removes the answer, `y`/`Y` copy it, `i` says read only. The comment navigator lists them (`🧭` + the question, `CommentNavigatorKind::Answer`).
- **Reply drafts to remote threads.** `ReviewSession::reply_comments: Vec<Comment>` holds them (each has `Comment.reply_to: Some(ReplyTarget)`). They stay out of `line_comments`: every path that walks `files[*].line_comments` posts a NEW inline thread, so a reply stored there could be posted as a duplicate thread, and an older tuicr would do so. A reply does not need its file in `session.files`. Code that enumerates a session's comments (count, clear, merge, prune, find/remove by id) must also walk `reply_comments`. In the diff, `AnnotatedLine::ReplyDraft { reply_idx }` (absolute index) rows sit after a thread's last remote row and before its footer; `rebuild_annotations` joins drafts to threads by `thread.id` (`App::reply_drafts_by_thread`) and sends drafts whose thread is not rendered (not loaded, or on a file the tree filters hide) to `App::orphan_reply_indices`. A thread on a line outside every hunk renders under the file header (`remote_threads_outside_hunks`), and an old-side thread on a context row renders in both views, so their drafts stay in the thread. A thread with a draft is always shown (`App::thread_render_decision`). Every height path counts draft rows through `App::thread_display_lines`; the reply editor is `App::comment_reply_to`. `c` / `s` on a thread row reply (`App::reply_to_thread_at_cursor`). Reply drafts are PR-scoped: `comment_visible` does not apply to them.
- **Thread replies on submit.** GitHub: `POST .../reviews` cannot reply to a thread, so with `CreateReviewRequest.replies` non-empty, `create_review_with_replies` creates a PENDING review, runs one `addPullRequestReviewThreadReply` GraphQL mutation per reply (`gh api graphql --input -`), then publishes unless the event is Draft; any failure after the create `DELETE`s the pending review. GraphQL failures arrive with exit 0 (`parse_graphql_mutation_errors`). GitLab POSTs `discussions/{id}/notes` after the inline discussions (Draft: `draft_notes`), with no rollback. Other backends return `UnsupportedOperation`; `ForgeBackend::supports_thread_replies()` lets preflight route reply drafts to the resolver (`RepliesUnsupported`, `ReplyThreadMissing`), and preflight refuses them while threads load or the last fetch failed.
- **Review CLI for replies.** `tuicr review threads` and `review add --reply-to` never call the forge: they read `ReviewSession::remote_threads` (+ `replies_supported`), a snapshot that `poll_pr_threads_events` writes after each fully successful thread fetch that passes the PR/head guard. `review comments` lists reply drafts after the line comments, with a `reply_to` object.
- **PR commit scopes and subset diffs.** `:commits all` / `:commits since-review` (actions `CommitsAll`, `CommitsSinceReview`; review metadata gives `pr_last_reviewed_commit_index`) persist the range for the current PR head and reload at once. Inline selection changes are debounced (`pr_range_reload_due_at`, `poll_pr_range_reload_debounce`): do not put synchronous persistence or a forge request back on every selector key. GitHub subset diffs merge both endpoints with `pr.base_sha` through `git merge-tree --write-tree` in a temporary object directory; missing objects give a fetch instruction, not a Compare API fallback. GitLab, Bitbucket and Azure keep upstream's local `run_git_pr_range_diff` (merge-base, remerge for one merge commit).
- **e2e CI skip gate.** `.github/workflows/e2e.yml` sets `E2E_REQUIRE_SKIPS_ZERO` to `1` only when `github.repository == 'agavra/tuicr'` and to `''` in the fork (`run.py` treats any non-empty value as on): the fork has no `site` branch, so `cli/install_script_without_tty` always skips there.
- **Smaller ones.** Normal-mode `s` (`AddSuggestion`) is visual `s` (upstream's `AddRangeSuggestion`, `enter_suggestion_from_visual`) on the cursor line: `enter_suggestion_for_current_line` enters visual mode at the cursor and calls it, so both have upstream's checks and GitLab info string; the fork changes upstream's buffer to `suggestion_buffer` (no empty line above the block, the cursor at the start of the code; `code_fence` is the one fence helper, also for thread suggestion replies and the agent's readable text). `:open-url` opens the PR in the browser (copies the URL when that fails). Markdown rendering of comments, the summary and PR descriptions (`src/ui/markdown.rs`; config `render_markdown`, `:set render-markdown` / `:set no-render-markdown`; the editor always shows source). Config `show_file_line_stats`. PR description selection in single-file view, parallel PR EOF sizes and local blobs for PR EOF gaps: with a checkout, GitHub line counts (`file_line_count`, `file_line_counts`) read only local blobs (a missing blob means no EOF gap, never a network call), and PR EOF gaps are on only when `ForgeBackend::supports_local_eof_gaps()` says so.

## Keeping docs updated

| Document | Update when adding/changing... |
| --- | --- |
| `README.md` | Features list, installation, essential keys, agent integration setup, forge table, critical config, docs index |
| `docs/CONFIG.md` | Any `config.toml` key: a row in Options and a line in Full example (only critical keys also go in `README.md`) |
| `docs/CLI.md` | Any clap flag, subcommand, env var, stderr marker, or exit code |
| `docs/KEYBINDINGS.md` | Any keybinding or `:` command: a row in the pane's key table and the `:` command table, prose for new behaviour |
| `src/ui/help_popup.rs` | Keybindings or commands (`help_text`) |
| `src/ui/status_bar.rs` | Keybindings worth advertising in the per-pane hint line |
| `docs/GITHUB.md` | GitHub PR behaviour: setup, targets, submit events, limitations |
| `docs/FORGES.md` | Forge backend contracts, detection, session/submit rules, F*/G* gotchas |
| `docs/INTERNALS.md` | Subsystem invariants and gotchas (non-forge) |
| `AGENTS.md` | Cross-cutting invariants and general gotchas, repo-managed agent integrations |
| `e2e/COVERAGE.md` | A new e2e scenario area, or closing a listed gap |
| `docs/REVIEW_CLI.md` | `tuicr review` behaviour: `--repo` selector, `active`/`kind`, JSON input and output shapes |
| `docs/LIBRARY.md` | Public library API (`ReviewStore`, `AddCommentRequest`); its Rust blocks compile as doctests |
| `docs/AGENT_ASK.md` | This fork's ask feature: `tuicr where`/`attach`, the ask keys and commands, the answers |

---

## Review Format (for coding agents receiving tuicr output)

A user reviewing your changes with tuicr hands you a Markdown export like:

```markdown
I reviewed your code and have the following comments. Please address them.

Reviewing unstaged changes

Summary: {optional overall notes}

## Local tuicr Comments

1. `src/auth.rs:42` - Magic number should be a named constant
2. `src/api.rs` - Consider adding unit tests
```

Only the numbered comment list is guaranteed: the `[export]` section of `config.toml` can reword or drop the intro line, the `Reviewing …` line, the comment-type legend and either heading ([docs/CONFIG.md](docs/CONFIG.md)). PR mode adds `URL:` and `Head:` lines to the header, and unresolved upstream threads follow under their own heading. Every draft reply to a remote thread is a numbered item; when its thread is in the export, a line `   - draft reply: see local comment #{n}` under the thread points to it, and the thread is shown even when it is resolved or outdated. Submitted (locked) replies are not exported.

Each item is `{n}. **[TYPE]** \`{location}\` - {content}`. The location is `{file}:{line}`, `{file}:{start}-{end}`, old-side (deleted) `{file}:~{line}` or `{file}:~{start}-~{end}`, or `{file}` for a file comment; a comment made against a single commit appends ` (commit {short_sha})`. A draft reply reads `{n}. **[TYPE]** \`{file}:{line}\` (reply to @{author}) - {content}`. Multi-line content and, with `[export] code_context`, a fenced `diff` block of the commented lines follow indented under the item.

`**[TYPE]** ` appears only when the user configured `comment_types` (it is the configured label, and a `Comment types: …` legend line precedes `Summary:`); untyped comments are read on their content. Common types: **[ISSUE]** blocks, fix it; **[SUGGESTION]** implement or say why not; **[NOTE]** answer or acknowledge; **[PRAISE]** needs no action.

Read the whole review, fix issues first, keep to the reviewer's intent, ask when a comment is unclear, and reply by comment number:

```markdown
## Changes Made

### Issues Addressed
- #1 - Extracted magic number to `TOKEN_EXPIRY_SECONDS` constant

### Suggestions Declined
- #2 - Kept current approach because [reason]

### Notes Addressed
- #3 - This approach was chosen for performance reasons
```
