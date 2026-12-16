#!/usr/bin/env python3
"""
Cross-Platform OS Isolation & Linux Packaging Verifier for Smart Connect.

Validates:
1. Root Cargo.toml invariants (name, first version line, [profile.*], deb assets).
2. Manifest target isolation and dependency hygiene (ashpd async-io, rustls ring, no external paths).
3. Pure shared modules remain 100% free of OS-specific imports and #[cfg(target_os)] clutter.
4. Bidirectional OS isolation (Windows files/targets never import Linux crates; Linux packaging stays pure).
5. Preservation of the 8 canonical Linux binaries and packaging sed anchors.
6. Linux cargo check / cargo test green status (plus optional Windows target compile check).

Usage:
  python3 .agents/skills/cross-platform-isolation/scripts/verify_os_isolation.py
  python3 .agents/skills/cross-platform-isolation/scripts/verify_os_isolation.py --strict-refactor
  python3 .agents/skills/cross-platform-isolation/scripts/verify_os_isolation.py --skip-cargo
"""

from __future__ import annotations

import argparse
import re
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[4]

CANONICAL_BINS = [
    "smartconnectd",
    "smartconnect-mirror",
    "smartconnect-crosscontrol",
    "smartconnect-display",
    "smartconnect-webcam",
    "smartconnect-files",
    "smartconnect-fex",
    "smartconnect-gui",
]

# Verified pure OS-agnostic files (must remain free of OS imports and #[cfg(target_os/unix/windows)]).
PURE_SHARED_FILES = [
    "src/proto.rs",
    "src/sms.rs",
    "src/webcam.rs",
    "src/fex_host.rs",
    "src/invite.rs",
    "src/pairing.rs",
    "src/app_icons.rs",
    "gui/src/components.rs",
    "gui/src/tokens.rs",
    "gui/src/palette.rs",
    "gui/src/settings.rs",
    "mirror/src/actions.rs",
    "mirror/src/keys.rs",
    "mirror/src/resize.rs",
    "mirror/src/views.rs",
    "crosscontrol/src/core.rs",
    "files/src/nfs.rs",
    "files/src/router.rs",
    "files/src/server.rs",
    "files/src/tls.rs",
    "fex/src/lib.rs",
    "fex/src/client.rs",
    "fex/src/frame.rs",
    "fex/src/http.rs",
    "fex/src/mock_tests.rs",
    "fex/src/server.rs",
    "fex/src/tls.rs",
    "fex/src/zip.rs",
    "webcam/src/proto.rs",
]

LINUX_ONLY_CRATES = {
    "bluer",
    "zbus",
    "wayland-client",
    "wayland-protocols",
    "wayland-protocols-wlr",
    "wayland-protocols-misc",
    "wayland-protocols-plasma",
    "smithay-client-toolkit",
    "x11rb",
    "fuser",
    "ashpd",
    "reis",
    "ksni",
}

WINDOWS_ONLY_CRATES = {
    "windows",
    "windows-sys",
    "windows-core",
    "windows-implement",
    "windows-interface",
    "winapi",
    "winreg",
    "winsafe",
    "winfsp",
    "tray-icon",
}

UNIX_CODE_PATTERNS = [
    (re.compile(r"\bstd::os::(?:unix|fd|linux)\b"), "std::os::{unix,fd,linux}"),
    (re.compile(r"\btokio::(?:net::Unix(?:Stream|Listener)|signal::unix|io::unix)\b"), "tokio unix API"),
    (re.compile(r"\blibc::"), "libc::"),
    (re.compile(r"\b(?:bluer|zbus|x11rb|wayland_client|wayland_protocols|wayland_protocols_wlr|wayland_protocols_misc|wayland_protocols_plasma|smithay_client_toolkit|ashpd|reis|fuser|ksni)::"), "Linux crate import"),
]

WINDOWS_CODE_PATTERNS = [
    (re.compile(r"\bstd::os::windows\b"), "std::os::windows"),
    (re.compile(r"\b(?:windows|windows_sys|windows_core|winapi|winreg|winsafe|winfsp|tray_icon)::"), "Windows crate import"),
]

TARGET_CFG_PATTERN = re.compile(r"""#\[\s*cfg\s*\([^)]*(?:target_os\s*=|unix\b|windows\b)""")


def fail(msg: str) -> None:
    print(f"\033[91m✖ ERROR:\033[0m {msg}", file=sys.stderr)
    sys.exit(1)


def info(msg: str) -> None:
    print(f"\033[94mℹ\033[0m {msg}")


def success(msg: str) -> None:
    print(f"\033[92m✔\033[0m {msg}")


def strip_rust_comments_and_strings(src: str) -> str:
    """Strip comments and string literals so docs/protocol literals don't trigger false positives."""
    out: list[str] = []
    i = 0
    n = len(src)
    while i < n:
        ch = src[i]
        # Line comment
        if ch == "/" and i + 1 < n and src[i + 1] == "/":
            while i < n and src[i] != "\n":
                i += 1
            continue
        # Nested block comment
        if ch == "/" and i + 1 < n and src[i + 1] == "*":
            depth = 1
            i += 2
            while i < n and depth > 0:
                if src[i : i + 2] == "/*":
                    depth += 1
                    i += 2
                elif src[i : i + 2] == "*/":
                    depth -= 1
                    i += 2
                else:
                    i += 1
            out.append(" ")
            continue
        # Raw string r#"..."#
        if ch == "r" and i + 1 < n and src[i + 1] in ('"', "#"):
            j = i + 1
            hashes = 0
            while j < n and src[j] == "#":
                hashes += 1
                j += 1
            if j < n and src[j] == '"':
                i = j + 1
                end_seq = '"' + ("#" * hashes)
                idx = src.find(end_seq, i)
                i = n if idx == -1 else idx + len(end_seq)
                out.append('""')
                continue
        # Normal string "..."
        if ch == '"':
            i += 1
            while i < n:
                if src[i] == "\\":
                    i += 2
                elif src[i] == '"':
                    i += 1
                    break
                else:
                    i += 1
            out.append('""')
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def check_root_cargo() -> dict:
    root_toml = REPO_ROOT / "Cargo.toml"
    raw = root_toml.read_text(encoding="utf-8")
    data = tomllib.loads(raw)

    pkg = data.get("package", {})
    if pkg.get("name") != "smartconnect-linux":
        fail(f"Root Cargo.toml package.name must be 'smartconnect-linux', found {pkg.get('name')!r}")

    # Verify first `version = "..."` line matches [package].version (required by packaging awk one-liners)
    version_match = re.search(r'^version\s*=\s*"([^"]+)"', raw, re.MULTILINE)
    if not version_match or version_match.group(1) != pkg.get("version"):
        fail("First version = \"...\" line in root Cargo.toml must match [package].version for packaging scripts")

    deb_assets = pkg.get("metadata", {}).get("deb", {}).get("assets", [])
    asset_srcs = {item[0] for item in deb_assets if isinstance(item, list) and item}
    for b in CANONICAL_BINS:
        expected = f"target/release/{b}"
        if expected not in asset_srcs:
            fail(f"Root Cargo.toml [package.metadata.deb].assets missing {expected!r}")

    success("Root Cargo.toml metadata, version anchor, and deb assets intact")
    return data


def iter_workspace_manifests(root_data: dict) -> list[Path]:
    manifests = [REPO_ROOT / "Cargo.toml"]
    for member in root_data.get("workspace", {}).get("members", []):
        p = REPO_ROOT / member / "Cargo.toml"
        if not p.exists():
            fail(f"Workspace member manifest missing: {p}")
        manifests.append(p)
    return manifests


def check_manifests(root_data: dict, strict_refactor: bool) -> None:
    manifests = iter_workspace_manifests(root_data)
    for manifest in manifests:
        rel = manifest.relative_to(REPO_ROOT)
        data = tomllib.loads(manifest.read_text(encoding="utf-8"))

        if manifest != REPO_ROOT / "Cargo.toml" and "profile" in data:
            fail(f"{rel}: [profile.*] must only be declared in root Cargo.toml")

        def validate_dep_table(deps: dict, scope: str, allow_linux: bool, allow_windows: bool) -> None:
            for dep_name, spec in deps.items():
                pkg_name = spec.get("package", dep_name) if isinstance(spec, dict) else dep_name
                if isinstance(spec, dict) and "path" in spec:
                    resolved = (manifest.parent / spec["path"]).resolve()
                    try:
                        resolved.relative_to(REPO_ROOT)
                    except ValueError:
                        fail(f"{rel} [{scope}]: path dependency {dep_name!r} escapes repository root ({spec['path']})")

                # Never pull aws-lc-rs via rustls / tokio-rustls
                if pkg_name in ("rustls", "tokio-rustls") and isinstance(spec, dict):
                    if spec.get("default-features", True) is not False:
                        fail(f"{rel} [{scope}]: {pkg_name} must set default-features = false (ring only, no aws-lc-rs)")
                    feats = spec.get("features", [])
                    if any("aws-lc" in f for f in feats):
                        fail(f"{rel} [{scope}]: {pkg_name} must not enable aws-lc features")

                # Never activate ashpd/tokio
                if pkg_name == "ashpd" and isinstance(spec, dict):
                    feats = spec.get("features", [])
                    if spec.get("default-features", True) is not False or "tokio" in feats:
                        fail(f"{rel} [{scope}]: ashpd must keep default-features = false and never enable 'tokio'")

                if not allow_windows and pkg_name in WINDOWS_ONLY_CRATES:
                    fail(f"{rel} [{scope}]: Windows-only crate {pkg_name!r} leaked outside Windows target dependencies")

                if not allow_linux and pkg_name in LINUX_ONLY_CRATES:
                    fail(f"{rel} [{scope}]: Linux-only crate {pkg_name!r} leaked into Windows target dependencies")

                if strict_refactor and not allow_linux and pkg_name in (LINUX_ONLY_CRATES | {"libc"}):
                    fail(f"{rel} [{scope}]: Linux/POSIX crate {pkg_name!r} must be gated under target_os = 'linux' in strict mode")

        for section in ("dependencies", "dev-dependencies", "build-dependencies"):
            deps = data.get(section, {})
            if not deps:
                continue
            # Windows crates are ALWAYS forbidden in unconditional dependencies of workspace members
            validate_dep_table(deps, section, allow_linux=not strict_refactor, allow_windows=False)
            if strict_refactor:
                for dep_name, spec in deps.items():
                    pkg_name = spec.get("package", dep_name) if isinstance(spec, dict) else dep_name
                    if pkg_name in (LINUX_ONLY_CRATES | {"libc"}):
                        fail(f"{rel} [{section}]: {pkg_name!r} must live under [target.'cfg(target_os = \"linux\")'.dependencies]")

        for target_expr, tables in data.get("target", {}).items():
            is_win = "windows" in target_expr
            is_lin = "linux" in target_expr or "unix" in target_expr
            for section in ("dependencies", "dev-dependencies", "build-dependencies"):
                deps = tables.get(section, {})
                if not deps:
                    continue
                validate_dep_table(
                    deps,
                    f"target.{target_expr}.{section}",
                    allow_linux=is_lin and not is_win,
                    allow_windows=is_win and not is_lin,
                )

    success(f"Workspace Cargo manifests verified ({len(manifests)} files, strict={strict_refactor})")


def check_pure_shared_files() -> None:
    for rel in PURE_SHARED_FILES:
        path = REPO_ROOT / rel
        if not path.exists():
            fail(f"Expected pure shared file missing: {rel}")
        cleaned = strip_rust_comments_and_strings(path.read_text(encoding="utf-8"))
        for pat, label in UNIX_CODE_PATTERNS + WINDOWS_CODE_PATTERNS:
            if pat.search(cleaned):
                fail(f"Pure shared file {rel} contains OS-specific symbol ({label})")
        if TARGET_CFG_PATTERN.search(cleaned):
            fail(f"Pure shared file {rel} contains #[cfg(target_os/unix/windows)] — keep OS branching at module boundaries")
    success(f"All {len(PURE_SHARED_FILES)} pure shared Rust modules are 100% OS-agnostic")


def check_directional_backends() -> None:
    checked = 0
    for rs in REPO_ROOT.rglob("*.rs"):
        if "target" in rs.parts or ".git" in rs.parts:
            continue
        rel = rs.relative_to(REPO_ROOT).as_posix()
        name = rs.name
        parts = set(rs.parts)
        is_win_file = name == "windows.rs" or name.endswith("_windows.rs") or "windows" in parts
        is_lin_file = name == "linux.rs" or name.endswith("_linux.rs") or "linux" in parts
        if not (is_win_file or is_lin_file):
            continue
        cleaned = strip_rust_comments_and_strings(rs.read_text(encoding="utf-8"))
        if is_win_file:
            for pat, label in UNIX_CODE_PATTERNS:
                if pat.search(cleaned):
                    fail(f"Windows backend {rel} must not import Unix/Linux API ({label})")
        if is_lin_file:
            for pat, label in WINDOWS_CODE_PATTERNS:
                if pat.search(cleaned):
                    fail(f"Linux backend {rel} must not import Windows API ({label})")
        checked += 1
    success(f"Bidirectional backend isolation verified ({checked} dedicated OS modules)")


def check_linux_packaging() -> None:
    pkg_dir = REPO_ROOT / "packaging"
    win_leak_pattern = re.compile(r"pc-windows-|\b(?:winfsp|wix|nsis|inno|winget|cargo-xwin)\b|\.exe\b|\.msi\b")

    # 1. No Windows leakage in Linux packaging directories/files
    for p in pkg_dir.rglob("*"):
        if not p.is_file():
            continue
        rel = p.relative_to(REPO_ROOT).as_posix()
        if rel.startswith("packaging/windows/"):
            continue
        if p.suffix in (".png", ".svg", ".webp", ".ico", ".gif", ".mp4"):
            continue
        text = p.read_text(encoding="utf-8", errors="replace")
        # Allow README documentation mentions if clearly unrelated, but guard build scripts/specs/manifests
        if p.name != "README.md" and win_leak_pattern.search(text):
            fail(f"Linux packaging file {rel} references Windows build/binary artifacts; keep Windows packaging under packaging/windows/")

    # 2. All 8 canonical binaries remain present across packagers
    bin_files = [
        "packaging/common.sh",
        "packaging/rpm/smartconnect-linux.spec",
        "packaging/arch/PKGBUILD",
        "packaging/arch/aur/smartconnect-linux/PKGBUILD",
        "packaging/arch/aur/smartconnect-linux-git/PKGBUILD",
        "packaging/flatpak/dev.smartconnect.Linux.json",
        "packaging/appimage/build-in-container.sh",
    ]
    for rel in bin_files:
        text = (REPO_ROOT / rel).read_text(encoding="utf-8")
        for b in CANONICAL_BINS:
            if b not in text:
                fail(f"Linux packaging file {rel} is missing canonical binary {b!r}")

    # 3. Preserve critical sed/installer anchors
    anchors = [
        ("packaging/dev.smartconnect.Linux.desktop", "Exec=smartconnect-gui"),
        ("packaging/dev.smartconnect.Display.desktop", "Exec=smartconnect-display"),
        ("packaging/systemd/smartconnectd.service", "%h/.local/bin/"),
        ("packaging/systemd/smartconnectd.service", "%h/.local/share/doc/smartconnect-linux/"),
    ]
    for rel, needle in anchors:
        if needle not in (REPO_ROOT / rel).read_text(encoding="utf-8"):
            fail(f"Packaging template {rel} lost required anchor {needle!r}")

    success("Linux packaging isolation, 8-binary inventory, and template anchors intact")


def run_cargo_gates(require_windows_target: bool) -> None:
    if shutil.which("cargo") is None:
        fail("cargo not found in PATH")

    info("Running Linux build check: cargo check --workspace --locked")
    res = subprocess.run(["cargo", "check", "--workspace", "--locked"], cwd=REPO_ROOT)
    if res.returncode != 0:
        fail("cargo check --workspace --locked failed on Linux")
    success("Linux cargo check --workspace --locked passed")

    info("Running Linux test suite: cargo test --workspace --locked")
    res = subprocess.run(["cargo", "test", "--workspace", "--locked"], cwd=REPO_ROOT)
    if res.returncode != 0:
        fail("cargo test --workspace --locked failed on Linux")
    success("Linux cargo test --workspace --locked passed")

    rustup = shutil.which("rustup")
    win_target = None
    if rustup:
        out = subprocess.run(["rustup", "target", "list", "--installed"], capture_output=True, text=True)
        for cand in ("x86_64-pc-windows-msvc", "x86_64-pc-windows-gnu"):
            if cand in out.stdout.splitlines():
                win_target = cand
                break

    if win_target:
        info(f"Running Windows target check: cargo check --workspace --locked --target {win_target}")
        res = subprocess.run(["cargo", "check", "--workspace", "--locked", "--target", win_target], cwd=REPO_ROOT)
        if res.returncode != 0:
            fail(f"cargo check failed for Windows target {win_target}")
        success(f"Windows target check ({win_target}) passed")
    elif require_windows_target:
        fail("Windows target check required (--require-windows-target), but no Windows Rust target is installed")
    else:
        info("No local Windows Rust target installed; Windows compile check delegated to GitHub Actions (windows-latest)")


def main() -> None:
    parser = argparse.ArgumentParser(description="Verify Smart Connect cross-platform OS isolation and Linux invariants.")
    parser.add_argument(
        "--strict-refactor",
        action="store_true",
        help="Enforce strict post-Phase-0 rule forbidding Linux crates in unconditional dependencies.",
    )
    parser.add_argument("--skip-cargo", action="store_true", help="Skip cargo check and cargo test runs.")
    parser.add_argument(
        "--require-windows-target",
        action="store_true",
        help="Fail if a Windows Rust target is not installed locally.",
    )
    args = parser.parse_args()

    # Auto-enable strict refactor checks once the shared platform crate exists.
    strict = args.strict_refactor or (REPO_ROOT / "platform" / "Cargo.toml").exists()
    if strict and not args.strict_refactor:
        info("Detected platform/ crate: enabling --strict-refactor manifest checks automatically")

    root_data = check_root_cargo()
    check_manifests(root_data, strict_refactor=strict)
    check_pure_shared_files()
    check_directional_backends()
    check_linux_packaging()

    if not args.skip_cargo:
        run_cargo_gates(require_windows_target=args.require_windows_target)

    print("\n\033[92mAll cross-platform OS isolation checks passed!\033[0m")


if __name__ == "__main__":
    main()
