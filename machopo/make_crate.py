#!/usr/bin/env python3
"""machopo's crate commits: what Cargo fetches of this fork when machopo
depends on it by git. A commit on the `machopo-crate` branch holds a
`machopo` commit's own files (not its submodules, nor `.github/` and
`.gitmodules`), the few V8 sources `crate-v8-files.txt` lists, and
`machopo-prebuilt-tag`, the release whose prebuilt V8 it goes with, which
`build.rs` reads. Cargo checks out every submodule of a git dependency, and
V8's and Chromium's are gigabytes the prebuilt V8 doesn't need.

    python3 machopo/make_crate.py SOURCE TAG [--commit]

SOURCE is a commit of `machopo` and TAG a `machopo-v*` release it descends
from, past which it changes nothing the prebuilt V8 holds (only its Rust,
its docs, its CI and what git tracks of the build's own files). Writes the
crate's files into a scratch directory and says where; with `--commit`,
commits them on `machopo-crate` (after the branch's last commit, its only
parent, not `machopo`'s history) and tags the commit
`machopo-crate-<SOURCE, 12 digits>`, for `machopo-crate.yml` to push. The
`v8` submodule must be checked out at SOURCE's commit of it.

Standard library only.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
V8_FILES = Path(__file__).resolve().parent / "crate-v8-files.txt"
TAG_FILE = "machopo-prebuilt-tag"
BRANCH = "machopo-crate"
# What a commit past a release tag may change and still go with its
# prebuilt V8: its Rust and its docs, which a build compiles or reads from
# the source, its CI, which only builds the next release, this folder, and
# what git tracks of the build's own files (`.gitignore`, a `gen/*.sum`
# taken out of the repository). Anything else (the C++ glue, `Cargo.toml`'s
# features, which pick the build of V8, the `v8` submodule) is in the
# prebuilt V8, so it needs a new release.
PAST_PREBUILT = re.compile(r"\.github/.*|machopo/.*|.*\.(rs|md)|\.gitignore|gen/[^/]*\.sum")
# The source's files a crate commit leaves out: its CI (a push of the
# branch would run upstream's workflows) and its submodules' list.
LEFT_OUT = re.compile(r"\.github/.*|\.gitmodules")


def git(cwd: Path, *args: str, env: dict[str, str] | None = None) -> str:
    out = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True, env=env)
    if out.returncode != 0:
        raise SystemExit(f"git {' '.join(args)}: {out.stderr.strip()}")
    return out.stdout.strip()


def blob(cwd: Path, spec: str) -> bytes:
    out = subprocess.run(["git", "cat-file", "blob", spec], cwd=cwd, capture_output=True)
    if out.returncode != 0:
        raise SystemExit(f"no {spec} in {cwd}: {out.stderr.decode(errors='replace').strip()}")
    return out.stdout


def past_prebuilt_problems(repo: Path, tag: str, source: str) -> list[str]:
    """Why `source` can't go with `tag`'s prebuilt V8, if it can't: it
    doesn't descend from the tag, or changes since it what the prebuilt
    holds."""
    ancestor = subprocess.run(["git", "merge-base", "--is-ancestor", tag, source], cwd=repo, capture_output=True)
    if ancestor.returncode != 0:
        return [f"{source[:12]} doesn't descend from the release tag {tag}"]
    changed = git(repo, "diff", "--name-only", tag, source).splitlines()
    beyond = [file for file in changed if not PAST_PREBUILT.fullmatch(file)]
    if beyond:
        return [f"{', '.join(beyond)} changed since {tag}, and its prebuilt V8 holds them: release a new tag"]
    return []


def v8_files() -> list[str]:
    lines = V8_FILES.read_text(encoding="utf-8").splitlines()
    return [line.strip() for line in lines if line.strip() and not line.startswith("#")]


def crate_files(repo: Path, source: str, tag: str) -> dict[str, tuple[str, bytes]]:
    """The crate commit's files, by path: each's mode and bytes. The
    source's own (a submodule's entry is mode 160000, left out), the V8
    sources from the `v8` submodule at the source's commit of it, and the
    release's tag."""
    files: dict[str, tuple[str, bytes]] = {}
    for line in git(repo, "ls-tree", "-r", "--full-tree", source).splitlines():
        info, path = line.split("\t", 1)
        mode, kind, _object = info.split()
        if kind == "blob" and not LEFT_OUT.fullmatch(path):
            files[path] = (mode, blob(repo, f"{source}:{path}"))
    v8_commit = git(repo, "rev-parse", f"{source}:v8")
    for path in v8_files():
        inner = path.removeprefix("v8/")
        files[path] = ("100644", blob(repo / "v8", f"{v8_commit}:{inner}"))
    files[TAG_FILE] = ("100644", f"{tag}\n".encode())
    return files


def write_files(files: dict[str, tuple[str, bytes]], out: Path) -> None:
    for path, (mode, data) in files.items():
        target = out / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        if mode == "100755":
            target.chmod(0o755)


def commit_files(
    repo: Path, files: dict[str, tuple[str, bytes]], source: str, tag: str, unchanged: str = ""
) -> tuple[str, str]:
    """Commits `files` on `BRANCH`, in a scratch index (the checkout's own
    index and files stay as they are), and tags it. The branch's last
    commit is the only parent, if there is one; a commit of the same tree
    as it is that commit itself. Returns the commit and its tag.
    `unchanged` is why the release's prebuilt V8 still goes with a source
    that changed what it holds (`--prebuilt-unchanged`), for the message."""
    name = f"machopo-crate-{source[:12]}"
    with tempfile.TemporaryDirectory() as scratch:
        env = {**os.environ, "GIT_INDEX_FILE": str(Path(scratch) / "index")}
        entries = []
        for path, (mode, data) in sorted(files.items()):
            done = subprocess.run(["git", "hash-object", "-w", "--stdin"], cwd=repo, input=data, capture_output=True)
            if done.returncode != 0:
                raise SystemExit(f"git hash-object {path}: {done.stderr.decode(errors='replace').strip()}")
            entries.append(f"{mode} {done.stdout.decode().strip()}\t{path}")
        indexed = subprocess.run(
            ["git", "update-index", "--add", "--index-info"],
            cwd=repo,
            input="\n".join(entries) + "\n",
            text=True,
            capture_output=True,
            env=env,
        )
        if indexed.returncode != 0:
            raise SystemExit(f"git update-index: {indexed.stderr.strip()}")
        tree = git(repo, "write-tree", env=env)
    parent = git(repo, "rev-parse", "--verify", "--quiet", f"refs/heads/{BRANCH}") if branch_exists(repo) else ""
    if parent and git(repo, "rev-parse", f"{parent}^{{tree}}") == tree:
        commit = parent
    else:
        message = f"Crate of {source[:12]} for {tag}\n\nSource: {source}\nPrebuilt: {tag}\n"
        if unchanged:
            message += f"Prebuilt unchanged: {unchanged}\n"
        commit = git(repo, "commit-tree", tree, *(["-p", parent] if parent else []), "-m", message)
        git(repo, "update-ref", f"refs/heads/{BRANCH}", commit, *([parent] if parent else []))
    git(repo, "tag", "--force", name, commit)
    return commit, name


def branch_exists(repo: Path) -> bool:
    return subprocess.run(
        ["git", "rev-parse", "--verify", "--quiet", f"refs/heads/{BRANCH}"], cwd=repo, capture_output=True
    ).returncode == 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("source", help="the machopo commit")
    parser.add_argument("tag", help="the machopo-v* release whose prebuilt V8 it goes with")
    parser.add_argument("--commit", action="store_true", help=f"commit the files on {BRANCH} and tag the commit")
    parser.add_argument(
        "--prebuilt-unchanged",
        metavar="WHY",
        default="",
        help="go with the release although the source changed what its prebuilt V8 holds, which a person "
        "checked doesn't change the library (as `links` in Cargo.toml); WHY goes in the commit's message",
    )
    args = parser.parse_args()
    source = git(ROOT, "rev-parse", "--verify", f"{args.source}^{{commit}}")
    git(ROOT, "rev-parse", "--verify", f"{args.tag}^{{commit}}")
    problems = past_prebuilt_problems(ROOT, args.tag, source)
    for problem in problems:
        print(problem)
    if problems and not args.prebuilt_unchanged:
        return 1
    if problems:
        print(f"going with {args.tag} anyway: {args.prebuilt_unchanged}")
    files = crate_files(ROOT, source, args.tag)
    out = Path(tempfile.mkdtemp(prefix="machopo-crate-"))
    write_files(files, out)
    print(f"{len(files)} files of {source[:12]} for {args.tag} in {out}")
    if args.commit:
        commit, name = commit_files(ROOT, files, source, args.tag, args.prebuilt_unchanged)
        print(f"{BRANCH} at {commit}, tagged {name}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
