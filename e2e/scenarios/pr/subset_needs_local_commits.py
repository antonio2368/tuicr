#!/usr/bin/env python3
# Fork rule (0de7bea, merge of upstream #1025): with a local checkout, a GitHub PR commit subset is diffed locally
# (both endpoints merged with the base by `git merge-tree`). When the checkout lacks the PR commits, tuicr asks to
# fetch them and does not fall back to the Compare API, whose raw range can include target-branch merges.
from e2e import Scenario, scenario


@scenario
def main(s: Scenario) -> None:
    tui = s.pr_open()  # the fixture checkout has none of the fake PR commits
    tui.keys(";k")
    mark = tui.forge_mark()
    tui.keys("j", "Enter")  # narrow to bbbbbbb (second commit)
    tui.wait_for("missing commits required for this GitHub PR range; fetch")
    tui.forge_reject(r"/compare/", since=mark)
    tui.reject(r"Commit Message \(bbbbbbb\)")
    tui.quit()
