#!/usr/bin/env python3
# Covers the fork's review fix "make normal `s` and visual `s` the same": both open a suggestion through one
# function. Visual `s` now has no empty line above the block and the cursor at the start of the code (typed text
# lands in the code), and normal `s` refuses an old-side (deleted) line with visual `s`'s warning instead of
# opening a suggestion of the deleted text.
from e2e import Scenario, repos, scenario

OLD = """fn main() {
    let a = 1;
    println!("{a}");
}
"""

NEW = """fn main() {
    let a = 2;
    println!("{a}");
}
"""


@scenario
def main(s: Scenario) -> None:
    repo = repos.empty_repo(s.dir / "repo")
    repos.write(repo / "main.rs", OLD)
    repos.git(repo, "add", "-A")
    repos.git(repo, "commit", "-qm", "initial")
    repos.write(repo / "main.rs", NEW)

    tui = s.start(cwd=repo, keep=True)
    tui.wait_for("Unstaged changes").keys("Enter")
    tui.wait_for("Files · 0/1")

    # Normal `s` on the deleted line: the warning of visual `s`, no comment box.
    tui.cursor_on(r"let a = 1;")
    tui.keys("s").settle()
    tui.wait_for("Suggestions can only replace lines on the new side of the diff")
    tui.reject("^ COMMENT ")

    # Visual `s` on the added line: the cursor is at the start of the code.
    tui.cursor_on(r"let a = 2;")
    tui.keys("v", "s").wait_for("^ COMMENT ")
    tui.type("X").keys("Enter")
    visual = "```suggestion\nX    let a = 2;\n```"
    tui.wait_saved_comment(visual)

    # Normal `s` on the same line gives the same buffer.
    tui.keys("s").wait_for("^ COMMENT ")
    tui.type("Y").keys("Enter")
    tui.wait_saved_comment("```suggestion\nY    let a = 2;\n```")

    comments = [c["content"] for f in s.session()["files"].values() for cs in f["line_comments"].values() for c in cs]
    assert sorted(comments) == sorted([visual, "```suggestion\nY    let a = 2;\n```"]), comments
    tui.quit()
