#!/usr/bin/env python3
"""Compute the next SemVer version for QnapMediaHub from Git tags and commits.

Rules:
- If --override-version is provided, use it (strictly validated).
- If --ref-type tag is provided, use --ref-name without leading 'v'.
- Otherwise (main branch push / dispatch):
  - Find the highest Git tag matching ^vMAJOR.MINOR.PATCH$.
  - If none exists yet, emit 1.0.0 (tag v1.0.0, bump=initial).
  - Else inspect commit subjects/bodies in <last_tag>..HEAD:
    - Any BREAKING CHANGE footer or `type!:` / `type(scope)!:` subject -> major + 1
    - Any `feat:` / `feat(scope):` subject -> minor + 1
    - Any other commit -> patch + 1
  - If there are no new commits since <last_tag>, mark should_publish=false.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
import tempfile

SEMVER_TAG_RE = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")
OVERRIDE_VER_RE = re.compile(r"^v?(\d+\.\d+\.\d+(?:[.-][0-9A-Za-z._-]+)?)$")
BREAKING_SUBJECT_RE = re.compile(r"^[a-zA-Z]+(?:\([^)]+\))?!:")
FEAT_SUBJECT_RE = re.compile(r"^feat(?:\([^)]+\))?:")


def detect_bump_from_commits(commits: list[tuple[str, str]]) -> str:
    """Return 'major', 'minor', or 'patch' for a non-empty list of (subject, body)."""
    has_feat = False
    for subject, body in commits:
        s = subject.strip()
        b = body or ""
        if (
            BREAKING_SUBJECT_RE.match(s)
            or "BREAKING CHANGE:" in b
            or "BREAKING-CHANGE:" in b
        ):
            return "major"
        if FEAT_SUBJECT_RE.match(s):
            has_feat = True
    return "minor" if has_feat else "patch"


def bump_version(ver: tuple[int, int, int], bump: str) -> tuple[int, int, int]:
    major, minor, patch = ver
    if bump == "major":
        return (major + 1, 0, 0)
    if bump == "minor":
        return (major, minor + 1, 0)
    return (major, minor, patch + 1)


def find_latest_semver_tag(cwd: str) -> tuple[str, tuple[int, int, int]] | None:
    out = subprocess.check_output(["git", "tag", "--list"], cwd=cwd, text=True)
    best: tuple[tuple[int, int, int], str] | None = None
    for line in out.splitlines():
        tag = line.strip()
        m = SEMVER_TAG_RE.match(tag)
        if not m:
            continue
        parsed = (int(m.group(1)), int(m.group(2)), int(m.group(3)))
        if best is None or parsed > best[0]:
            best = (parsed, tag)
    if best is None:
        return None
    return (best[1], best[0])


def read_commits_since(cwd: str, last_tag: str) -> list[tuple[str, str]]:
    out = subprocess.check_output(
        ["git", "log", f"{last_tag}..HEAD", "--format=%s%x1f%b%x1e"],
        cwd=cwd,
        text=True,
    )
    commits: list[tuple[str, str]] = []
    for record in out.split("\x1e"):
        if not record.strip():
            continue
        if "\x1f" in record:
            subj, body = record.split("\x1f", 1)
        else:
            subj, body = record, ""
        commits.append((subj.strip(), body.strip()))
    return commits


def compute_metadata(
    cwd: str,
    event_name: str,
    ref_type: str,
    ref_name: str,
    override_version: str,
    input_publish: bool,
) -> dict[str, str]:
    short_sha = subprocess.check_output(
        ["git", "rev-parse", "--short", "HEAD"], cwd=cwd, text=True
    ).strip()

    ov = override_version.strip()
    if ov:
        m = OVERRIDE_VER_RE.match(ov)
        if not m:
            raise SystemExit(f"Invalid override version: {ov!r}")
        qpkg_ver = m.group(1)
        release_tag = f"v{qpkg_ver}"
        publish = "true" if (event_name == "push" or input_publish) else "false"
        return {
            "qpkg_ver": qpkg_ver,
            "release_tag": release_tag,
            "release_name": f"QnapMediaHub {release_tag}",
            "bump": "override",
            "last_tag": "",
            "short_sha": short_sha,
            "should_publish": publish,
            "publish_release": publish,
            "is_prerelease": "false",
        }

    if ref_type == "tag":
        qpkg_ver = ref_name.lstrip("vV")
        return {
            "qpkg_ver": qpkg_ver,
            "release_tag": ref_name,
            "release_name": f"QnapMediaHub {ref_name}",
            "bump": "tag",
            "last_tag": ref_name,
            "short_sha": short_sha,
            "should_publish": "true",
            "publish_release": "true",
            "is_prerelease": "false",
        }

    latest = find_latest_semver_tag(cwd)
    if latest is None:
        qpkg_ver = "1.0.0"
        release_tag = "v1.0.0"
        bump = "initial"
        last_tag = ""
        has_new_commits = True
    else:
        last_tag, last_ver = latest
        commits = read_commits_since(cwd, last_tag)
        if not commits:
            qpkg_ver = f"{last_ver[0]}.{last_ver[1]}.{last_ver[2]}"
            release_tag = last_tag
            bump = "none"
            has_new_commits = False
        else:
            bump = detect_bump_from_commits(commits)
            nxt = bump_version(last_ver, bump)
            qpkg_ver = f"{nxt[0]}.{nxt[1]}.{nxt[2]}"
            release_tag = f"v{qpkg_ver}"
            has_new_commits = True

    if event_name == "push" and ref_name == "main":
        publish = "true" if has_new_commits else "false"
    elif input_publish:
        publish = "true" if has_new_commits else "false"
    else:
        publish = "false"

    return {
        "qpkg_ver": qpkg_ver,
        "release_tag": release_tag,
        "release_name": f"QnapMediaHub {release_tag}",
        "bump": bump,
        "last_tag": last_tag,
        "short_sha": short_sha,
        "should_publish": "true" if has_new_commits else "false",
        "publish_release": publish,
        "is_prerelease": "false",
    }


def run_self_test() -> None:
    def git(cwd: str, *args: str) -> None:
        subprocess.check_call(
            ["git", *args],
            cwd=cwd,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )

    with tempfile.TemporaryDirectory() as tmp:
        git(tmp, "init", "-b", "main")
        git(tmp, "config", "user.email", "test@example.com")
        git(tmp, "config", "user.name", "Test")
        git(tmp, "commit", "--allow-empty", "-m", "chore: initial commit")

        # 1. No historical tag -> 1.0.0
        m1 = compute_metadata(tmp, "push", "branch", "main", "", False)
        assert (m1["qpkg_ver"], m1["release_tag"], m1["bump"], m1["publish_release"]) == (
            "1.0.0",
            "v1.0.0",
            "initial",
            "true",
        ), m1

        git(tmp, "tag", "v1.0.0")
        # Legacy non-semver tag must be ignored
        git(tmp, "tag", "main-latest")

        # No new commits -> should_publish false
        m_none = compute_metadata(tmp, "push", "branch", "main", "", False)
        assert m_none["should_publish"] == "false" and m_none["publish_release"] == "false", m_none

        # 2. v1.0.0 + fix -> 1.0.1
        git(tmp, "commit", "--allow-empty", "-m", "fix: resolve crash")
        m2 = compute_metadata(tmp, "push", "branch", "main", "", False)
        assert (m2["qpkg_ver"], m2["bump"]) == ("1.0.1", "patch"), m2

        # 3. v1.0.0 + chore -> 1.0.1
        git(tmp, "reset", "--hard", "v1.0.0")
        git(tmp, "commit", "--allow-empty", "-m", "chore: update docs")
        m3 = compute_metadata(tmp, "push", "branch", "main", "", False)
        assert (m3["qpkg_ver"], m3["bump"]) == ("1.0.1", "patch"), m3

        # 4. v1.0.0 + fix + feat(ui) -> 1.1.0
        git(tmp, "commit", "--allow-empty", "-m", "feat(ui): add update page")
        m4 = compute_metadata(tmp, "push", "branch", "main", "", False)
        assert (m4["qpkg_ver"], m4["bump"]) == ("1.1.0", "minor"), m4

        git(tmp, "tag", "v1.1.0")

        # 5. v1.1.0 + feat! -> 2.0.0
        git(tmp, "commit", "--allow-empty", "-m", "feat!: drop old api")
        m5 = compute_metadata(tmp, "push", "branch", "main", "", False)
        assert (m5["qpkg_ver"], m5["bump"]) == ("2.0.0", "major"), m5

        # 6. v1.1.0 + BREAKING CHANGE footer -> 2.0.0
        git(tmp, "reset", "--hard", "v1.1.0")
        git(
            tmp,
            "commit",
            "--allow-empty",
            "-m",
            "refactor: rewrite schema",
            "-m",
            "BREAKING CHANGE: schema changed incompatibly",
        )
        m6 = compute_metadata(tmp, "push", "branch", "main", "", False)
        assert (m6["qpkg_ver"], m6["bump"]) == ("2.0.0", "major"), m6

    print("next-version.py self-test: ALL 6 SCENARIOS PASSED")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--event-name", default=os.environ.get("EVENT_NAME", "push"))
    parser.add_argument("--ref-type", default=os.environ.get("REF_TYPE", "branch"))
    parser.add_argument("--ref-name", default=os.environ.get("REF_NAME", "main"))
    parser.add_argument("--override-version", default=os.environ.get("INPUT_VERSION", ""))
    parser.add_argument("--publish", default=os.environ.get("INPUT_PUBLISH", "false"))
    parser.add_argument("--github-output", default=os.environ.get("GITHUB_OUTPUT", ""))
    args = parser.parse_args()

    if args.self_test:
        run_self_test()
        return

    meta = compute_metadata(
        cwd=os.getcwd(),
        event_name=args.event_name,
        ref_type=args.ref_type,
        ref_name=args.ref_name,
        override_version=args.override_version,
        input_publish=args.publish.strip().lower() == "true",
    )

    if args.github_output:
        with open(args.github_output, "a", encoding="utf-8") as f:
            for k, v in meta.items():
                f.write(f"{k}={v}\n")

    for k, v in meta.items():
        print(f"{k}={v}")


if __name__ == "__main__":
    main()
