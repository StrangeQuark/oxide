#!/usr/bin/env python3
"""Plan a release or synchronize the workspace package's lockfile version."""

import argparse
import re
import sys
import tomllib
from pathlib import Path


def precedence(version):
    match = re.fullmatch(
        r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
        r"(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?"
        r"(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?",
        version,
    )
    if not match:
        return None
    major, minor, patch, pre = match.groups()
    identifiers = []
    for identifier in pre.split(".") if pre else ():
        if identifier.isdecimal():
            if len(identifier) > 1 and identifier.startswith("0"):
                return None
            identifiers.append((0, int(identifier)))
        else:
            identifiers.append((1, identifier))
    return int(major), int(minor), int(patch), pre is None, tuple(identifiers)


def release_version(version, tags):
    candidate = precedence(version)
    if candidate is None:
        raise ValueError(f"Invalid Cargo package version: {version!r}")
    for tag in tags:
        if tag.startswith("v"):
            previous = precedence(tag[1:])
            if previous is not None and previous >= candidate:
                return None
    return version


def sync_lock_version(lock, name, version):
    packages = tomllib.loads(lock)["package"]
    (index,) = (
        index
        for index, package in enumerate(packages, 1)
        if package["name"] == name and "source" not in package
    )
    old_version = packages[index - 1]["version"]
    if old_version == version:
        return lock

    separator = "\n[[package]]\n"
    sections = lock.split(separator)
    old_header = f'name = "{name}"\nversion = "{old_version}"\n'
    if len(sections) != len(packages) + 1 or not sections[index].startswith(old_header):
        raise ValueError("Unexpected Cargo.lock layout. Run cargo check to refresh it.")
    new_header = f'name = "{name}"\nversion = "{version}"\n'
    sections[index] = new_header + sections[index][len(old_header):]
    return separator.join(sections)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sync-lock-version", action="store_true")
    args = parser.parse_args()
    root = Path(__file__).resolve().parent.parent
    with (root / "Cargo.toml").open("rb") as file:
        package = tomllib.load(file)["package"]
    version = package["version"]
    if args.sync_lock_version:
        path = root / "Cargo.lock"
        lock = path.read_text(encoding="utf-8")
        synced = sync_lock_version(lock, package["name"], version)
        if synced != lock:
            path.write_text(synced, encoding="utf-8")
    elif release := release_version(version, map(str.strip, sys.stdin)):
        print(release)
