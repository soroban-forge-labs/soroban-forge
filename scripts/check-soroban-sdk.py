#!/usr/bin/env python3
"""Fail the nightly SDK check when scaffolding pins an older stable major."""

import argparse
import json
from pathlib import Path
import re
import sys
from urllib.error import URLError
from urllib.request import Request, urlopen

ROOT = Path(__file__).resolve().parents[1]
STABLE = re.compile(r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:\+[0-9A-Za-z.-]+)?")
PIN = re.compile(r'^pub const SOROBAN_SDK_VERSION:\s*&str\s*=\s*"([^"]+)";', re.MULTILINE)


def pinned_version(source):
    matches = PIN.findall(source)
    if len(matches) != 1 or not STABLE.fullmatch(matches[0]):
        raise ValueError("expected one stable SOROBAN_SDK_VERSION constant in scaffold source")
    return matches[0]


def latest_stable(metadata):
    if not isinstance(metadata, dict) or not isinstance(metadata.get("versions"), list):
        raise ValueError("crates.io response must contain a versions array")
    candidates = []
    for version in metadata["versions"]:
        if (not isinstance(version, dict) or not isinstance(version.get("num"), str)
                or not isinstance(version.get("yanked"), bool)):
            raise ValueError("invalid crates.io version record")
        match = STABLE.fullmatch(version["num"])
        if match and not version["yanked"]:
            candidates.append((tuple(map(int, match.groups())), version["num"]))
    if not candidates:
        raise ValueError("crates.io returned no stable, non-yanked soroban-sdk release")
    return max(candidates)[1]


def check_major(pinned, latest):
    if int(latest.split(".")[0]) > int(pinned.split(".")[0]):
        raise ValueError(
            f"soroban-sdk {latest} is a newer stable major than scaffold default {pinned}. "
            "Review SDK compatibility and update SOROBAN_SDK_VERSION in crates/scaffold/src/lib.rs."
        )


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=ROOT / "crates/scaffold/src/lib.rs")
    parser.add_argument("--metadata", type=Path, help="read a crates.io JSON fixture instead of the network")
    parser.add_argument("--github-output", type=Path, help="append the selected version to GITHUB_OUTPUT")
    args = parser.parse_args(argv)
    try:
        pinned = pinned_version(args.source.read_text(encoding="utf-8"))
        if args.metadata:
            metadata = json.loads(args.metadata.read_text(encoding="utf-8"))
        else:
            request = Request("https://crates.io/api/v1/crates/soroban-sdk", headers={
                "User-Agent": "soroban-forge-sdk-check (https://github.com/soroban-forge-labs/soroban-forge)",
            })
            with urlopen(request, timeout=30) as response:
                metadata = json.load(response)
        latest = latest_stable(metadata)
        check_major(pinned, latest)
        if args.github_output:
            with args.github_output.open("a", encoding="utf-8") as output:
                output.write(f"version={latest}\n")
        print(f"Scaffold default: {pinned}; latest stable non-yanked soroban-sdk: {latest}")
        return 0
    except (OSError, URLError, ValueError) as error:
        print(f"SDK version check failed: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
