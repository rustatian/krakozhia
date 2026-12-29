#!/usr/bin/env python3
"""Validate review-skills/manifest.json and check upstream version provenance."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path

MAX_GLOBAL_RULES_BYTES = 24_000
SKIP_DIRS = {".git", ".github"}
SKIP_FILES = {".DS_Store", "Thumbs.db", "CHANGELOG.md"}
SKIP_EXTS = {".png", ".jpg", ".jpeg", ".gif", ".webp", ".ico"}
IGNORED_ROOT_ENTRIES = {"manifest.json", "GLOBAL_RULES.md", "sync.sh", "check_upstream.py"}


def compute_dir_hash(root: Path) -> str:
    """Compute the deterministic review-skill-v1 SHA-256 hash for a directory."""
    resolved = root.resolve()
    records: list[tuple[str, bool, str]] = []
    for cur_root, dirnames, filenames in os.walk(resolved):
        dirnames[:] = sorted(d for d in dirnames if d not in SKIP_DIRS)
        cur_path = Path(cur_root)
        for fname in sorted(filenames):
            if fname in SKIP_FILES:
                continue
            fpath = cur_path / fname
            if fpath.is_symlink() or not fpath.is_file():
                continue
            if fpath.suffix.lower() in SKIP_EXTS:
                continue
            rel = fpath.relative_to(resolved).as_posix()
            data = fpath.read_bytes()
            sha = hashlib.sha256(data).hexdigest()
            executable = bool(fpath.stat().st_mode & 0o111)
            records.append((rel, executable, sha))
    records.sort(key=lambda item: item[0])
    hasher = hashlib.sha256()
    hasher.update(b"review-skill-v1\n")
    for rel, executable, sha in records:
        marker = b"\0true\0" if executable else b"\0false\0"
        hasher.update(rel.encode("utf-8"))
        hasher.update(marker)
        hasher.update(sha.encode("ascii"))
        hasher.update(b"\n")
    return hasher.hexdigest()


def parse_frontmatter(text: str) -> tuple[str, str] | None:
    """Parse name and description from YAML frontmatter without regexes."""
    normalized = text.lstrip("\ufeff").replace("\r\n", "\n")
    if not normalized.startswith("---\n"):
        return None
    lines = normalized[4:].split("\n")
    header: list[str] = []
    closed = False
    for line in lines:
        if line.rstrip(" \t") == "---":
            closed = True
            break
        header.append(line)
    if not closed:
        return None
    name = ""
    description = ""
    idx = 0
    while idx < len(header):
        line = header[idx]
        idx += 1
        stripped = line.strip()
        if not stripped or stripped.startswith("#") or line[0] in (" ", "\t"):
            continue
        if ":" not in line:
            return None
        key, val = line.split(":", 1)
        key = key.strip()
        val = val.strip()
        if key not in ("name", "description"):
            continue
        if val in (">", ">-", ">+", "|", "|-", "|+"):
            block: list[str] = []
            while idx < len(header):
                nxt = header[idx]
                if not nxt.strip() or nxt[0] in (" ", "\t"):
                    block.append(nxt.strip())
                    idx += 1
                else:
                    break
            parsed = " ".join(block)
        else:
            parsed = val
            if len(parsed) >= 2 and parsed[0] == parsed[-1] and parsed[0] in ("'", '"'):
                parsed = parsed[1:-1]
        if key == "name":
            name = parsed.strip()
        else:
            description = " ".join(parsed.split())
    return (name, description)


def resolve_agents_skills_dir() -> Path | None:
    explicit = os.environ.get("AGENTS_SKILLS", "").strip()
    if explicit:
        return Path(explicit)
    home = os.environ.get("HOME", "").strip()
    if not home:
        return None
    return Path(home) / ".agents" / "skills"


def expand_source_dir(raw: str, agents_dir: Path | None) -> Path | None:
    if raw.startswith("$AGENTS_SKILLS"):
        if agents_dir is None:
            return None
        suffix = raw[len("$AGENTS_SKILLS") :].lstrip("/")
        return agents_dir / suffix if suffix else agents_dir
    return Path(raw)


def load_skill_lock(agents_dir: Path | None) -> dict[str, dict[str, str]]:
    if agents_dir is None:
        return {}
    lock_path = agents_dir.parent / ".skill-lock.json"
    if not lock_path.is_file():
        return {}
    data = json.loads(lock_path.read_text(encoding="utf-8"))
    skills = data.get("skills", {})
    return skills if isinstance(skills, dict) else {}


def query_gh_json(endpoint: str) -> dict[str, object] | list[object] | None:
    proc = subprocess.run(
        ["gh", "api", endpoint],
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        return None
    parsed = json.loads(proc.stdout)
    return parsed if isinstance(parsed, (dict, list)) else None


def verify_manifest(skills_dir: Path) -> tuple[dict[str, object], list[str]]:
    errors: list[str] = []
    manifest_path = skills_dir / "manifest.json"
    if not manifest_path.is_file():
        return {}, [f"missing {manifest_path}"]
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    global_rules_name = manifest.get("global_rules")
    if isinstance(global_rules_name, str) and global_rules_name.strip():
        rules_path = skills_dir / global_rules_name.strip()
        if rules_path.is_symlink() or not rules_path.is_file():
            errors.append(f"global rules must be a regular file: {rules_path}")
        else:
            raw = rules_path.read_bytes()
            if len(raw) > MAX_GLOBAL_RULES_BYTES:
                errors.append(
                    f"{global_rules_name} exceeds {MAX_GLOBAL_RULES_BYTES} bytes ({len(raw)})"
                )
            try:
                raw.decode("utf-8")
            except UnicodeDecodeError:
                errors.append(f"{global_rules_name} is not valid UTF-8")

    skills = manifest.get("skills")
    if not isinstance(skills, list) or not skills:
        errors.append("manifest.json must define a non-empty skills array")
        return manifest, errors

    listed_names: set[str] = set()
    for entry in skills:
        if not isinstance(entry, dict):
            errors.append("manifest skill entry must be an object")
            continue
        name = entry.get("name", "")
        if not isinstance(name, str) or not name:
            errors.append("manifest skill entry missing name")
            continue
        if name in listed_names:
            errors.append(f"duplicate skill entry: {name}")
            continue
        listed_names.add(name)
        entry_dir = skills_dir / name
        skill_md = entry_dir / "SKILL.md"
        if not skill_md.is_file():
            errors.append(f"missing SKILL.md for {name}")
        else:
            fm = parse_frontmatter(skill_md.read_text(encoding="utf-8"))
            if fm is None:
                errors.append(f"invalid frontmatter in {name}/SKILL.md")
            elif fm[0] != name:
                errors.append(f"frontmatter name mismatch for {name}: {fm[0]!r}")
            elif not fm[1]:
                errors.append(f"empty frontmatter description for {name}")
        upstream = entry.get("upstream")
        if not isinstance(upstream, dict) or upstream.get("kind") not in (
            "go-module-cli",
            "github",
            "local-dir",
        ):
            errors.append(f"missing or invalid upstream metadata for {name}")

    for child in sorted(skills_dir.iterdir()):
        if child.name in IGNORED_ROOT_ENTRIES or child.name.startswith("."):
            continue
        if child.is_dir() and child.name not in listed_names:
            errors.append(f"unlisted skill directory in review-skills/: {child.name}")
    return manifest, errors


def check_provenance(
    manifest: dict[str, object],
    remote: bool,
) -> tuple[int, int, int]:
    agents_dir = resolve_agents_skills_dir()
    lock_entries = load_skill_lock(agents_dir)
    ok_count = 0
    stale_count = 0
    skipped_count = 0
    skills = manifest.get("skills", [])
    if not isinstance(skills, list):
        return 0, 0, 0

    for entry in skills:
        name = entry["name"]
        upstream = entry["upstream"]
        kind = upstream["kind"]
        if kind == "local-dir":
            src_raw = str(upstream.get("source_dir", ""))
            expected = str(upstream.get("source_sha256", ""))
            src_path = expand_source_dir(src_raw, agents_dir)
            if src_path is None or not src_path.is_dir():
                print(f"SKIPPED    {name}: source not present ({src_raw})")
                skipped_count += 1
                continue
            actual = compute_dir_hash(src_path)
            if actual == expected:
                print(f"UP-TO-DATE {name}: local sha256 matches ({actual[:12]})")
                ok_count += 1
            else:
                print(
                    f"STALE      {name}: local sha256 changed "
                    f"(manifest={expected[:12]} local={actual[:12]})"
                )
                stale_count += 1
        else:
            repo = str(upstream.get("repo", ""))
            pinned = str(upstream.get("commit", ""))
            lock_info = lock_entries.get(name)
            lock_commit = (
                str(lock_info.get("commit", ""))
                if isinstance(lock_info, dict)
                else ""
            )
            if kind == "go-module-cli" and remote:
                latest_rel = query_gh_json(f"repos/{repo}/releases/latest")
                want_ver = str(upstream.get("version", ""))
                if isinstance(latest_rel, dict) and latest_rel.get("tag_name"):
                    got_ver = str(latest_rel["tag_name"])
                    if got_ver == want_ver:
                        print(f"UP-TO-DATE {name}: release {got_ver}")
                        ok_count += 1
                    else:
                        print(
                            f"STALE      {name}: release changed "
                            f"(manifest={want_ver} upstream={got_ver})"
                        )
                        stale_count += 1
                    continue
            if remote and repo:
                commits = query_gh_json(f"repos/{repo}/commits?per_page=1")
                if isinstance(commits, list) and commits and isinstance(commits[0], dict):
                    head_sha = str(commits[0].get("sha", ""))
                    if head_sha == pinned:
                        print(f"UP-TO-DATE {name}: {repo}@{pinned[:12]}")
                        ok_count += 1
                    else:
                        print(
                            f"STALE      {name}: {repo} moved "
                            f"(manifest={pinned[:12]} upstream={head_sha[:12]})"
                        )
                        stale_count += 1
                    continue
            note = f" (lock={lock_commit[:12]})" if lock_commit else ""
            print(f"PINNED     {name}: {repo}@{pinned[:12]}{note}")
            ok_count += 1

    return ok_count, stale_count, skipped_count


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--verify-only",
        action="store_true",
        help="Validate manifest structure, GLOBAL_RULES.md bounds, and skill frontmatter only.",
    )
    parser.add_argument(
        "--remote",
        action="store_true",
        help="Query GitHub via gh api for newer upstream commits or releases.",
    )
    args = parser.parse_args()
    skills_dir = Path(__file__).resolve().parent
    manifest, errors = verify_manifest(skills_dir)
    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        return 1
    if args.verify_only:
        count = len(manifest.get("skills", []))
        print(f"OK: verified review-skills manifest ({count} skills)")
        return 0
    ok_count, stale_count, skipped_count = check_provenance(manifest, args.remote)
    print(f"Summary: ok={ok_count} stale={stale_count} skipped={skipped_count}")
    return 1 if stale_count else 0


if __name__ == "__main__":
    raise SystemExit(main())
