#!/usr/bin/env python3
"""Fail when a workflow action or Dockerfile base image is not immutable.

#7a supply-chain gate:
  * every `uses:` in `.github/workflows/*.yml` must be a 40-hex commit SHA;
  * every Dockerfile `FROM` must be a `@sha256:` digest (stage aliases are OK);
  * every workflow must grant only `contents: read` at the top level.

Run locally with: python3 scripts/check-pins.py
"""

from __future__ import annotations

import os
import re
import shlex
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WORKFLOWS = sorted((ROOT / ".github" / "workflows").glob("*.y*ml"))
SHA = re.compile(r"@[0-9a-f]{40}$")
DIGEST = re.compile(r"@sha256:[0-9a-f]{64}$")
USES = re.compile(r"\buses:\s*([^\s#]+)")
FROM = re.compile(r"^\s*FROM\s+(.+)$", re.IGNORECASE)
SKIP_DIRS = {"target", "node_modules", ".git", "dist", "vendor"}


def check_workflows() -> list[str]:
    failures: list[str] = []
    for path in WORKFLOWS:
        rel = path.relative_to(ROOT)
        text = path.read_text()
        head = text.split("\njobs:", 1)[0]
        if "permissions:" not in head or "contents: read" not in head:
            failures.append(
                f"{rel}: add a top-level `permissions: contents: read` block"
            )
        for lineno, line in enumerate(text.splitlines(), 1):
            match = USES.search(line)
            if not match:
                continue
            action = match.group(1).strip("\"'")
            if action.startswith("./"):
                continue
            if not SHA.search(action):
                failures.append(
                    f"{rel}:{lineno}: action is not pinned to a commit SHA: {action}"
                )
    return failures


def dockerfiles() -> list[Path]:
    found: list[Path] = []
    for dirpath, dirnames, filenames in os.walk(ROOT):
        # Do not descend into build/cache trees; they can hold millions of
        # files and no source Dockerfiles.
        dirnames[:] = [name for name in dirnames if name not in SKIP_DIRS]
        for name in filenames:
            if name == "Dockerfile" or name.startswith("Dockerfile.") or name.endswith(".Dockerfile"):
                found.append(Path(dirpath) / name)
    return sorted(found)


def check_images() -> list[str]:
    failures: list[str] = []
    for path in dockerfiles():
        rel = path.relative_to(ROOT)
        stages: set[str] = set()
        for lineno, line in enumerate(path.read_text().splitlines(), 1):
            match = FROM.match(line)
            if not match:
                continue
            try:
                tokens = shlex.split(match.group(1).split(" #", 1)[0])
            except ValueError as error:
                failures.append(f"{rel}:{lineno}: cannot parse FROM: {error}")
                continue
            tokens = [token for token in tokens if not token.startswith("--")]
            if not tokens:
                failures.append(f"{rel}:{lineno}: empty FROM")
                continue
            image = tokens[0]
            if image.lower() in stages or image.lower() == "scratch":
                continue
            if not DIGEST.search(image):
                failures.append(
                    f"{rel}:{lineno}: base image is not pinned to a digest: {image}"
                )
            if len(tokens) >= 3 and tokens[1].lower() == "as":
                stages.add(tokens[2].lower())
    return failures


def main() -> int:
    failures = check_workflows() + check_images()
    if failures:
        print("unpinned supply-chain references:", file=sys.stderr)
        for failure in failures:
            print(f"  {failure}", file=sys.stderr)
        return 1
    print(
        f"pins OK: {len(WORKFLOWS)} workflows and {len(dockerfiles())} Dockerfiles"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
