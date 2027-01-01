#!/usr/bin/env python3
"""Print the Cargo version if it is newer than the published v-prefixed tags on stdin."""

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


if __name__ == "__main__":
    manifest = Path(__file__).resolve().parent.parent / "Cargo.toml"
    with manifest.open("rb") as file:
        version = tomllib.load(file)["package"]["version"]
    if release := release_version(version, map(str.strip, sys.stdin)):
        print(release)
