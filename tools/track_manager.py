#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Sync release/manager.env and workspace versions to the latest NBT Manager release."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import urllib.request
from pathlib import Path

SEMVER_RE = re.compile(r"^v?(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
WORKSPACE_CRATES = ("nbt-installer-core", "nbt-installer-mobile", "nbt-manager-installer")
MANAGER_RELEASES_URL = "https://api.github.com/repos/NBTFoundry/manager/releases?per_page=20"


def parse_semver(text: str) -> tuple[int, int, int]:
    """Parse a strict vX.Y.Z or X.Y.Z semantic version string."""
    match = SEMVER_RE.fullmatch(text.strip())
    if not match:
        raise ValueError(f"invalid semantic version: {text!r}")
    return int(match.group(1)), int(match.group(2)), int(match.group(3))


def bump_patch(version: str) -> str:
    """Increment the patch component of an X.Y.Z version string."""
    major, minor, patch = parse_semver(version)
    return f"{major}.{minor}.{patch + 1}"


def select_release(
    releases: list[dict], requested_version: str | None = None
) -> tuple[str, str, str]:
    """Return (version, nbtr_url, sha256sums_url) from GitHub release metadata."""
    requested = requested_version.lstrip("v") if requested_version else None
    if requested is not None:
        parse_semver(requested)

    candidates: list[tuple[tuple[int, int, int], str, str, str]] = []
    for release in releases:
        if release.get("draft"):
            continue
        tag = str(release.get("tag_name", ""))
        if not SEMVER_RE.fullmatch(tag):
            continue
        version = tag.lstrip("v")
        if requested is not None and version != requested:
            continue
        assets = {
            asset.get("name"): asset.get("browser_download_url")
            for asset in release.get("assets", [])
            if isinstance(asset, dict)
        }
        nbtr_name = f"nbt-manager-{version}.nbtr"
        nbtr_url = assets.get(nbtr_name)
        sums_url = assets.get("SHA256SUMS")
        if nbtr_url and sums_url:
            candidates.append((parse_semver(version), version, str(nbtr_url), str(sums_url)))

    if not candidates:
        target = requested or "latest"
        raise RuntimeError(f"no published NBT Manager release with .nbtr and SHA256SUMS for {target}")

    candidates.sort(key=lambda item: item[0], reverse=True)
    _, version, nbtr_url, sums_url = candidates[0]
    return version, nbtr_url, sums_url


def parse_sha256sums(text: str, filename: str) -> str:
    """Extract the 64-character lowercase SHA-256 hex digest for filename."""
    for line in text.splitlines():
        line = line.strip()
        if not line:
            continue
        parts = line.split(maxsplit=1)
        if len(parts) != 2:
            continue
        digest, name = parts[0].lower(), parts[1].lstrip("* ")
        if name == filename and re.fullmatch(r"[0-9a-f]{64}", digest):
            return digest
    raise RuntimeError(f"{filename} not found in SHA256SUMS")


def read_manager_env(path: Path) -> tuple[str, str]:
    """Read MANAGER_VERSION and MANAGER_SHA256 from release/manager.env."""
    values: dict[str, str] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#") or "=" not in stripped:
            continue
        key, value = stripped.split("=", 1)
        values[key.strip()] = value.strip()
    version = values.get("MANAGER_VERSION")
    sha256 = values.get("MANAGER_SHA256")
    if not version or not sha256:
        raise RuntimeError(f"{path} is missing MANAGER_VERSION or MANAGER_SHA256")
    return version, sha256


def write_manager_env(path: Path, version: str, sha256: str) -> None:
    """Update MANAGER_VERSION and MANAGER_SHA256 in release/manager.env."""
    text = path.read_text(encoding="utf-8")
    text, count_ver = re.subn(
        r"^MANAGER_VERSION=.*$", f"MANAGER_VERSION={version}", text, flags=re.MULTILINE
    )
    text, count_sha = re.subn(
        r"^MANAGER_SHA256=.*$", f"MANAGER_SHA256={sha256}", text, flags=re.MULTILINE
    )
    if count_ver != 1 or count_sha != 1:
        raise RuntimeError(f"failed to update {path}")
    path.write_text(text, encoding="utf-8")


def read_installer_version(cargo_toml: Path) -> str:
    """Read the package version from Cargo.toml."""
    match = re.search(
        r'^version = "([^"]+)"$', cargo_toml.read_text(encoding="utf-8"), flags=re.MULTILINE
    )
    if not match:
        raise RuntimeError(f"version not found in {cargo_toml}")
    return match.group(1)


def update_workspace_version(root: Path, new_version: str) -> None:
    """Set the version of all workspace crates in Cargo.toml files and Cargo.lock."""
    parse_semver(new_version)
    for rel in ("Cargo.toml", "core/Cargo.toml", "mobile/Cargo.toml"):
        manifest = root / rel
        text = manifest.read_text(encoding="utf-8")
        updated, count = re.subn(
            r'^version = "[^"]+"$',
            f'version = "{new_version}"',
            text,
            count=1,
            flags=re.MULTILINE,
        )
        if count != 1:
            raise RuntimeError(f"failed to update version in {manifest}")
        manifest.write_text(updated, encoding="utf-8")

    lock_path = root / "Cargo.lock"
    lock_text = lock_path.read_text(encoding="utf-8")
    for crate in WORKSPACE_CRATES:
        pattern = re.compile(
            rf'(\[\[package\]\]\nname = "{re.escape(crate)}"\nversion = ")([^"]+)(")',
            flags=re.MULTILINE,
        )
        lock_text, count = pattern.subn(rf"\g<1>{new_version}\3", lock_text, count=1)
        if count != 1:
            raise RuntimeError(f"failed to update {crate} in {lock_path}")
    lock_path.write_text(lock_text, encoding="utf-8")


def github_get(url: str) -> bytes:
    """Fetch a URL using GITHUB_TOKEN or GH_TOKEN when available."""
    headers = {"User-Agent": "nbt-manager-installer-tracker"}
    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN")
    if token and "api.github.com" in url:
        headers["Authorization"] = f"Bearer {token}"
    if "api.github.com" in url:
        headers["Accept"] = "application/vnd.github+json"
    req = urllib.request.Request(url, headers=headers)
    with urllib.request.urlopen(req, timeout=60) as resp:
        return resp.read()


def sha256_file(path: Path) -> str:
    """Return the lowercase SHA-256 hex digest of a file."""
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def verify_and_test(root: Path, nbtr_path: Path, run_workspace: bool) -> None:
    """Verify the signed manager release with the installer's Rust verifier."""
    env = os.environ.copy()
    env["NBT_MANAGER_RELEASE"] = str(nbtr_path)
    env["NBT_MANAGER_PUBLIC_KEY"] = str(root / "release" / "manager-public.pem")
    if run_workspace:
        cmd = ["cargo", "test", "--locked", "--workspace"]
    else:
        cmd = [
            "cargo",
            "test",
            "--locked",
            "-p",
            "nbt-installer-core",
            "--lib",
            "bundle::tests::embedded_release_verifies_when_present",
        ]
    subprocess.run(cmd, cwd=root, env=env, check=True)


def write_outputs(output_path: Path | None, values: dict[str, str]) -> None:
    """Append key=value pairs to a GitHub Actions output file if specified."""
    if not output_path:
        return
    with output_path.open("a", encoding="utf-8") as handle:
        for key, value in values.items():
            handle.write(f"{key}={value}\n")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--version", help="Specific NBT Manager version to target (X.Y.Z)")
    parser.add_argument("--releases-json", type=Path, help="Read GitHub releases JSON from file")
    parser.add_argument("--check-only", action="store_true", help="Exit without modifying files")
    parser.add_argument("--github-output", type=Path, help="Path to $GITHUB_OUTPUT")
    args = parser.parse_args(argv)

    root = args.root.resolve()
    env_path = root / "release" / "manager.env"
    current_manager, _ = read_manager_env(env_path)
    current_installer = read_installer_version(root / "Cargo.toml")

    if args.releases_json:
        releases = json.loads(args.releases_json.read_text(encoding="utf-8"))
    else:
        releases = json.loads(github_get(MANAGER_RELEASES_URL).decode("utf-8"))

    target_manager, nbtr_url, sums_url = select_release(releases, args.version)
    if parse_semver(target_manager) <= parse_semver(current_manager):
        print(f"Up to date: manager {current_manager} >= {target_manager}")
        write_outputs(
            args.github_output,
            {
                "changed": "false",
                "manager_version": current_manager,
                "installer_version": current_installer,
            },
        )
        return 0

    next_installer = bump_patch(current_installer)
    print(
        f"Update available: manager {current_manager} -> {target_manager} "
        f"(installer {current_installer} -> {next_installer})"
    )
    if args.check_only:
        write_outputs(
            args.github_output,
            {
                "changed": "true",
                "manager_version": target_manager,
                "installer_version": next_installer,
            },
        )
        return 0

    with tempfile.TemporaryDirectory() as tmp:
        tmp_dir = Path(tmp)
        sums_text = github_get(sums_url).decode("utf-8")
        expected_sha = parse_sha256sums(sums_text, f"nbt-manager-{target_manager}.nbtr")
        nbtr_path = tmp_dir / f"nbt-manager-{target_manager}.nbtr"
        nbtr_path.write_bytes(github_get(nbtr_url))
        actual_sha = sha256_file(nbtr_path)
        if actual_sha != expected_sha:
            raise RuntimeError(
                f"SHA-256 mismatch for {nbtr_path.name}: got {actual_sha}, expected {expected_sha}"
            )
        verify_and_test(root, nbtr_path, run_workspace=False)
        write_manager_env(env_path, target_manager, expected_sha)
        update_workspace_version(root, next_installer)
        verify_and_test(root, nbtr_path, run_workspace=True)

    write_outputs(
        args.github_output,
        {
            "changed": "true",
            "manager_version": target_manager,
            "manager_sha256": expected_sha,
            "installer_version": next_installer,
        },
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
