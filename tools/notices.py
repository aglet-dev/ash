#!/usr/bin/env python3
"""Writes THIRD-PARTY-LICENSES: the licenses of the code that `ash` contains.

With `--check`, only looks whether the file is up to date.
"""

import json
import os
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FILE = os.path.join(ROOT, "THIRD-PARTY-LICENSES")
TARGETS = (
    "aarch64-apple-darwin",
    "aarch64-unknown-linux-musl",
    "x86_64-unknown-linux-musl",
)
# Where a package has the choice, `ash` takes the MIT license.
OTHER_CHOICES = ("APACHE", "UNLICENSE", "COPYING", "COPYRIGHT")
# Code in these folders is only for WebAssembly.
NOT_BUILT = ("wasi-libc", "wasm-stdlib")
# These come without a file, but from the same project as another one.
SAME_AS = {"rquickjs-core": "rquickjs", "Rust standard library": "libc"}
# Only the programs for Linux contain it, and Cargo does not know of it.
MUSL = os.path.join(ROOT, "tools", "musl.txt")

HEAD = """\
ash contains code of the projects below. Each license stands under the names of
those that it is for. tools/notices.py writes this file.
"""


def packages(target):
    """What ends up in the program: no build scripts, macros and tests."""
    command = ["cargo", "metadata", "--locked", "--format-version", "1"]
    command += ["--filter-platform", target]
    data = json.loads(subprocess.check_output(command, cwd=ROOT))
    by_id = {package["id"]: package for package in data["packages"]}
    nodes = {node["id"]: node for node in data["resolve"]["nodes"]}
    found, left = {}, [data["resolve"]["root"]]
    while left:
        key = left.pop()
        package = by_id[key]
        is_macro = any("proc-macro" in target["kind"] for target in package["targets"])
        if key in found or is_macro:
            continue
        found[key] = package
        for dependency in nodes[key]["deps"]:
            if any(kind["kind"] is None for kind in dependency["dep_kinds"]):
                left.append(dependency["pkg"])
    # Those without a source belong to this project.
    return [package for package in found.values() if package["source"]]


def licenses(package):
    folder = os.path.dirname(package["manifest_path"])
    for path, folders, names in os.walk(folder):
        folders[:] = sorted(name for name in folders if name not in NOT_BUILT)
        for name in sorted(names):
            is_license = "LICENSE" in name.upper()
            if is_license and not any(word in name.upper() for word in OTHER_CHOICES):
                with open(os.path.join(path, name), encoding="utf-8") as file:
                    lines = [line.rstrip() for line in file.read().splitlines()]
                yield "\n".join(lines).strip("\n")


def text():
    names = {}
    for package in (package for target in TARGETS for package in packages(target)):
        names[package["name"]] = list(licenses(package))
    with open(MUSL, encoding="utf-8") as file:
        names["musl"] = [file.read().strip("\n")]
    for name, other in SAME_AS.items():
        names[name] = names[other]
    missing = [name for name, found in names.items() if not found]
    if missing:
        sys.exit("no license found for: " + ", ".join(sorted(missing)))
    users = {}
    for name in sorted(names, key=str.lower):
        for license in names[name]:
            users.setdefault(license, []).append(name)
    line = "-" * 79
    parts = [f"{line}\n{', '.join(names)}\n{line}\n\n{license}\n" for license, names in users.items()]
    return "\n".join([HEAD, *parts])


def main():
    new = text()
    if sys.argv[1:] == ["--check"]:
        with open(FILE, encoding="utf-8") as file:
            if file.read() != new:
                sys.exit("THIRD-PARTY-LICENSES is out of date: run tools/notices.py")
        return
    with open(FILE, "w", encoding="utf-8") as file:
        file.write(new)


main()
