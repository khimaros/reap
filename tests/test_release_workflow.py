#!/usr/bin/env python3
"""static checks on .github/workflows/release.yml to catch release bugs precommit."""

import os
import pathlib
import re
import struct
import subprocess
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github/workflows/release.yml"
RELEASE_NOTES = ROOT / ".github/release-notes.md"
BUMP_SCRIPT = ROOT / "scripts/bump.py"
MAKEFILE = ROOT / "Makefile"
HERO_PNG = ROOT / "docs/media/hero.png"
HERO_TAPE = ROOT / "docs/media/hero.tape"
SHA_USES = re.compile(r"^\s*-?\s*uses:\s*([^\s#]+)")
FULL_SHA = re.compile(r"^[^@]+@[0-9a-f]{40}$")
BAD_TAG_GLOB = re.compile(r"v\[0-9\]\+")


class ReleaseWorkflowTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.text = WORKFLOW.read_text(encoding="utf-8")

    def test_exists_and_ascii(self):
        self.assertTrue(WORKFLOW.is_file())
        self.assertTrue(self.text.isascii(), "workflow must be ASCII only")

    def test_tag_glob_has_no_regex_plus(self):
        top = self.text.split("\njobs:", 1)[0]
        self.assertIsNone(
            BAD_TAG_GLOB.search(top),
            "github actions tag filters use glob syntax, not regex '+'",
        )
        self.assertIn("v[0-9]*.[0-9]*.[0-9]*", top)

    def test_actions_pinned_to_full_sha(self):
        uses = [
            m.group(1) for line in self.text.splitlines() if (m := SHA_USES.match(line))
        ]
        self.assertTrue(uses, "expected at least one uses: step")
        for ref in uses:
            self.assertRegex(ref, FULL_SHA, f"action not pinned to 40-char sha: {ref}")

    def test_concurrency_and_least_privilege(self):
        self.assertIn("cancel-in-progress: false", self.text)
        # top-level permissions must be read-only (write belongs only on publish)
        top = self.text.split("\njobs:", 1)[0]
        self.assertIn("contents: read", top)
        self.assertNotIn("contents: write", top)

    def test_no_workflow_level_secrets(self):
        top = self.text.split("\njobs:", 1)[0]
        self.assertNotIn(
            "secrets.", top, "scope secrets to individual steps, not workflow env"
        )

    def test_uses_gh_release_and_checksums(self):
        self.assertNotIn("softprops/action-gh-release", self.text)
        self.assertIn("gh release create", self.text)
        self.assertIn("SHA256SUMS", self.text)

    def test_cargo_build_locked_and_reproducible(self):
        if "cargo build" in self.text:
            self.assertIn("--locked", self.text)
            self.assertIn("--remap-path-prefix", self.text)
        self.assertIn('MISE_AUTO_INSTALL: "0"', self.text)

    def test_manifest_version_matches_tag(self):
        self.assertIn(
            "GITHUB_REF_NAME#v",
            self.text,
            "check job must verify manifest version == tag",
        )
        self.assertIn("Cargo.toml", self.text)

    def test_release_notes_template_and_wiring(self):
        self.assertTrue(RELEASE_NOTES.is_file(), "missing .github/release-notes.md")
        notes = RELEASE_NOTES.read_text(encoding="utf-8")
        self.assertTrue(notes.isascii(), "release notes must be ASCII only")
        self.assertIn("## install", notes)
        self.assertIn("## quick start", notes)
        self.assertIn("SHA256SUMS", notes)
        self.assertIn("reap", notes)
        publish_section = self.text.split("\n  publish:", 1)[1]
        self.assertIn("actions/checkout@", publish_section)
        self.assertIn(".github/release-notes.md", publish_section)
        self.assertIn("--generate-notes", publish_section)


class BumpScriptTest(unittest.TestCase):
    def test_bump_defaults_to_minor_and_syncs_lock(self):
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td)
            (root / "src").mkdir()
            (root / "src/main.rs").write_text("fn main() {}\n", encoding="utf-8")
            (root / "Cargo.toml").write_text(
                '[package]\nname = "demo"\nversion = "0.4.2"\nedition = "2021"\n',
                encoding="utf-8",
            )
            (root / "Cargo.lock").write_text(
                'version = 3\n\n[[package]]\nname = "demo"\nversion = "0.4.2"\n',
                encoding="utf-8",
            )
            res = subprocess.run(
                [sys.executable, str(BUMP_SCRIPT), "--root", str(root)],
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertIn("0.4.2 -> 0.5.0", res.stdout)
            self.assertIn("git tag v0.5.0", res.stdout)
            self.assertIn('version = "0.5.0"', (root / "Cargo.toml").read_text())
            self.assertIn('version = "0.5.0"', (root / "Cargo.lock").read_text())

            # patch bump
            subprocess.run(
                [sys.executable, str(BUMP_SCRIPT), "--root", str(root), "--level", "patch"],
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertIn('version = "0.5.1"', (root / "Cargo.toml").read_text())

            # explicit version override
            subprocess.run(
                [sys.executable, str(BUMP_SCRIPT), "--root", str(root), "--version", "2.0.0"],
                capture_output=True,
                text=True,
                check=True,
            )
            self.assertIn('version = "2.0.0"', (root / "Cargo.toml").read_text())
            self.assertIn('version = "2.0.0"', (root / "Cargo.lock").read_text())
            self.assertFalse((root / ".git").exists())

    def test_bump_works_with_empty_cargo_home_and_uncached_dep(self):
        with tempfile.TemporaryDirectory() as td:
            root = pathlib.Path(td) / "repo"
            empty_cargo_home = pathlib.Path(td) / "empty-cargo-home"
            (root / "src").mkdir(parents=True)
            empty_cargo_home.mkdir()
            (root / "src/main.rs").write_text("fn main() {}\n", encoding="utf-8")
            (root / "Cargo.toml").write_text(
                '[package]\nname = "demo"\nversion = "0.4.2"\nedition = "2021"\n\n'
                '[dependencies]\nuncached-dep = "1.2.3"\n',
                encoding="utf-8",
            )
            (root / "Cargo.lock").write_text(
                'version = 4\n\n'
                '[[package]]\nname = "demo"\nversion = "0.4.2"\n'
                'dependencies = [\n "uncached-dep",\n]\n\n'
                '[[package]]\nname = "uncached-dep"\nversion = "1.2.3"\n'
                'source = "registry+https://github.com/rust-lang/crates.io-index"\n',
                encoding="utf-8",
            )
            env = dict(os.environ, CARGO_HOME=str(empty_cargo_home))
            res = subprocess.run(
                [sys.executable, str(BUMP_SCRIPT), "--root", str(root)],
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(res.returncode, 0, f"stderr: {res.stderr}")
            lock = (root / "Cargo.lock").read_text(encoding="utf-8")
            self.assertIn('name = "demo"\nversion = "0.5.0"', lock)
            self.assertIn('name = "uncached-dep"\nversion = "1.2.3"', lock)


class MediaCaptureTest(unittest.TestCase):
    def test_hero_media_exists_and_meets_budget(self):
        self.assertTrue(HERO_PNG.is_file(), "missing docs/media/hero.png (run make media)")
        data = HERO_PNG.read_bytes()
        self.assertGreater(len(data), 0)
        self.assertLessEqual(
            len(data),
            500 * 1024,
            f"hero.png exceeds 500 KB budget ({len(data)} bytes)",
        )
        # validate PNG magic and 1280x800 (16:10) dimensions from IHDR.
        self.assertEqual(data[:8], b"\x89PNG\r\n\x1a\n", "hero.png is not a valid PNG")
        width, height = struct.unpack(">II", data[16:24])
        self.assertEqual((width, height), (1280, 800))

    def test_hero_tape_and_makefile_target(self):
        self.assertTrue(HERO_TAPE.is_file(), "missing docs/media/hero.tape")
        tape = HERO_TAPE.read_text(encoding="utf-8")
        self.assertTrue(tape.isascii(), "hero.tape must be ASCII only")
        self.assertIn("#09090b", tape)
        self.assertIn("#ececee", tape)
        mk = MAKEFILE.read_text(encoding="utf-8")
        self.assertRegex(mk, r"(?m)^media:\s*build\b")


if __name__ == "__main__":
    unittest.main()
