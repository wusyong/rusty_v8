"""Writes the files that gclient's hooks would into Chromium's `build`, which
the build reads: `build/config/gclient_args.gni` (the variables V8's DEPS
hands on) and `build/util/LASTCHANGE.committime` (the date the build stamps:
the V8 submodule's commit's). Run from the fork's root; `build.rs` does before
`gn gen`. `build` ignores both files, so its checkout stays as it is."""

import subprocess
import sys
from pathlib import Path


def gn_value(value) -> str:
    if isinstance(value, bool):
        return "true" if value else "false"
    return f'"{value}"'


def read_deps(path: Path) -> dict:
    """V8's DEPS, a Python file by design (gclient runs it alike)."""
    scope: dict = {"Str": str}
    scope["Var"] = lambda name: scope["vars"].get(name, "")
    exec(path.read_text(encoding="utf-8"), scope)
    return scope


def write(path: Path, text: str) -> None:
    """Only when it changes: ninja goes by the file's time."""
    if not path.exists() or path.read_text(encoding="utf-8") != text:
        path.write_text(text, encoding="utf-8", newline="\n")


def main() -> int:
    deps = read_deps(Path("v8/DEPS"))
    args = "".join(f"{name} = {gn_value(deps['vars'][name])}\n" for name in deps["gclient_gn_args"])
    write(Path(deps["gclient_gn_args_file"]), args)
    date = subprocess.run(
        ["git", "-C", "v8", "log", "-1", "--format=%ct"], check=True, capture_output=True, text=True
    ).stdout
    write(Path("build/util/LASTCHANGE.committime"), date)
    return 0


if __name__ == "__main__":
    sys.exit(main())
