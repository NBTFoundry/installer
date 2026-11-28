#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Unit tests for tools/track_manager.py."""

from __future__ import annotations

import shutil
import tempfile
import unittest
from pathlib import Path

import track_manager as tm

INSTALLER_ROOT = Path(__file__).resolve().parent.parent


class TrackManagerTest(unittest.TestCase):
    def test_select_release_picks_highest_non_draft_with_assets(self) -> None:
        releases = [
            {
                "tag_name": "v0.8.0",
                "draft": True,
                "assets": [
                    {"name": "nbt-manager-0.8.0.nbtr", "browser_download_url": "https://x/0.8.0"},
                    {"name": "SHA256SUMS", "browser_download_url": "https://x/sums8"},
                ],
            },
            {
                "tag_name": "v0.7.0",
                "draft": False,
                "assets": [
                    {"name": "nbt-manager-0.7.0.nbtr", "browser_download_url": "https://x/0.7.0"},
                    {"name": "SHA256SUMS", "browser_download_url": "https://x/sums7"},
                ],
            },
            {
                "tag_name": "v0.7.1",
                "draft": False,
                "assets": [
                    {"name": "nbt-manager-0.7.1.nbtr", "browser_download_url": "https://x/0.7.1"},
                ],
            },
            {
                "tag_name": "v0.5.8",
                "draft": False,
                "assets": [
                    {"name": "nbt-manager-0.5.8.nbtr", "browser_download_url": "https://x/0.5.8"},
                    {"name": "SHA256SUMS", "browser_download_url": "https://x/sums58"},
                ],
            },
        ]
        version, nbtr_url, sums_url = tm.select_release(releases)
        self.assertEqual(version, "0.7.0")
        self.assertEqual(nbtr_url, "https://x/0.7.0")
        self.assertEqual(sums_url, "https://x/sums7")

        version, _, _ = tm.select_release(releases, requested_version="v0.5.8")
        self.assertEqual(version, "0.5.8")

    def test_parse_sha256sums(self) -> None:
        sums = (
            "db7be11071ad4bac55035745d8afa6c77dd08e6a2d8e9edbe7db78bb9b8e74aa  nbt-manager-0.7.0.nbtr\n"
            "64ad1009eff77104042914ced93451f1da9889264e1365302a267f7bffd84a02 *nbt-manager-public.pem\n"
        )
        self.assertEqual(
            tm.parse_sha256sums(sums, "nbt-manager-0.7.0.nbtr"),
            "db7be11071ad4bac55035745d8afa6c77dd08e6a2d8e9edbe7db78bb9b8e74aa",
        )
        with self.assertRaises(RuntimeError):
            tm.parse_sha256sums(sums, "missing.nbtr")

    def test_updates_env_and_workspace_versions(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "release").mkdir()
            (root / "core").mkdir()
            (root / "mobile").mkdir()
            for rel in (
                "release/manager.env",
                "Cargo.toml",
                "core/Cargo.toml",
                "mobile/Cargo.toml",
                "Cargo.lock",
            ):
                shutil.copy2(INSTALLER_ROOT / rel, root / rel)

            current_ver = tm.read_installer_version(root / "Cargo.toml")
            next_ver = tm.bump_patch(current_ver)
            tm.write_manager_env(root / "release/manager.env", "0.7.1", "a" * 64)
            tm.update_workspace_version(root, next_ver)

            self.assertEqual(tm.read_manager_env(root / "release/manager.env"), ("0.7.1", "a" * 64))
            for rel in ("Cargo.toml", "core/Cargo.toml", "mobile/Cargo.toml"):
                self.assertEqual(tm.read_installer_version(root / rel), next_ver)
            lock_text = (root / "Cargo.lock").read_text(encoding="utf-8")
            for crate in tm.WORKSPACE_CRATES:
                self.assertIn(f'name = "{crate}"\nversion = "{next_ver}"', lock_text)


if __name__ == "__main__":
    unittest.main()
