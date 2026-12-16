"""Puts the agent's repo back on the task's own branch after a turn that could also commit
on shared pull requests' branches (shared_prs.rs), and prints where every branch ended up.

Changes left uncommitted on another branch are committed there. A merge or rebase left
with conflicts is undone, so conflict markers are never committed.

Usage: repo own_branch shared_branch...
"""
import json, os, subprocess, sys

repo, own, *shared = sys.argv[1:]
os.chdir(repo)


def run(*args):
    return subprocess.run(["git", *args], capture_output=True, text=True, errors="replace")


def git(*args):
    p = run(*args)
    if p.returncode != 0:
        raise SystemExit(f"git {args[0]} failed: {p.stderr.strip()}")
    return p.stdout.strip()


def current():
    return run("symbolic-ref", "--short", "-q", "HEAD").stdout.strip()


def in_git_dir(name):
    return os.path.exists(git("rev-parse", "--git-path", name))


out = {"unfinished": None, "stray": [], "heads": {}, "error": None}

if current() != own:
    rebasing = in_git_dir("rebase-merge") or in_git_dir("rebase-apply")
    if rebasing or git("ls-files", "-u"):
        for op in ("merge", "rebase", "cherry-pick", "revert"):
            run(op, "--abort")
        git("reset", "-q", "--hard")
        out["unfinished"] = current() or "HEAD"

if current() != own:
    git("add", "-A")
    merging = in_git_dir("MERGE_HEAD")
    if merging or run("diff", "--cached", "--quiet").returncode != 0:
        message = ["--no-edit"] if merging else ["-m", "Update the pull request"]
        git("commit", "-q", "--no-verify", *message)
    back = run("checkout", "-q", own)
    if back.returncode != 0:
        out["error"] = back.stderr.strip() or "git checkout failed"

prefix = "refs/heads/"
for line in git("for-each-ref", "--format=%(objectname) %(refname)", prefix).splitlines():
    oid, ref = line.split(" ", 1)
    out["heads"][ref[len(prefix):]] = oid

known = [prefix + b for b in (own, *shared) if b in out["heads"]]
for branch in out["heads"]:
    if branch != own and branch not in shared:
        if git("rev-list", "-n1", prefix + branch, "--not", "--remotes", *known):
            out["stray"].append(branch)

print(json.dumps(out))
