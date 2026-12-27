#!/usr/bin/env python3
"""Tests of `make_crate.py`, in small repositories made for each test: a
fork with a `v8` submodule, tagged as a release.

    python3 machopo/make_crate_test.py [-k NAME]
"""

from __future__ import annotations

import contextlib
import importlib.util
import io
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

_spec = importlib.util.spec_from_file_location("make_crate", Path(__file__).resolve().parent / "make_crate.py")
make_crate = importlib.util.module_from_spec(_spec)
sys.modules[_spec.name] = make_crate
_spec.loader.exec_module(make_crate)

CONFIG = ["-c", "core.autocrlf=false", "-c", "user.name=Test", "-c", "user.email=test@example.com"]
# A submodule from a local path is refused unless allowed (git 2.38).
ALLOW_FILE = {"GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "protocol.file.allow", "GIT_CONFIG_VALUE_0": "always"}


def git(cwd: Path, *args: str) -> str:
    out = subprocess.run(["git", *CONFIG, *args], cwd=cwd, capture_output=True, text=True, env={**os.environ, **ALLOW_FILE})
    if out.returncode != 0:
        raise AssertionError(f"git {' '.join(args)}: {out.stderr}")
    return out.stdout.strip()


def commit(repo: Path, files: dict[str, bytes], message: str) -> str:
    for name, data in files.items():
        (repo / name).parent.mkdir(parents=True, exist_ok=True)
        (repo / name).write_bytes(data)
    git(repo, "add", "-A")
    git(repo, "commit", "-q", "-m", message)
    return git(repo, "rev-parse", "HEAD")


class MakeCrate(unittest.TestCase):
    def setUp(self) -> None:
        scratch = tempfile.TemporaryDirectory(ignore_cleanup_errors=True)
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.v8 = self.root / "v8-upstream"
        self.v8.mkdir()
        git(self.v8, "init", "-q", "-b", "main")
        self.v8_first = commit(self.v8, {"include/v8.h": b"// first\n", "src/big.cc": b"// not wanted\n"}, "V8")
        self.fork = self.root / "fork"
        self.fork.mkdir()
        git(self.fork, "init", "-q", "-b", "machopo")
        git(self.fork, "submodule", "add", "-q", self.v8.as_uri(), "v8")
        commit(
            self.fork,
            {
                "Cargo.toml": b'[package]\nname = "v8"\nlinks = "v8"\n',
                "build.rs": b"fn main() {}\n",
                "src/lib.rs": b"pub fn a() {}\n",
                "tools/run.sh": b"#!/bin/sh\n",
                ".github/workflows/ci.yml": b"on: push\n",
                "machopo/crate-v8-files.txt": b"v8/include/v8.h\n",
            },
            "The fork",
        )
        (self.fork / "tools" / "run.sh").chmod(0o755)
        git(self.fork, "add", "-A")
        git(self.fork, "commit", "-q", "-m", "Executable")
        self.release = git(self.fork, "rev-parse", "HEAD")
        git(self.fork, "tag", "machopo-v1-1")
        # The submodule moves on after the release, in its own repository.
        commit(self.v8, {"include/v8.h": b"// second\n"}, "V8 again")
        self.v8_files = self.fork / "machopo" / "crate-v8-files.txt"
        patcher = mock.patch.object(make_crate, "V8_FILES", self.v8_files)
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_a_crate_holds_the_forks_own_files_and_the_listed_v8_ones(self) -> None:
        # The checkout's submodule moved on, uncommitted in the fork.
        git(self.fork / "v8", "pull", "-q", "origin", "main")
        files = make_crate.crate_files(self.fork, self.release, "machopo-v1-1")
        self.assertEqual(
            sorted(files),
            sorted(
                [
                    "Cargo.toml",
                    "build.rs",
                    "src/lib.rs",
                    "tools/run.sh",
                    "machopo/crate-v8-files.txt",
                    "v8/include/v8.h",
                    "machopo-prebuilt-tag",
                ]
            ),
        )
        # The submodule at the source's commit of it, not its later one.
        self.assertEqual(files["v8/include/v8.h"], ("100644", b"// first\n"))
        self.assertEqual(files["machopo-prebuilt-tag"][1], b"machopo-v1-1\n")
        self.assertEqual(files["tools/run.sh"][0], "100755")

    def test_a_listed_v8_file_that_isnt_there_stops_it(self) -> None:
        self.v8_files.write_text("# a comment\nv8/include/gone.h\n", encoding="utf-8")
        with self.assertRaises(SystemExit) as raised:
            make_crate.crate_files(self.fork, self.release, "machopo-v1-1")
        self.assertIn("include/gone.h", str(raised.exception))

    def test_written_files_keep_their_bytes_and_mode(self) -> None:
        files = make_crate.crate_files(self.fork, self.release, "machopo-v1-1")
        out = self.root / "out"
        make_crate.write_files(files, out)
        self.assertEqual((out / "v8" / "include" / "v8.h").read_bytes(), b"// first\n")
        self.assertTrue(os.access(out / "tools" / "run.sh", os.X_OK))
        self.assertFalse(os.access(out / "src" / "lib.rs", os.X_OK))

    def test_rust_and_docs_past_the_release_go_with_it(self) -> None:
        later = commit(self.fork, {"src/lib.rs": b"pub fn b() {}\n", "README.machopo.md": b"# Fork\n"}, "Rust")
        self.assertEqual(make_crate.past_prebuilt_problems(self.fork, "machopo-v1-1", later), [])

    def test_what_the_prebuilt_holds_past_the_release_doesnt(self) -> None:
        later = commit(self.fork, {"Cargo.toml": b'[package]\nname = "v8"\n', "src/binding.cc": b"//\n"}, "C++")
        problems = make_crate.past_prebuilt_problems(self.fork, "machopo-v1-1", later)
        self.assertEqual(len(problems), 1)
        self.assertIn("Cargo.toml", problems[0])
        self.assertIn("src/binding.cc", problems[0])

    def test_the_submodule_moved_past_the_release_doesnt(self) -> None:
        git(self.fork / "v8", "pull", "-q", "origin", "main")
        later = commit(self.fork, {}, "V8 moves")
        problems = make_crate.past_prebuilt_problems(self.fork, "machopo-v1-1", later)
        self.assertEqual(len(problems), 1)
        self.assertIn("v8", problems[0])

    def test_a_commit_not_past_the_release_doesnt(self) -> None:
        git(self.fork, "switch", "-q", "--orphan", "elsewhere")
        other = commit(self.fork, {"other.rs": b"\n"}, "Elsewhere")
        problems = make_crate.past_prebuilt_problems(self.fork, "machopo-v1-1", other)
        self.assertEqual(len(problems), 1)
        self.assertIn("doesn't descend", problems[0])

    def test_crate_commits_follow_each_other_on_the_branch(self) -> None:
        (self.fork / "src" / "lib.rs").write_bytes(b"work of its own\n")
        files = make_crate.crate_files(self.fork, self.release, "machopo-v1-1")
        first, name = make_crate.commit_files(self.fork, files, self.release, "machopo-v1-1")
        self.assertEqual(name, f"machopo-crate-{self.release[:12]}")
        self.assertEqual(git(self.fork, "rev-parse", "machopo-crate"), first)
        self.assertEqual(git(self.fork, "rev-parse", name), first)
        self.assertEqual(git(self.fork, "rev-list", "--count", first), "1")
        self.assertIn(f"Source: {self.release}", git(self.fork, "log", "-1", "--format=%B", first))
        self.assertEqual(git(self.fork, "show", f"{first}:v8/include/v8.h"), "// first")
        self.assertEqual(git(self.fork, "ls-tree", first, "tools/run.sh").split()[0], "100755")
        self.assertNotIn(".gitmodules", git(self.fork, "ls-tree", "--name-only", first))
        # The checkout's own files and index stay as they were.
        self.assertEqual((self.fork / "src" / "lib.rs").read_bytes(), b"work of its own\n")
        self.assertEqual(git(self.fork, "status", "--porcelain", "--untracked-files=no"), "M src/lib.rs")
        # The same files again: the same commit.
        self.assertEqual(make_crate.commit_files(self.fork, files, self.release, "machopo-v1-1")[0], first)
        later = commit(self.fork, {"src/lib.rs": b"pub fn b() {}\n"}, "Rust")
        files = make_crate.crate_files(self.fork, later, "machopo-v1-1")
        second, _ = make_crate.commit_files(self.fork, files, later, "machopo-v1-1", "only links")
        self.assertEqual(git(self.fork, "rev-parse", f"{second}^"), first)
        self.assertEqual(git(self.fork, "rev-parse", "machopo-crate"), second)
        self.assertIn("Prebuilt unchanged: only links", git(self.fork, "log", "-1", "--format=%B", second))
        self.assertNotIn("Prebuilt unchanged", git(self.fork, "log", "-1", "--format=%B", first))

    def run_main(self, *args: str) -> tuple[int, str]:
        out = io.StringIO()
        with (
            mock.patch.object(make_crate, "ROOT", self.fork),
            mock.patch.object(sys, "argv", ["make_crate.py", *args]),
            contextlib.redirect_stdout(out),
        ):
            return make_crate.main(), out.getvalue()

    def test_a_source_past_what_the_prebuilt_holds_goes_only_when_told_why(self) -> None:
        later = commit(self.fork, {"Cargo.toml": b'[package]\nname = "v8"\nlinks = "v9"\n'}, "links")
        code, out = self.run_main(later, "machopo-v1-1", "--commit")
        self.assertEqual(code, 1, out)
        self.assertNotIn("machopo-crate at", out)
        self.assertEqual(git(self.fork, "branch", "--list", "machopo-crate"), "")
        code, out = self.run_main(later, "machopo-v1-1", "--commit", "--prebuilt-unchanged", "links only")
        self.assertEqual(code, 0, out)
        self.assertIn("going with machopo-v1-1 anyway: links only", out)
        self.assertIn("Prebuilt unchanged: links only", git(self.fork, "log", "-1", "--format=%B", "machopo-crate"))


if __name__ == "__main__":
    unittest.main()
