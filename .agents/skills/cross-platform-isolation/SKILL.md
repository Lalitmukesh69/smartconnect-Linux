---
name: cross-platform-isolation
description: >-
  Use this skill whenever designing, writing, refactoring, or reviewing Linux or Windows code,
  Cargo manifests, CI workflows, or packaging in Smart Connect. Enforces strict OS isolation so
  Windows changes stay inside Windows modules, Linux builds/complexity/RAM footprint stay intact,
  and dual-OS releases remain clean and maintainable.
---

# Cross-Platform OS Isolation & Build Guardrails

This skill defines the mandatory engineering rules and automated checks that keep **Smart Connect** (`smartconnect-linux`) modular, zero-overhead on Linux, and easy to maintain across simultaneous Linux and Windows releases.

---

## 🧭 Core Architectural Invariants

1. **Zero Regression to Linux Build, RAM, or Complexity**
   - Linux remains the primary target. Windows support must **never** add extra runtime threads, `Arc<dyn ...>` vtable wrappers, polling loops, or heavier dependencies to Linux binaries.
   - Keep existing Linux optimizations intact (`#[cfg(target_os = "linux")] libc::malloc_trim(0)`, event-driven `AsyncFd` netlink, direct `/proc` scans inside Linux modules, `async-io` in `display`/`crosscontrol`, `tokio` in `smartconnectd`/`files`/`fex`).

2. **Module-Boundary `#[cfg]` Dispatch (No Inline Spaghetti)**
   - Keep pure protocol, crypto, JSON relay, and math modules **100% OS-agnostic** (zero `#[cfg(target_os = ...)]` blocks, zero Unix/Windows imports).
   - Isolate OS code in sibling `linux.rs` and `windows.rs` (or `os/linux.rs` and `os/windows.rs`) submodules wired once at the module boundary:
     ```rust
     #[cfg(target_os = "linux")]
     mod linux;
     #[cfg(target_os = "linux")]
     use linux as os;

     #[cfg(target_os = "windows")]
     mod windows;
     #[cfg(target_os = "windows")]
     use windows as os;
     ```
   - Never sprinkle scattered `#cfg` blocks inside shared functions or state machines. If Windows needs an STA/WinRT worker thread, spawn and contain it completely inside `windows.rs`.

3. **Strict Target-Gated Dependencies in Every `Cargo.toml`**
   - **Never** put Linux-only crates (`bluer`, `zbus`, `wayland-*`, `smithay-client-toolkit`, `x11rb`, `fuser`, `ashpd`, `reis`, `ksni`, `libc`) in unconditional `[dependencies]` of cross-platform crates. Place them strictly under `[target.'cfg(target_os = "linux")'.dependencies]`.
   - **Never** put Windows-only crates (`windows`, `windows-sys`, `windows-core`, `winapi`, `winreg`, `winfsp`, `tray-icon`) in unconditional `[dependencies]` or Linux target blocks. Place them strictly under `[target.'cfg(target_os = "windows")'.dependencies]` or Windows-only subprojects outside root workspace `members`.

4. **Preserve Workspace Feature Unification & Offline Vendoring**
   - **`ashpd` (`async-io` only):** Never enable `ashpd/tokio` or default features anywhere in the workspace (`crosscontrol` and `display` require `async-io`).
   - **`rustls` / `tokio-rustls` (`ring` only):** Always specify `default-features = false` with `ring`; never pull in `aws-lc-rs`/`aws-lc-sys` (which requires `cmake`/`nasm` missing from Linux RPM/Flatpak/Arch/Deb containers and breaks Arch `!lto`).
   - **Offline Vendoring (`cargo vendor`):** Remember `packaging/flatpak/make-flatpak.sh` and `packaging/rpm/make-rpm.sh` run `cargo vendor --offline --locked`, which vendors *all* `Cargo.lock` entries across targets. Keep Windows crates lean, keep heavy Windows-only driver/COM DLL subprojects outside root `Cargo.lock` (`[workspace].exclude`), and keep `Cargo.lock` strictly synced.

5. **Keep Linux Packaging & Canonical Binary Names Untouched**
   - Root `Cargo.toml` must keep `[package] name = "smartconnect-linux"`, keep `[package]`'s `version = "..."` as the first `version =` line in the file, and keep `[profile.*]` only in root `Cargo.toml`.
   - Preserve the 8 canonical Linux binary names (`smartconnectd`, `smartconnect-mirror`, `smartconnect-crosscontrol`, `smartconnect-display`, `smartconnect-webcam`, `smartconnect-files`, `smartconnect-fex`, `smartconnect-gui`) and all `packaging/` `sed` anchors.
   - Windows packaging belongs exclusively under `packaging/windows/`, never inside Linux packaging directories.

---

## 📦 Crate & Module Boundaries

Consult the reference sheets before splitting or modifying any module:
- **98-File Boundary Map & Runtime Rules**: [`references/crate-boundaries.md`](./references/crate-boundaries.md)
- **Linux Packaging & Build Invariants**: [`references/linux-packaging-invariants.md`](./references/linux-packaging-invariants.md)

---

## 🧱 Step-by-Step Modification Playbook

### Editing Windows-Only Behavior
1. Confine edits strictly to `windows.rs` / `*/windows/` modules, `[target.'cfg(target_os = "windows")'.dependencies]`, or `packaging/windows/`.
2. Do **not** alter `linux.rs` signatures, Linux async runtimes, or shared protocol structs unless adding an OS-neutral primitive to `platform/`.
3. Verify Linux still compiles and passes all tests locally, then push to trigger `windows-latest` CI.

### Editing Linux-Only Behavior
1. Confine edits strictly to `linux.rs` / `*/linux/` modules, `[target.'cfg(target_os = "linux")'.dependencies]`, or `packaging/{appimage,arch,deb,flatpak,rpm,systemd}/`.
2. Verify Windows target signatures stay satisfied if a shared `os::` boundary changed (check CI or mirror the stub/impl in `windows.rs` when adding a new `os::` capability).

### Editing Shared Core / Protocol Features
1. Implement pure protocol logic in the shared core file (`proto.rs`, `core.rs`, `server.rs`, `localfs.rs` core, etc.) using OS-neutral types (`platform::{ipc,dirs,lock,process}` or narrow `os::` traits).
2. Wire concrete OS behavior cleanly in **both** `linux.rs` and `windows.rs` (no `#[cfg]` branches inside the shared protocol state machine).

---

## 🛡️ Mandatory Verification Gate

Before committing or declaring any Linux, Windows, or shared task complete, run the isolation & build verifier from the repository root:

```bash
python3 .agents/skills/cross-platform-isolation/scripts/verify_os_isolation.py
```

And during/after `platform/` extraction (strict mode):
```bash
python3 .agents/skills/cross-platform-isolation/scripts/verify_os_isolation.py --strict-refactor
```

Checks enforced automatically:
- [x] **Zero OS leakage in pure shared modules:** All 29 pure-shared `.rs` files contain no Unix/Linux or Windows imports and no `#[cfg(target_os = ...)]` blocks.
- [x] **Bidirectional backend isolation:** `windows.rs` / `windows/` code never imports Linux/Unix crates or `libc`/`std::os::unix`; `linux.rs` / `linux/` code never imports Windows APIs.
- [x] **Manifest & feature-unification hygiene:** Target-gated dependencies stay properly scoped; `ashpd` (`async-io`), `rustls` (`ring`), and root `Cargo.toml` metadata stay intact.
- [x] **Linux packaging preservation:** All 8 binary targets, `sed` anchors (`Exec=smartconnect-gui`, `Exec=smartconnect-display`, `%h/.local/bin/`), and clean separation of `packaging/windows/` vs Linux packagers.
- [x] **Build & test gate:** `cargo check --workspace --locked` and `cargo test --workspace --locked` pass on Linux (plus optional Windows target compile check when available).

---

## 🚨 Common Pitfalls & Guardrails

| Issue | Root Cause | Prevention / Fix |
|---|---|---|
| `make-flatpak.sh` fails offline (`cargo vendor --offline`) | Windows deps added to `Cargo.lock` weren't cached locally on Linux | Keep Windows driver/COM crates out of root `Cargo.lock`; run `cargo fetch --locked` before offline Flatpak builds when updating `Cargo.lock`. |
| `ashpd` workspace compile failure | A crate enabled `ashpd` default/tokio features | Always use `default-features = false, features = ["async-io", ...]` and keep `ashpd` strictly under Linux target deps. |
| `cmake`/`nasm` missing or Arch `!lto` link failure | A dep pulled in `aws-lc-sys` via `rustls` default features | Force `default-features = false` + `ring` on `rustls`/`tokio-rustls`/`rcgen`. |
| `make-rpm.sh` / `make-flatpak.sh` parses wrong version | Another `version = "..."` line placed above `[package].version` in `Cargo.toml` | Keep `[package]` and its `version` at the very top of root `Cargo.toml`. |
| Linux binary footprint or thread count grows | Added `tokio` or cross-thread actor to `display`/`crosscontrol`/`gui` for Windows parity | Keep Windows COM/WinRT threading strictly inside `windows.rs`. |
