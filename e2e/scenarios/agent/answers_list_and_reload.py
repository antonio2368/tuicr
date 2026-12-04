#!/usr/bin/env python3
# Covers the fork's review fixes of the ask feature (docs/AGENT_ASK.md section 7), with a fake pi bridge:
# - BUG-2: in `:answers` the mouse wheel and Ctrl-d scroll the list (before, the handler sent them to the list,
#   which ignored them);
# - RISK-1: after `:e` with lines added above the anchor line, a box is not shown under the wrong line; the list
#   says "not shown, the diff changed".
# The name is short: the socket paths under the scratch dir must fit in 108 bytes.
import json
import os
import socket
import threading
from pathlib import Path

from e2e import Scenario, repos, scenario

OLD = "".join(f"line {n}\n" for n in range(1, 21))
NEW = OLD.replace("line 10\n", "line 10 changed\n")
# `:e` after a line was added at the top: `line 10 changed` is line 11 now, line 10 is `line 9`.
SHIFTED = "line 0\n" + NEW

ANSWER = "\n\n".join(f"answer part {n}" for n in range(1, 9))


def serve(sock: socket.socket) -> None:
    """A pi bridge: one request per connection; an `ask` gets the answer at once."""
    while True:
        try:
            conn, _ = sock.accept()
        except OSError:
            return
        with conn:
            line = conn.makefile("r").readline()
            if not line:  # the liveness probe of tuicr
                continue
            request = json.loads(line)
            reply = [
                {"ok": True, "id": request["args"]["id"], "queued": False},
                {"event": "started"},
                {"event": "answer", "text": ANSWER},
            ]
            conn.sendall("".join(json.dumps(r) + "\n" for r in reply).encode())


def fake_bridge(home: Path, cwd: Path) -> socket.socket:
    pi = home / ".cache" / "nvtour" / "pi"
    pi.mkdir(parents=True, exist_ok=True)
    for d in (home / ".cache", home / ".cache" / "nvtour", pi):
        d.chmod(0o700)
    pid = os.getpid()
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.bind(str(pi / f"{pid}.sock"))
    sock.listen(16)
    info = {
        "pid": pid,
        "name": "vega",
        "session_id": "s1",
        "cwd": str(cwd),
        "socket": str(pi / f"{pid}.sock"),  # as nvtour-bridge.ts writes it (tuicr does not read it)
        "started": "2026-01-01T00:00:00Z",
    }
    (pi / f"{pid}.json").write_text(json.dumps(info))
    threading.Thread(target=serve, args=(sock,), daemon=True).start()
    return sock


@scenario
def main(s: Scenario) -> None:
    repo = repos.empty_repo(s.dir / "repo")
    repos.write(repo / "notes.txt", OLD)
    repos.git(repo, "add", "-A")
    repos.git(repo, "commit", "-qm", "initial")
    repos.write(repo / "notes.txt", NEW)
    sock = fake_bridge(s.path_of(s.name) / "home", repo)
    s.on_exit(sock.close)

    tui = s.start(cwd=repo, keep=True)
    tui.wait_for("Unstaged changes").keys("Enter")
    tui.wait_for("Files · 0/1")
    tui.cursor_on(r"line 10 changed")
    # Enough answers for a list longer than the screen.
    for n in range(1, 9):
        tui.cmd(f"ask question {n}").wait_for(f"pi vega answered: question {n}")
    tui.wait_for("answer part 8")

    tui.cmd("answers").wait_for("Answers from pi")
    tui.wait_for(r"1\. 🧭")
    # The wheel over the list (SGR button 65: wheel down).
    for _ in range(4):
        tui.type("\x1b[<65;80;20M")
    tui.wait_gone(r"1\. 🧭")
    before = tui.screen()
    tui.keys("C-d").wait_screen_change(before)
    tui.keys("g").wait_for(r"1\. 🧭")
    tui.keys("Escape").wait_gone("Answers from pi")

    # `:e` with a line added at the top: line 10 of the new side is another line now.
    repos.write(repo / "notes.txt", SHIFTED)
    tui.cmd("e").wait_for("line 0")
    tui.wait_gone("answer part 1")
    tui.cmd("answers").wait_for("Answers from pi")
    tui.wait_for(r"notes\.txt:10 \(not shown, the diff changed\)")
    tui.keys("Escape").quit()
