"""Prints what to commit on a shared pull request's branch to make it match the agent's
local branch (shared_prs.rs). Reads git objects only: the working tree isn't touched.

Usage: repo branch start remote base
  start   the branch's head when the agent got it
  remote  its head on GitHub now; what was pushed there since start is kept
  base    the head of the pull request's base branch when the agent got it
"""
import base64, json, os, subprocess, sys

repo, branch, start, remote, base = sys.argv[1:]
os.chdir(repo)


def run(*args):
    return subprocess.run(["git", *args], capture_output=True)


def git(*args):
    p = run(*args)
    if p.returncode != 0:
        raise SystemExit(f"git {args[0]} failed: {p.stderr.decode(errors='replace').strip()}")
    return p.stdout


def oid(rev):
    return git("rev-parse", "--verify", "--quiet", rev).decode().strip()


def done(status, **fields):
    print(json.dumps({"status": status, **fields}))
    raise SystemExit(0)


head = oid(f"refs/heads/{branch}^{{commit}}")
tree = oid(f"{head}^{{tree}}")

if remote != start:
    # Both sides as children of start, so the merge applies exactly what was pushed since
    # then, even when the agent rebased its branch.
    sides = [
        git("commit-tree", "-p", start, "-m", "side", oid(f"{c}^{{tree}}")).decode().strip()
        for c in (head, remote)
    ]
    merge = run("merge-tree", "--write-tree", *sides)
    if merge.returncode == 1:
        done("conflict")
    if merge.returncode != 0:
        raise SystemExit(f"git merge-tree failed: {merge.stderr.decode(errors='replace').strip()}")
    tree = merge.stdout.decode().splitlines()[0].strip()

# The newest commit of the base branch the agent brought in, unless the PR already has it
merged = run("merge-base", base, head).stdout.decode().strip() or None
if merged and run("merge-base", "--is-ancestor", merged, remote).returncode == 0:
    merged = None

if merged is None and tree == oid(f"{remote}^{{tree}}"):
    done("unchanged")

# Against the base when it was merged in: the rest of the base's changes come with it.
fields = git(
    "diff-tree", "-r", "--raw", "-z", "--no-renames", "--no-abbrev", oid(f"{merged or remote}^{{tree}}"), tree
).split(b"\0")
entries = []
for meta, path in zip(fields[0::2], fields[1::2]):
    _, mode, _, sha, status = meta.decode().lstrip(":").split(" ")
    entry = {"path": path.decode(), "mode": mode}
    if status == "D":
        entry["mode"] = None
    elif mode == "160000":
        entry["sha"] = sha
    else:
        entry["contents"] = base64.b64encode(git("cat-file", "blob", sha)).decode()
    entries.append(entry)

done(
    "changed",
    tree=tree,
    merged=merged,
    subject=git("log", "-1", "--format=%s", head).decode(errors="replace").strip(),
    entries=entries,
)
