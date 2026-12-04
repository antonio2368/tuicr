#!/usr/bin/env python3
# Covers the fork's review fix RISK-3 (docs/AGENT_ASK.md "Trust and liveness"): a tuicr killed by a signal
# leaves <pid>.json and <pid>.sock, and its pid can be reused by a live process. The socket, not the pid, says
# whether a tuicr runs: `tuicr where` exits 4 (no tuicr runs) instead of 5 (socket failed), a new TUI removes
# the ghost's files at start, and `tuicr where` then finds the live TUI.
import json
import os
import socket

from e2e import Scenario, grep, repos, scenario


@scenario
def main(s: Scenario) -> None:
    repo = repos.empty_repo(s.dir / "repo")
    repos.write(repo / "a.txt", "one\n")
    repos.git(repo, "add", "-A")
    repos.git(repo, "commit", "-qm", "initial")
    repos.write(repo / "a.txt", "two\n")

    # The ghost: the pid is alive (this harness), the socket refuses connects.
    base = s.path_of(s.name) / "home" / ".cache" / "tuicr"
    base.mkdir(parents=True, exist_ok=True)
    base.chmod(0o700)
    pid = os.getpid()
    entry = {
        "pid": pid,
        "name": "ghost",
        "cwd": str(repo),
        "repo_root": str(repo),
        "target": "unstaged changes",
        "socket": str(base / f"{pid}.sock"),  # as an older tuicr wrote it
    }
    (base / f"{pid}.json").write_text(json.dumps(entry))
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.bind(str(base / f"{pid}.sock"))
    sock.close()

    r = s.cli_result("where", cwd=repo)
    assert r.rc == 4, f"a ghost must not count as a running tuicr: rc={r.rc}\n{r.out}"
    assert grep("no tuicr runs", r.out), r.out

    tui = s.start(cwd=repo, keep=True)
    tui.wait_for("Unstaged changes").keys("Enter")
    tui.wait_for("Files · 0/1")
    assert not (base / f"{pid}.json").exists(), "the TUI did not remove the ghost's registry file"
    assert not (base / f"{pid}.sock").exists(), "the TUI did not remove the ghost's socket"

    r = s.cli_result("where", cwd=repo)
    assert r.rc == 0, f"tuicr where: rc={r.rc}\n{r.out}"
    assert grep(r"^tuicr [a-z]+\d* · ", r.out), r.out
    assert grep("unstaged changes", r.out), r.out
    tui.quit()
