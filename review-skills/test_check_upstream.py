#!/usr/bin/env python3
"""Unit tests for review-skills/check_upstream.py."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import check_upstream  # noqa: E402


def write_skill(root: Path, name: str, description: str = "Skill desc") -> Path:
    skill_dir = root / name
    skill_dir.mkdir(parents=True, exist_ok=True)
    (skill_dir / "SKILL.md").write_text(
        f"---\nname: {name}\ndescription: {description}\n---\nBody\n",
        encoding="utf-8",
    )
    return skill_dir


class CheckUpstreamTest(unittest.TestCase):
    def test_parse_frontmatter_cases(self) -> None:
        cases = [
            (
                "block_scalar",
                "---\nname: demo\ndescription: >\n  Line one.\n  Line two.\n---\nBody\n",
                ("demo", "Line one. Line two."),
            ),
            (
                "single_quoted_escape",
                "---\nname: 'demo'\ndescription: 'It''s valid'\n---\n",
                ("demo", "It's valid"),
            ),
            (
                "double_quoted_escapes",
                '---\nname: "demo"\ndescription: "Say \\"hi\\"\\tand\\nbye \\\\ ok"\n---\n',
                ("demo", 'Say "hi" and bye \\ ok'),
            ),
            (
                "unterminated_single_quote",
                "---\nname: demo\ndescription: 'oops\n---\n",
                None,
            ),
            (
                "unterminated_double_quote",
                '---\nname: demo\ndescription: "oops\n---\n',
                None,
            ),
            (
                "dangling_escape",
                '---\nname: demo\ndescription: "oops\\"\n---\n',
                None,
            ),
            (
                "missing_closing_delim",
                "---\nname: demo\ndescription: ok\n",
                None,
            ),
        ]
        for label, text, expected in cases:
            with self.subTest(label=label):
                self.assertEqual(check_upstream.parse_frontmatter(text), expected)

    def test_compute_dir_hash_skip_rules_and_exec_bit(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "skill"
            root.mkdir()
            (root / "SKILL.md").write_text("base\n", encoding="utf-8")
            base_hash = check_upstream.compute_dir_hash(root)

            # Root .github and CHANGELOG.md are skipped.
            (root / ".github").mkdir()
            (root / ".github" / "ci.yml").write_text("ignored\n", encoding="utf-8")
            (root / "CHANGELOG.md").write_text("ignored\n", encoding="utf-8")
            (root / ".git").mkdir()
            (root / ".git" / "HEAD").write_text("ref\n", encoding="utf-8")
            (root / "icon.png").write_bytes(b"png")
            self.assertEqual(check_upstream.compute_dir_hash(root), base_hash)

            # Nested .github and CHANGELOG.md are hashed (matching walk_skill_dir).
            nested = root / "references" / ".github"
            nested.mkdir(parents=True)
            (nested / "note.md").write_text("kept\n", encoding="utf-8")
            nested_gh_hash = check_upstream.compute_dir_hash(root)
            self.assertNotEqual(nested_gh_hash, base_hash)

            (root / "references" / "CHANGELOG.md").write_text("kept\n", encoding="utf-8")
            nested_cl_hash = check_upstream.compute_dir_hash(root)
            self.assertNotEqual(nested_cl_hash, nested_gh_hash)

            # Executable bit participates in the hash.
            script = root / "run.sh"
            script.write_text("#!/bin/sh\n", encoding="utf-8")
            script.chmod(0o644)
            non_exec_hash = check_upstream.compute_dir_hash(root)
            script.chmod(0o755)
            exec_hash = check_upstream.compute_dir_hash(root)
            self.assertNotEqual(exec_hash, non_exec_hash)

    def test_expand_source_dir_cases(self) -> None:
        agents = Path("/tmp/agents-skills")
        cases = [
            ("empty", "", agents, None),
            ("whitespace", "   ", agents, None),
            ("exact_var", "$AGENTS_SKILLS", agents, agents),
            ("subpath", "$AGENTS_SKILLS/go-rules", agents, agents / "go-rules"),
            ("nested_subpath", "$AGENTS_SKILLS/xcode-skills/x", agents, agents / "xcode-skills/x"),
            ("prefix_collision", "$AGENTS_SKILLS_OTHER/foo", agents, None),
            ("other_var", "$OTHER_DIR/foo", agents, None),
            ("traversal", "$AGENTS_SKILLS/../secret", agents, None),
            ("agents_none", "$AGENTS_SKILLS/go-rules", None, None),
            ("absolute", "/opt/skills/demo", agents, Path("/opt/skills/demo")),
        ]
        for label, raw, agents_dir, expected in cases:
            with self.subTest(label=label):
                self.assertEqual(check_upstream.expand_source_dir(raw, agents_dir), expected)

    def test_verify_manifest_validation_errors(self) -> None:
        with tempfile.TemporaryDirectory() as missing_tmp:
            _, errors = check_upstream.verify_manifest(Path(missing_tmp))
            self.assertTrue(any("missing" in err for err in errors))

        def make_base(
            tmp_path: Path,
            upstream: dict[str, str] | None = None,
        ) -> dict[str, object]:
            write_skill(tmp_path, "alpha")
            (tmp_path / "GLOBAL_RULES.md").write_text("# Rules\n", encoding="utf-8")
            default_upstream = {
                "kind": "local-dir",
                "source_dir": "$AGENTS_SKILLS/alpha",
                "source_sha256": "abc",
            }
            manifest: dict[str, object] = {
                "global_rules": "GLOBAL_RULES.md",
                "skills": [
                    {
                        "name": "alpha",
                        "upstream": default_upstream if upstream is None else upstream,
                    }
                ],
            }
            (tmp_path / "manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
            return manifest

        with tempfile.TemporaryDirectory() as base_tmp:
            base_root = Path(base_tmp)
            make_base(base_root)
            _, base_errors = check_upstream.verify_manifest(base_root)
            self.assertEqual(base_errors, [])

        upstream_cases = [
            ("invalid_upstream_kind", {"kind": "unknown"}, "missing or invalid upstream metadata"),
            (
                "missing_local_source_dir",
                {"kind": "local-dir", "source_dir": "", "source_sha256": "abc"},
                "missing source_dir",
            ),
            (
                "missing_local_source_sha",
                {"kind": "local-dir", "source_dir": "$AGENTS_SKILLS/alpha", "source_sha256": "   "},
                "missing source_sha256",
            ),
            (
                "missing_github_repo",
                {"kind": "github", "repo": "", "commit": "abc"},
                "github entry alpha missing repo",
            ),
            (
                "missing_github_commit",
                {"kind": "github", "repo": "o/r", "commit": " "},
                "github entry alpha missing commit",
            ),
            (
                "missing_cli_repo",
                {"kind": "go-module-cli", "repo": "", "commit": "abc", "version": "v1.0.0"},
                "go-module-cli entry alpha missing repo",
            ),
            (
                "missing_cli_commit",
                {"kind": "go-module-cli", "repo": "o/r", "commit": "", "version": "v1.0.0"},
                "go-module-cli entry alpha missing commit",
            ),
            (
                "missing_cli_version",
                {"kind": "go-module-cli", "repo": "o/r", "commit": "abc", "version": " "},
                "go-module-cli entry alpha missing version",
            ),
        ]
        for label, bad_upstream, expected_substr in upstream_cases:
            with self.subTest(label=label):
                with tempfile.TemporaryDirectory() as tmp:
                    root = Path(tmp)
                    make_base(root, upstream=bad_upstream)
                    _, errors = check_upstream.verify_manifest(root)
                    self.assertTrue(
                        any(expected_substr in err for err in errors),
                        f"expected {expected_substr!r} in {errors!r} for {label}",
                    )

        fs_cases = [
            ("symlink_rules", "symlink", "global rules must be a regular file"),
            ("oversized_rules", "oversized", "exceeds"),
            ("bad_utf8_rules", "bad_utf8", "not valid UTF-8"),
            ("duplicate_skill", "dup", "duplicate skill entry"),
            ("missing_skill_md", "no_skill_md", "missing SKILL.md"),
            ("bad_frontmatter", "bad_fm", "invalid frontmatter"),
            ("unlisted_dir", "unlisted", "unlisted skill directory"),
        ]
        for label, mode, expected_substr in fs_cases:
            with self.subTest(label=label):
                with tempfile.TemporaryDirectory() as tmp:
                    root = Path(tmp)
                    manifest = make_base(root)
                    if mode == "symlink":
                        target = root / "real.md"
                        target.write_text("# Real\n", encoding="utf-8")
                        (root / "GLOBAL_RULES.md").unlink()
                        (root / "GLOBAL_RULES.md").symlink_to(target)
                    elif mode == "oversized":
                        (root / "GLOBAL_RULES.md").write_bytes(
                            b"a" * (check_upstream.MAX_GLOBAL_RULES_BYTES + 1)
                        )
                    elif mode == "bad_utf8":
                        (root / "GLOBAL_RULES.md").write_bytes(b"\xff\xfe")
                    elif mode == "dup":
                        skills = manifest["skills"]
                        assert isinstance(skills, list)
                        skills.append(skills[0])
                        (root / "manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
                    elif mode == "no_skill_md":
                        (root / "alpha" / "SKILL.md").unlink()
                    elif mode == "bad_fm":
                        (root / "alpha" / "SKILL.md").write_text(
                            "---\nname: alpha\ndescription: 'bad\n---\n",
                            encoding="utf-8",
                        )
                    elif mode == "unlisted":
                        write_skill(root, "extra")
                    _, errors = check_upstream.verify_manifest(root)
                    self.assertTrue(
                        any(expected_substr in err for err in errors),
                        f"expected {expected_substr!r} in {errors!r} for {label}",
                    )

    def test_check_provenance_local_and_remote_modes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            agents = Path(tmp) / "agents" / "skills"
            agents.mkdir(parents=True)
            match_dir = write_skill(agents, "match")
            stale_dir = write_skill(agents, "stale")
            match_hash = check_upstream.compute_dir_hash(match_dir)

            manifest = {
                "skills": [
                    {
                        "name": "match",
                        "upstream": {
                            "kind": "local-dir",
                            "source_dir": "$AGENTS_SKILLS/match",
                            "source_sha256": match_hash,
                        },
                    },
                    {
                        "name": "stale",
                        "upstream": {
                            "kind": "local-dir",
                            "source_dir": "$AGENTS_SKILLS/stale",
                            "source_sha256": "0" * 64,
                        },
                    },
                    {
                        "name": "missing",
                        "upstream": {
                            "kind": "local-dir",
                            "source_dir": "$AGENTS_SKILLS/missing",
                            "source_sha256": "0" * 64,
                        },
                    },
                    {
                        "name": "empty",
                        "upstream": {
                            "kind": "local-dir",
                            "source_dir": "",
                            "source_sha256": "0" * 64,
                        },
                    },
                ]
            }
            self.assertTrue(stale_dir.is_dir())
            with mock.patch.dict(os.environ, {"AGENTS_SKILLS": str(agents)}):
                summary = check_upstream.check_provenance(manifest, remote=False)
            self.assertEqual(summary.ok, 1)
            self.assertEqual(summary.stale, 1)
            self.assertEqual(summary.skipped, 2)
            self.assertEqual(summary.errors, 0)

        # Remote go-module-cli failure must NOT fall through to commits lookup.
        cli_manifest = {
            "skills": [
                {
                    "name": "use-modern-go",
                    "upstream": {
                        "kind": "go-module-cli",
                        "repo": "JetBrains/go-modern-guidelines",
                        "commit": "abc",
                        "version": "v0.1.1",
                    },
                }
            ]
        }
        with mock.patch.object(
            check_upstream,
            "query_gh_json",
            return_value=check_upstream.GhQueryResult(error="HTTP 403 rate limit"),
        ) as gh_mock:
            summary = check_upstream.check_provenance(cli_manifest, remote=True)
        self.assertEqual(gh_mock.call_count, 1)
        self.assertEqual(summary.ok, 0)
        self.assertEqual(summary.errors, 1)

        # Remote github success, stale, and errors.
        gh_manifest = {
            "skills": [
                {
                    "name": "ok-skill",
                    "upstream": {"kind": "github", "repo": "o/r1", "commit": "aaa"},
                },
                {
                    "name": "stale-skill",
                    "upstream": {"kind": "github", "repo": "o/r2", "commit": "bbb"},
                },
                {
                    "name": "err-skill",
                    "upstream": {"kind": "github", "repo": "o/r3", "commit": "ccc"},
                },
            ]
        }

        def fake_gh(endpoint: str) -> check_upstream.GhQueryResult:
            if "o/r1" in endpoint:
                return check_upstream.GhQueryResult(data=[{"sha": "aaa"}])
            if "o/r2" in endpoint:
                return check_upstream.GhQueryResult(data=[{"sha": "zzz"}])
            return check_upstream.GhQueryResult(error="HTTP 404")

        with mock.patch.object(check_upstream, "query_gh_json", side_effect=fake_gh):
            summary = check_upstream.check_provenance(gh_manifest, remote=True)
        self.assertEqual(summary.ok, 1)
        self.assertEqual(summary.stale, 1)
        self.assertEqual(summary.errors, 1)

    def test_query_gh_json_error_paths_and_main_exit_code(self) -> None:
        with mock.patch.object(subprocess, "run", side_effect=FileNotFoundError("gh missing")):
            res = check_upstream.query_gh_json("repos/o/r")
        self.assertIsNone(res.data)
        self.assertIn("gh missing", res.error or "")

        failed = subprocess.CompletedProcess(
            args=["gh"], returncode=1, stdout="", stderr="auth expired\n"
        )
        with mock.patch.object(subprocess, "run", return_value=failed):
            res = check_upstream.query_gh_json("repos/o/r")
        self.assertIsNone(res.data)
        self.assertEqual(res.error, "auth expired")

        bad_json = subprocess.CompletedProcess(
            args=["gh"], returncode=0, stdout="not-json", stderr=""
        )
        with mock.patch.object(subprocess, "run", return_value=bad_json):
            res = check_upstream.query_gh_json("repos/o/r")
        self.assertIsNone(res.data)
        self.assertIn("invalid JSON", res.error or "")

        with (
            mock.patch.object(sys, "argv", ["check_upstream.py", "--remote"]),
            mock.patch.object(
                check_upstream,
                "verify_manifest",
                return_value=({"skills": []}, []),
            ),
            mock.patch.object(
                check_upstream,
                "check_provenance",
                return_value=check_upstream.ProvenanceSummary(errors=1),
            ),
        ):
            self.assertEqual(check_upstream.main(), 1)


if __name__ == "__main__":
    unittest.main()
