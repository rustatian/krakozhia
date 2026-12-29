#!/usr/bin/env python3
"""Validate review-skills/manifest.json and check upstream version provenance."""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path

MAX_GLOBAL_RULES_BYTES = 24_000
SKIP_DIRS_ANY_DEPTH = {".git"}
SKIP_ROOT_DIRS = {".github"}
SKIP_FILES_ANY_DEPTH = {".DS_Store", "Thumbs.db"}
SKIP_ROOT_FILES = {"CHANGELOG.md"}
SKIP_EXTS = {".png", ".jpg", ".jpeg", ".gif", ".webp", ".ico"}
IGNORED_ROOT_ENTRIES = {
    "manifest.json",
    "GLOBAL_RULES.md",
    "sync.sh",
    "check_upstream.py",
    "test_check_upstream.py",
    "__pycache__",
}


@dataclass(frozen=True)
class GhQueryResult:
    data: dict[str, object] | list[object] | None = None
    error: str | None = None


@dataclass
class ProvenanceSummary:
    ok: int = 0
    stale: int = 0
    skipped: int = 0
    errors: int = 0


def compute_dir_hash(root: Path) -> str:
    """Compute the deterministic review-skill-v1 SHA-256 hash for a directory."""
    resolved = root.resolve()
    records: list[tuple[str, bool, str]] = []
    for cur_root, dirnames, filenames in os.walk(resolved):
        cur_path = Path(cur_root)
        is_skill_root = cur_path == resolved
        dirnames[:] = sorted(
            d
            for d in dirnames
            if d not in SKIP_DIRS_ANY_DEPTH
            and not (is_skill_root and d in SKIP_ROOT_DIRS)
        )
        for fname in sorted(filenames):
            if fname in SKIP_FILES_ANY_DEPTH or (
                is_skill_root and fname in SKIP_ROOT_FILES
            ):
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


def unquote_yaml_scalar(raw: str) -> str | None:
    """Unquote a single- or double-quoted YAML scalar matching Rust validation."""
    if raw.startswith("'"):
        if len(raw) < 2 or not raw.endswith("'"):
            return None
        return raw[1:-1].replace("''", "'")
    if raw.startswith('"'):
        if len(raw) < 2 or not raw.endswith('"'):
            return None
        inner = raw[1:-1]
        out: list[str] = []
        idx = 0
        while idx < len(inner):
            ch = inner[idx]
            idx += 1
            if ch == "\\":
                if idx >= len(inner):
                    return None
                esc = inner[idx]
                idx += 1
                if esc == '"':
                    out.append('"')
                elif esc == "\\":
                    out.append("\\")
                elif esc == "n":
                    out.append("\n")
                elif esc == "t":
                    out.append("\t")
                else:
                    out.append("\\")
                    out.append(esc)
            else:
                out.append(ch)
        return "".join(out)
    return raw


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
            parsed: str | None = " ".join(block)
        else:
            parsed = unquote_yaml_scalar(val)
            if parsed is None:
                return None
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
    trimmed = raw.strip()
    if not trimmed:
        return None
    if trimmed == "$AGENTS_SKILLS":
        return agents_dir
    if trimmed.startswith("$AGENTS_SKILLS/"):
        if agents_dir is None:
            return None
        suffix = trimmed[len("$AGENTS_SKILLS/") :]
        parts = suffix.replace("\\", "/").split("/")
        if any(part == ".." for part in parts):
            return None
        clean_parts = [part for part in parts if part and part != "."]
        return agents_dir.joinpath(*clean_parts) if clean_parts else agents_dir
    if trimmed.startswith("$"):
        return None
    return Path(trimmed)


def load_skill_lock(agents_dir: Path | None) -> dict[str, dict[str, str]]:
    if agents_dir is None:
        return {}
    lock_path = agents_dir.parent / ".skill-lock.json"
    if not lock_path.is_file():
        return {}
    data = json.loads(lock_path.read_text(encoding="utf-8"))
    skills = data.get("skills", {})
    return skills if isinstance(skills, dict) else {}


def query_gh_json(endpoint: str) -> GhQueryResult:
    try:
        proc = subprocess.run(
            ["gh", "api", endpoint],
            capture_output=True,
            text=True,
            check=False,
        )
    except OSError as err:
        return GhQueryResult(error=str(err))
    if proc.returncode != 0:
        detail = proc.stderr.strip() or f"gh api exited with code {proc.returncode}"
        return GhQueryResult(error=detail)
    try:
        parsed = json.loads(proc.stdout)
    except json.JSONDecodeError as err:
        return GhQueryResult(error=f"invalid JSON from gh api: {err}")
    if not isinstance(parsed, (dict, list)):
        return GhQueryResult(error="unexpected JSON payload type from gh api")
    return GhQueryResult(data=parsed)


def is_non_empty_str(value: object) -> bool:
    return isinstance(value, str) and bool(value.strip())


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
        if not is_non_empty_str(name):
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
        if not isinstance(upstream, dict):
            errors.append(f"missing or invalid upstream metadata for {name}")
            continue
        kind = upstream.get("kind")
        if kind == "local-dir":
            if not is_non_empty_str(upstream.get("source_dir")):
                errors.append(f"local-dir entry {name} missing source_dir")
            if not is_non_empty_str(upstream.get("source_sha256")):
                errors.append(f"local-dir entry {name} missing source_sha256")
        elif kind == "github":
            if not is_non_empty_str(upstream.get("repo")):
                errors.append(f"github entry {name} missing repo")
            if not is_non_empty_str(upstream.get("commit")):
                errors.append(f"github entry {name} missing commit")
        elif kind == "go-module-cli":
            if not is_non_empty_str(upstream.get("repo")):
                errors.append(f"go-module-cli entry {name} missing repo")
            if not is_non_empty_str(upstream.get("commit")):
                errors.append(f"go-module-cli entry {name} missing commit")
            if not is_non_empty_str(upstream.get("version")):
                errors.append(f"go-module-cli entry {name} missing version")
        else:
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
) -> ProvenanceSummary:
    agents_dir = resolve_agents_skills_dir()
    lock_entries = load_skill_lock(agents_dir)
    summary = ProvenanceSummary()
    skills = manifest.get("skills", [])
    if not isinstance(skills, list):
        return summary

    for entry in skills:
        name = entry["name"]
        upstream = entry["upstream"]
        kind = upstream["kind"]
        if kind == "local-dir":
            src_raw = str(upstream.get("source_dir", "")).strip()
            expected = str(upstream.get("source_sha256", "")).strip()
            src_path = expand_source_dir(src_raw, agents_dir)
            if not src_raw or src_path is None or not src_path.is_dir():
                print(f"SKIPPED    {name}: source not present ({src_raw})")
                summary.skipped += 1
                continue
            actual = compute_dir_hash(src_path)
            if actual == expected:
                print(f"UP-TO-DATE {name}: local sha256 matches ({actual[:12]})")
                summary.ok += 1
            else:
                print(
                    f"STALE      {name}: local sha256 changed "
                    f"(manifest={expected[:12]} local={actual[:12]})"
                )
                summary.stale += 1
            continue

        repo = str(upstream.get("repo", "")).strip()
        pinned = str(upstream.get("commit", "")).strip()
        if remote:
            if not repo:
                print(f"ERROR      {name}: missing repo for remote check", file=sys.stderr)
                summary.errors += 1
                continue
            if kind == "go-module-cli":
                want_ver = str(upstream.get("version", "")).strip()
                res = query_gh_json(f"repos/{repo}/releases/latest")
                if res.error is not None:
                    print(
                        f"ERROR      {name}: release lookup failed ({res.error})",
                        file=sys.stderr,
                    )
                    summary.errors += 1
                    continue
                if not isinstance(res.data, dict) or not is_non_empty_str(
                    res.data.get("tag_name")
                ):
                    print(
                        f"ERROR      {name}: release response missing tag_name",
                        file=sys.stderr,
                    )
                    summary.errors += 1
                    continue
                got_ver = str(res.data["tag_name"])
                if got_ver == want_ver:
                    print(f"UP-TO-DATE {name}: release {got_ver}")
                    summary.ok += 1
                else:
                    print(
                        f"STALE      {name}: release changed "
                        f"(manifest={want_ver} upstream={got_ver})"
                    )
                    summary.stale += 1
                continue

            res = query_gh_json(f"repos/{repo}/commits?per_page=1")
            if res.error is not None:
                print(
                    f"ERROR      {name}: commit lookup failed ({res.error})",
                    file=sys.stderr,
                )
                summary.errors += 1
                continue
            if (
                not isinstance(res.data, list)
                or not res.data
                or not isinstance(res.data[0], dict)
                or not is_non_empty_str(res.data[0].get("sha"))
            ):
                print(
                    f"ERROR      {name}: commit response missing sha",
                    file=sys.stderr,
                )
                summary.errors += 1
                continue
            head_sha = str(res.data[0]["sha"])
            if head_sha == pinned:
                print(f"UP-TO-DATE {name}: {repo}@{pinned[:12]}")
                summary.ok += 1
            else:
                print(
                    f"STALE      {name}: {repo} moved "
                    f"(manifest={pinned[:12]} upstream={head_sha[:12]})"
                )
                summary.stale += 1
            continue

        lock_info = lock_entries.get(name)
        lock_commit = (
            str(lock_info.get("commit", "")) if isinstance(lock_info, dict) else ""
        )
        note = f" (lock={lock_commit[:12]})" if lock_commit else ""
        print(f"PINNED     {name}: {repo}@{pinned[:12]}{note}")
        summary.ok += 1

    return summary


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
    summary = check_provenance(manifest, args.remote)
    print(
        f"Summary: ok={summary.ok} stale={summary.stale} "
        f"skipped={summary.skipped} errors={summary.errors}"
    )
    return 1 if (summary.stale or summary.errors) else 0


if __name__ == "__main__":
    raise SystemExit(main())
