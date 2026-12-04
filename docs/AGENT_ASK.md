# Ask the agent from tuicr (`tuicr where`, `<leader>a`)

Local feature of this fork (not for upstream). The user asks a pi session a question about the diff line
under the cursor (or a visual selection) and reads the answer inline in the diff. The agent can also read
where the tuicr cursor is (`tuicr where`). It works like the questions from nvim in nvtour
(`~/projects/nvtour/DESIGN.md` section 16) and uses the same pi bridge
(`~/projects/nvtour/pi/nvtour-bridge.ts`), so a pi session has one name (a star, `vega`) in nvim and in tuicr.

Unix only (`#[cfg(unix)]`); on other systems the feature is absent. All code is in `src/agent/`; the
existing files get small hooks only, so that upstream merges stay easy.

```
 <leader>a ─► tuicr: place, prompt ──unix socket──► pi nvtour-bridge.ts ──► pi.sendUserMessage
     ▲                                (kept open)          │ ask-capture: the assistant text after the marker
     └──── {"event": "started" | "partial" | "answer" | "lost"} ◄─┘

 agent: `tuicr where` ──unix socket──► tuicr <pid>.sock ──► the place snapshot (+ the pi pid = driver)
```

## 1. Directories

- tuicr base: `$XDG_RUNTIME_DIR/tuicr`, else `~/.cache/tuicr` (mode 700).
- Bridge directory (read only): `$XDG_RUNTIME_DIR/nvtour/pi`, else `~/.cache/nvtour/pi`. Each live pi
  session has `<pid>.json` = `{pid, name, session_id, cwd, socket, started}` and `<pid>.sock` there.
- **Trust and liveness** (`registry::live_entries`, one helper for the instances and the bridges): a
  directory is used only when it is a directory of this user with no group or other mode bits
  (`check_private_dir`; else the CLI exits 2 and the ask warns). The socket of `<pid>.json` is always
  `<dir>/<pid>.sock`; the `socket` field of the file is not read. A program is live when a non-blocking
  connect to its socket succeeds (`probe_socket`; a full backlog counts as live), not when its pid is
  alive: a pid can be reused after a kill, and a pid of another PID namespace means nothing here. The
  file name must hold the pid of the file.

## 2. The tuicr ID and the registry

- Only the interactive TUI registers (not `tuicr review ...`, not `tuicr update`).
- **ID:** a bird (`dunlin`; list `BIRDS` in `src/agent/registry.rs`, distinct from the nvim animals, the deck
  plants and the pi stars). The nvtour `WORDS` list has many birds (`heron`, `wren`, `owl`, ...), so `BIRDS`
  has only birds that are not in it. `<base>/names/<bird>` holds `<pid>\n`. The claim holds an exclusive
  `flock` on `<base>/names/.lock` while it checks and writes the name files (written atomically, so a name
  file always has its pid), so two tuicr that start together never get one name. A bird is free when its
  file is missing, holds no pid, or the socket of its pid is dead (`ECONNREFUSED` / `ENOENT`). The socket
  listens before the claim, so a starting instance's name is never free. Start at a random index; after all
  birds, `dunlin2`, ... up to 20 rounds. Release it at exit, under the lock (only when the file still holds
  our pid).
- **Registry:** `<base>/<pid>.json`, written atomically (temp file + rename, mode 600):
  `{pid, name, cwd, repo_root, target, slug, started}`. `cwd` is the process cwd. `repo_root` is the
  directory of the checkout (in PR mode the local checkout path of the forge backend, else
  `vcs_info.root_path`; empty when there is none). `target` is a short text: `unstaged changes`,
  `commits abc1234^..def5678` (the oldest commit is in the range, as in git's `A^..B`; one commit:
  `commit abc1234`), `PR gh:owner/repo/pr/12`, ... `slug` is `App::session_slug()`. Rewrite the file
  when `target`/`slug` change (a PR opened from the selector).
- **Socket:** `<base>/<pid>.sock` (remove an old one first, chmod 600). Remove the socket and the registry
  file at exit (normal exit and panic hook / signal where tuicr already restores the terminal). tuicr has no
  signal handler, so a tuicr killed by a signal leaves its files: at start, remove `<pid>.json`/`<pid>.sock`
  whose socket refuses a connect or is gone (any other error keeps them), and a name of such a pid is free.
- The header shows the ID: ` tuicr dunlin `. `<leader>i` copies `Use tuicr dunlin.` (like `<leader>wi` in
  nvtour), so the user can tell the agent which tuicr to use; exit 3 of the CLI names this key.

## 3. The socket server

A thread with a `UnixListener`. One request per connection: one JSON line in, one JSON line out, close.
Requests over 1 MiB, bad JSON or an unknown `cmd`: `{"ok": false, "code": 2, "error": "..."}`.

- `{"cmd": "ping"}` → `{"ok": true, "name", "pid", "cwd", "repo_root", "target", "slug"}`.
- `{"cmd": "where", "pi": <pid>?}` → `{"ok": true, "name", "pid", "cwd", "repo_root", "target", "slug",
  "mode", "place": <place> | null, "text": <readable text>}`.
  - `pi` (a number, or a string of digits): when `<bridge dir>/<pid>.json` exists, that pi session becomes
    the **driver** (sent to the main thread over a channel; see 6).
- The server never waits for the main loop: the main loop publishes a **snapshot** (`Arc<Mutex<..>>`) of
  `mode`, `place` and `text` after each redraw (it is cheap; the slug is cached until the session fields
  that make it change, as `App::session_slug` opens the repository; build it only when something changed if that is
  easy). The server reads the snapshot.

### Place

Built by one function on `&App` (also used by the ask, section 5). `null` when the cursor is not on a diff
line (overview, file tree focus with no file, commit selector, a modal).

```json
{
  "kind": "cursor" | "selection",
  "file": "src/app.rs", "old_file": "src/old.rs" | null, "status": "modified",
  "side": "new" | "old",
  "start": 120, "end": 124,                 // line numbers on `side`
  "lines": [{"old": 119, "new": 120, "origin": "+" | "-" | " ", "text": "raw source text"}],
  "hunk": {"header": "@@ -110,8 +110,12 @@ fn x", "text": "<the hunk, one line per diff line with its +/-/space prefix>"},
  "comment": {"type": "ISSUE", "author": null, "text": "..."} | null,     // local comment under the cursor
  "thread": {"id": "...", "author": "bob", "path": "...", "line": 12, "text": "first comment + replies"} | null,
  "source": {"kind": "unstaged" | "staged" | "staged_and_unstaged" | "working_tree" | "commits"
                     | "working_tree_and_commits" | "pr" | "piped",
             "commits": ["sha", ...],          // the selected commits, newest first (commit range, PR subset)
             "pr": {"slug", "url", "number", "title", "base_sha", "head_sha"} | null},
  "checkout": "/abs/path" | null
}
```

- Cursor: the diff line under the cursor, including an expanded context line (follow
  `queue_editor_for_focused_item`; `get_line_at_cursor` ignores expanded context). Side: the effective
  cursor side; a context line has both numbers.
- On a local comment or a remote thread row: the place is the line that the comment or thread is on, and
  `comment` / `thread` has it. On a file header: `start`/`end` null, the file only.
- Selection (visual mode): the diff lines of the range, rows that are not diff lines skipped (like
  `enter_suggestion_from_visual`).
- `lines`: at most 200; `hunk.text`: at most 300 lines, a window around the place (the line of the cursor,
  the comment or thread, the first line of a selection; the start of the hunk on a hunk header), with
  `… N earlier lines` before it and `… N more lines` after it.
- `hunk`: the hunk of the line (cursor, comment, thread), the hunk of the first line of a selection, the hunk
  on a hunk header (then `start`/`end` are null as on a file header); null on an expanded context line (it is
  in no hunk). `checkout` is the `repo_root` of the registry.
- `mode` names the input mode (`normal`, `visual`, `command`, `help`, `target selector`, ...); in normal mode
  it names the focused pane when it is not the diff (`file tree`, `comment list`, `commit selector`). The
  file tree on a file gives the file only; on a directory, no place.
- Builder: `agent::place::place(&App) -> Option<Place>`; text: `agent::place::readable_text(&Identity,
  Option<&Place>, mode)`.

### Readable text

```
tuicr dunlin · /home/u/projects/x · PR gh:o/r/pr/12 (head 1a2b3c4, base 9f8e7d6; selected commit 5e6f7a8)
Place: src/app.rs:120-124 (new side, selection)
```diff
+    let x = 1;
 …
```
Hunk @@ -110,8 +110,12 @@ fn x:
```diff
…
```
Thread by @bob on src/app.rs:122: <first lines>
```

The fences are longer than any backtick run in the text. When `place` is null: `Place: none (<mode>)`.
The parentheses after the target hold the PR head and base, and the selected commits when the selection is
a part of the target (`selected commits A^..B`, `selected commit A`; `working tree only` when only the
staged/unstaged rows of a `-r -w` review are picked); no parentheses when there is nothing to add.
The root is `repo_root`; without one (a PR with no local checkout) the first line says `no local checkout`
(never tuicr's cwd or the synthetic `forge:` root). A place that is the file only: `Place: src/app.rs (file, modified)`.
A renamed file adds `; was <old_file>` in the parentheses. A local comment: `Comment (ISSUE) by user: <first
lines>`. A comment or thread text of several lines starts on the next line, at most 20 lines (then `… N
more lines`); `lines` over the limit end with `… N more lines` in the fence.

## 4. CLI: `tuicr where`, `tuicr attach`

- `tuicr where [--id ID] [--json]`: find the instance (below), send `where` with
  `pi = $NVTOUR_PI` (when set and a number), print `text` (or the whole answer with `--json`).
- `tuicr attach [ID]`: find the instance and write the pin; print `attached to tuicr dunlin (<cwd>, <target>)`.
- Choice of the instance: `--id`/`ID` (the bird name); else the pin of the workspace
  (`<base>/pins/<hex sha256 of the absolute cwd>` holds the pid; used only when that instance is alive); else
  the only live instance; else the instances whose `repo_root` or `cwd` contains the cwd of the command,
  the longest one when it is unique (`agent::deepest_containing`, the same helper as rule 3 of the bridge
  choice). A live instance: see "Trust and liveness" in section 1.
- Exit codes: 0 ok; 2 usage, a bad answer (an error or a line that is not JSON) or a base directory that is
  not private; 3 no unique match (stderr lists the live instances `dunlin  <cwd>  <target>` and asks for the
  ID); 4 no tuicr runs (or the given ID is not live); 5 the socket failed after the connect (no answer
  within 3 s, or closed without one).
- `docs/CLI.md` gets rows for both subcommands and the exit codes.

## 5. Ask

- **Keys:** `<leader>a` in normal mode, in every pane (a `Normal` keymap binding): with diff focus (or the
  comment list) the cursor place; in the file tree on a file, the file only (`start`/`end` null); on a
  directory or in the commit selector there is no place (the message below). `a` in visual mode: the
  selection (visual mode ends). `:ask <question>` asks at once about the cursor place; `:ask` alone opens the prompt.
  The place is taken when the key is pressed, before the prompt.
- **Prompt:** a one-line text input in the command line, like `/` search: `ask vega: ` + the text. `Enter`
  sends, `Esc` cancels, an empty text cancels. No place (not on a diff line): message `ask: put the cursor
  on a diff line`.
- **Bridge choice** (`src/agent/bridges.rs`): the live bridges of the bridge directory (section 1). In
  order:
  1. the driver and the pinned bridge (the user picked it), the later one first (a counter);
  2. the only bridge;
  3. the bridge whose `cwd` contains the file of the place (the checkout joined with the path), the longest
     `cwd`; skipped without a local checkout (a PR), as the file then has no path;
  4. else a picker modal: `vega  ~/projects/x` lines in pid order, `j`/`k`, `Enter` picks and pins, `Esc`
     cancels. No bridge: message `ask: no pi session runs (start pi in a terminal)`.
  The prompt is opened after the choice, so that it can show the name.
- **Message** (the user message in pi):

  ```
  [tuicr ask a1b2c3d] <question>

  (The user asked this in tuicr dunlin. The text that you write in the chat is the answer: tuicr shows it
  under the line.)

  <the readable text of section 3>
  ```

  ID: `a` + 6 random hex digits. Paths in the place are relative to the repo root; the first line of the
  readable text gives the root.
- **Send** (`src/agent/ask.rs`): one thread per question. Connect to the bridge socket, write
  `{"cmd": "ask", "args": {"id", "text", "client": "tuicr", "from": "dunlin"}}\n`, then read lines and send
  each one as an event on an `mpsc` channel. The first line is `{"ok": true, "id", "queued"}` or
  `{"ok": false, "error"}`. Then `{"event": "started"}`, `{"event": "partial", "text"}` (the whole answer so
  far), `{"event": "answer", "text"}` or `{"event": "lost", "reason"}`, then the bridge closes. No first line
  within 3 s, a connection error, or an end before `answer`/`lost`: `lost` with the reason. Events after
  `done`/`lost` are ignored.
- `App::poll_ask_events()` in the main loop drains all channels (`while let Ok`), updates the answers,
  rebuilds the annotations when a box changes height, and returns true (redraw) when something changed.
  While a question is open and no event comes, it returns true at most every 500 ms
  (`OPEN_REDRAW_INTERVAL`), so the elapsed time in the box heading moves on without a redraw each
  tick (50 ms); only when the time is on screen: `:answers` is open, or a row of an open question's box is
  in the view (`open_question_on_screen`). Else there is no redraw for the time.
- When an answer is done or lost: message `pi vega answered: <question, cut>` / `pi vega: lost (<reason>)`.
- Code: `src/agent/bridges.rs` (`live_bridges`, `choose` → `Choice::{Bridge, Ambiguous, None}`),
  `src/agent/ask.rs` (`new_question_id`, `message_text`, `spawn_client` → `(Receiver<AskEvent>, Connection)`),
  `src/agent/answers.rs` (the model of section 7 and the `App` methods `ask_at_cursor`, `ask_from_visual`,
  `ask_about`, `poll_ask_events`), `src/agent/ui.rs` (the picker). The modes are `InputMode::AskPrompt`
  (not a modal: `where` still gives the place; mode name `ask`) and `InputMode::AskBridgePicker` (`ask picker`).
- The pinned bridge is `App.agent.pinned = Some(Pick { pid, seq })`, in memory only (a new tuicr starts
  without a pin). A refusal `{"ok": false, "error"}` is `lost` with the reason `refused: <error>`.
  The question is cut to 40 characters in the message.

## 6. The driver

- `tuicr where` from the agent sends the pid of the pi session (`$NVTOUR_PI`, which the bridge sets in pi's
  environment, so the agent's bash commands have it). The server sends it to the main thread; the main
  thread stores it as the driver with the counter. tuicr windows are not started by pi, so this is the way
  tuicr learns which session talks to it.
- Stored as `App.agent.driver = Some(Pick { pid, seq })` (the same type as the pinned bridge); `seq` comes from `AgentState::next_seq()`, the
  counter that the pinned bridge of section 5 also uses, so the later choice wins. Each `where` with a live
  `pi` makes a new choice (a new `seq`), also for the same pid.

## 7. Answers

- `App.agent_answers: Vec<AgentAnswer>`: `{id, question, anchor: {path, line, side, text}, target,
  placement, place_label, bridge: {pid, name, cwd}, state: sending | queued | sent | reading | answering |
  done | lost, text, reason, asked_at}`. In memory only; kept across `:e` and reloads; never in the review session, so never exported,
  submitted or saved. (They are not comments: do not put them in `session.files` or `reply_comments`.)
- The anchor is the last line of the place (`end`) on its side, with the source text of that line
  (`anchor.text`); a place without lines (the file only, a hunk header) has `line: None` and the side `new`.
  `target` is `place::target_key` at the question: the checkout, the target text, the PR head and base, and
  the selected commits.
- **Placement** (`Placement`, set for each answer at each build of the annotations,
  `App::prepare_answer_index`): `Inline` when the target key is the same and the diff has the anchor line
  (in a hunk or expanded context) with the same text (a file-only answer: the same target is enough);
  `NotInDiff` when the diff has no such line; `Changed` when the target key differs (another target, a new
  PR head, another commit selection) or the line has another text (`:e` or the diff watch moved the lines).
  Only `Inline` answers get a box, so a box never shows under the wrong line; the others are only in
  `:answers`, marked `not shown in the diff` or `not shown, the diff changed`. Back on the target (and the
  text) of the question, the box comes back. `AgentAnswer::apply` ignores events after `done`/`lost`.
  `App::remove_agent_answer(id)` / `App::clear_agent_answers()` drop answers; dropping an open question closes
  its connection (the bridge sees the close). `App::agent_answers_changed()` is the hook for a change of the
  answers (added, removed, new state or text): it rebuilds the annotations when needed (see Rebuild).
- Phase B1 (done): sections 5 and the model above. Phase B2 (done): the inline box, the navigator rows, the
  keys on a box and `:answers` below (`src/agent/answer_box.rs`, `src/agent/answers_view.rs`).
- **Inline box** after the anchor line (the last line of the place), after the local comments and the remote
  threads of that line: a heading `🧭 vega · 12:04 · <state> <m:ss>` (the state and the time since the
  question while it is open, for example `reading 0:42`; no state when done; `lost: <reason>` when lost), the
  question as `> ` lines, then the answer rendered as markdown (`ui::markdown::render`, when
  `render_markdown`; else plain, word-wrapped), the text so far with ` …` while it comes. The box has the
  comment-box frame (`╭── … ╮`, `│`, `╰…╯`) in the colour of the comment boxes
  (`styles::comment_border_style`); the heading of a lost answer is `message_warning_fg`. The rows are
  pre-wrapped to the comment width (from 20 cells on every row fits, below that the height paths measure
  them).
- **Row cache:** the rows after the heading (they do not depend on the time) are built once per width and
  markdown mode and kept on the answer (`answer_box::BoxCache` in `AgentAnswer::box_cache`):
  `AgentAnswer::apply` drops them when an event changes the text or the state, `App::set_theme` when the
  theme changes. The heading is built at each draw. So the row counts of the height paths (each cursor move,
  each frame, each event) do not render markdown again.
- **Placement:** `AnnotatedLine::AgentAnswerLine { file_idx, answer_idx, row }`. `App::agent_answer_index`
  maps each anchor to its boxes and their row counts; the annotation builder, both renderers and
  `file_render_body_height` ask it. A box goes after a rendered row (a diff line, a side-by-side row or an
  expanded context line) when the row has the anchor's number on the anchor's side: a row gets the old-side
  answers of its old number and the new-side answers of its new number, in answer order, after every
  comment and thread of the row (a side-by-side pair row holds the deleted and the added line, so their
  boxes share the row). A file-only answer goes after the file comments of its file.
- An answer whose anchor is not rendered (not `Inline`, or its file is hidden by a filter or collapsed as
  reviewed): no box, only in `:answers` (marked as above).
- **Rebuild:** `App::agent_answers_changed()` rebuilds the annotations only when an answer was added or
  removed (the IDs of the last build, `agent.answer_ids`), or a box that is rendered (an `AgentAnswerLine`
  in the annotations) has another row count now; a change inside a box is only drawn again, and a box that
  is not rendered (not `Inline`, or in a collapsed or hidden file) never rebuilds. The rebuild keeps the cursor,
  the top row of the view and a visual selection on the same logical rows (answer rows by answer ID and
  row; a removed row maps to the nearest row above it), so a box that grows above the cursor does not
  move it.
- **Comment navigator:** one row per rendered box (`🧭` + the question, cut to 40), selecting it jumps to the
  box.
- **Keys on a box:** `y` and `Y` copy the answer (on a box `y` does not export the review); `dd` removes the
  answer (an open question: close its connection); `i` says the answer is read only; `c`/`s` do nothing
  there (no diff line); `<leader>a` asks about the anchor place again.
- `:answers` opens a full list (like `:summary`, `InputMode::Answers`): per answer the heading, the place,
  the question and the first 3 lines of the answer; `j`/`k` select, `g`/`G` first/last, the mouse wheel,
  `Ctrl-d`/`Ctrl-u` and `Ctrl-f`/`Ctrl-b`/`PageDown`/`PageUp` scroll (the selection moves to an answer in the
  view when it leaves it), `Enter` jumps to the
  box (when it is not rendered the list stays with the warning `answer not shown in the diff: <place>` or
  `answer not shown, the diff changed: <place>`; in
  single-file view it first goes to the answer's file), `d` removes, `Esc`/`q` closes. `:answers clear`
  removes all (`Removed N answers`).
- Help popup, `docs/KEYBINDINGS.md`, `README.md` and `AGENTS.md` list the keys, the commands and the module.
