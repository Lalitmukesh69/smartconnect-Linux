# Smart Connect — Cross-Platform Windows Release Plan (Deferred Roadmap)

> **Status:** Deferred Roadmap (parked cleanly while wired USB / cable connectivity is implemented first).  
> **Enforced Isolation Skill:** [`.agents/skills/cross-platform-isolation/SKILL.md`](../.agents/skills/cross-platform-isolation/SKILL.md)

## Goal Description

Keep **Linux as the primary platform** inside this single unified Rust repository while adding **100% feature-parity Windows 10/11 (`x86_64-pc-windows-msvc`)** support so that **every future GitHub release ships synchronized Linux and Windows builds automatically**.

Every feature verified or shipped in Linux `v0.4.0` (pairing, BLE wake, notifications + quick reply + background actions + mute, two-way clipboard, SMS, full mirror + individual app streaming + dynamic resize + Mobile desktop, Cross Control + visual edge editor, Phone as Second Display Duplicate + Extend + scaling + rotation + touch + audio + OSK, Cast to TV Miracast, Phone Webcam + controls, Phone Storage Mount + PC Folder Share, Desktop App + System/Day/Night theme + `Ctrl+K` palette + System Tray telemetry + In-App Updater) has a native Windows implementation target.

### Git, Isolation & CI Execution Workflow (Linux Primary + Agent Loop)
- **`main` stays 100% Linux-releasable** at all times.
- **`feat/windows-support`** acts as the Windows integration branch, receiving small phase sub-branches (`win/phase-0-platform`, `win/phase-1-daemon`, etc.) only once **both** local Linux tests (`cargo test --workspace --locked`), **`.agents/skills/cross-platform-isolation/scripts/verify_os_isolation.py`**, and GitHub Actions `windows-latest` CI pass.
- **Strict OS Isolation Guardrails ([`cross-platform-isolation`](../.agents/skills/cross-platform-isolation/SKILL.md)):**
  - **Zero runtime/RAM/thread overhead on Linux:** No `dyn` wrappers or extra bridge threads on Linux; static `#[cfg(target_os = "...")]` module-boundary dispatch (`mod linux; use linux as os;` vs `mod windows; use windows as os;`). Windows WinRT/COM STA threads stay strictly confined inside `windows.rs`.
  - **Pure shared files stay 100% OS-agnostic:** All 29 pure shared `.rs` modules keep zero `#[cfg(target_os = ...)]` blocks and zero OS imports.
  - **Linux runtime & packaging invariants preserved:** Keep `smartconnect-linux` root package name, top `[package]` `version`, `[profile.*]` only in root `Cargo.toml`, the 8 canonical Linux binary names, `ashpd` (`async-io` only), `rustls`/`tokio-rustls` (`ring` only, never `aws-lc-rs`), and place standalone Windows driver/COM DLL subprojects outside root `[workspace].members` so `cargo vendor --offline --locked` in Flatpak/RPM builds stays clean.
- Once all features pass hardware QA on a Windows 10/11 PC + physical Motorola phone, `feat/windows-support` merges into `main`, and dual-OS CI + `verify_os_isolation.py` gate every future commit and release tag.

Because the daemon already speaks the exact official Motorola/Lenovo Windows wire protocol (TLS WebSocket on TCP `52020`, AES-256-GCM discovery framing, service versions/capabilities, set-1 scancodes, WebRTC H.264/Opus, NFSv3-on-mTLS, FEX, and BLE wake service `0x5246`), the protocol core stays shared and unchanged. Platform-specific code moves cleanly behind a shared `platform` crate and `#[cfg(target_os = "...")]` backends, and a new GitHub Actions release pipeline builds, tests, packages, and attaches Windows assets alongside Linux Flatpak/RPM/Arch packages on every release.

```mermaid
flowchart LR
  Repo["Unified Rust Workspace<br/>(Linux Primary + Windows Target)"] --> LinuxCI["Linux Packaging<br/>Flatpak · RPM · Arch · GUI"]
  Repo --> WinCI["GitHub Actions: windows-latest<br/>MSVC Build · Cargo Test · GStreamer Bundle · Installer"]
  LinuxCI --> GH["GitHub Release vX.Y.Z<br/>Unified Release Notes & SHA-256"]
  WinCI --> GH
  GH --> Updater["In-App Auto-Updater<br/>Linux ELF + Windows Installer/EXE"]
```

---

## Agent Execution Time Estimate (Measured in Hours)

These estimates assume **AI agents write, refactor, and wire CI**, while **the developer runs builds on a Windows 10/11 PC + Motorola phone** for hardware verification and feeds logs back for fixes.

| Phase | Scope | Agent Coding & CI Hours | Interactive Win/Phone Test Hours | Total Hours | Key Risk / Note |
|---|---|---:|---:|---:|---|
| **Phase 0: Platform Crate & Windows CI** | `platform` crate (Named Pipes vs UDS, `%LOCALAPPDATA%` + ACLs, Named Mutex, Job Objects) + `.github/workflows/windows-ci.yml` | 2.5 – 3.5 h | 0.5 h | **3 – 4 h** | `windows-latest` GitHub Actions verifies MSVC builds and runs Windows `cargo test` automatically. |
| **Phase 1: Core Daemon (`smartconnectd.exe`) + `fex`** | `identity`, `proto`, `main`, `server`, `helpers`, mDNS (`DnsServiceRegister`/`Browse`), WinRT BLE wake (`0x5246`), Win32 Clipboard, WinRT Toast + native inline reply, `LockWorkStation`, `wlanapi` hotspot, `NotifyIpInterfaceChange` | 5.0 – 8.0 h | 1.5 – 2.5 h | **6.5 – 10.5 h** | WinRT BLE GATT & WinRT Toast AUMID callbacks must be verified on physical Windows hardware + Motorola phone. |
| **Phase 2: Media, Input & Storage Helpers** | `mirror` (`d3d11h264dec` + `d3d11videosink` + Win32 `HWND` + native scancodes), `crosscontrol` (`WH_MOUSE_LL`/`WH_KEYBOARD_LL` + Raw Input), `files serve` (`localfs.rs`), `display` Mirror/Duplicate (`d3d11screencapturesrc` + `wasapi2src` + `SendInput`/`InjectTouchInput` + `TabTip.exe`) | 8.0 – 12.0 h | 2.0 – 4.0 h | **10 – 16 h** | Multi-DPI monitor coordinates in `crosscontrol` & `display` need real multi-monitor / phone touch verification. |
| **Phase 3: GUI, System Tray & Updater** | GTK4 + libadwaita via `gvsbuild` in CI, `ksni` -> `tray-icon`, IPC -> Named Pipe, `/proc` -> `platform`, `updater.rs` -> Windows staged `.msi`/`.exe`, `cast.rs` -> Windows Miracast | 5.0 – 7.0 h | 1.5 – 2.5 h | **6.5 – 9.5 h** | Keeps 1 shared 24.9k-line UI across Linux and Windows releases with zero duplicate UI work. |
| **Phase 4: Windows Drivers & File Mount** | `files mount` (`WinFsp`), `webcam` (COM `IMFMediaSource` + `MFCreateVirtualCamera` DLL), `display` Extend (permissive signed `IddCx` Virtual Display Driver + `SetDisplayConfig`) | 9.0 – 16.0 h | 3.0 – 6.0 h | **12 – 22 h** | Requires Windows driver/COM registration (`HKLM`) and driver signing considerations. |
| **Phase 5: Dual-Platform Release Pipeline** | Automated GitHub Release workflow (`.msi` / `.zip` + GStreamer DLLs + firewall rules + `.sha256`), update `.agents/skills/github-desktop-updater` & `.agents/skills/website-release-publisher` | 2.5 – 4.0 h | 0.5 – 1.0 h | **3 – 5 h** | Ensures every future `vX.Y.Z` tag builds and publishes Linux + Windows together. |

### Totals (Measured in Hours)
- **Target Release Bar — 100% Linux Feature Parity (Phases 0–5):**
  **~41 – 60 hours total** (using the locked `gvsbuild` GTK4/libadwaita + `WinFsp` + signed `IddCx` VDD + custom COM `MFCreateVirtualCamera` DLL architecture, with an internal Milestone A checkpoint on `feat/windows-support` before Phase 4).

---

## Locked Architectural Decisions

1. **GUI & Release Parity:** Port the existing 24.9k-line GTK4 + libadwaita [`gui/`](../gui/Cargo.toml) crate to Windows via **`gvsbuild` in GitHub Actions**, ensuring 100% UI and feature parity (`Ctrl+K` Command Palette, Visual Edge Editor, Apps grid, Phone mockup, Settings, System/Day/Night themes) with zero duplicate UI maintenance across future releases.
2. **Release Scope:** Full **100% Linux feature parity** (Phases 0–5), including Extend Display, Virtual Webcam, Phone Storage Mount, and Windows Cast to TV before the first Windows release ships.
3. **Phone Storage Mount (`files/`):** **`WinFsp`** (`winfsp` crate) for exact FUSE semantics over NFSv3-on-mTLS, bundled into the Windows installer.
4. **Virtual Extend Monitor & Webcam:** Integrate a permissive open-source signed **`IddCx` Indirect Display Driver** for Extend Display + build our own **COM `IMFMediaSource` / `MFCreateVirtualCamera` DLL** (with DirectShow fallback for Windows 10) for Phone Webcam.

---

## Proposed Changes

All Linux code stays intact and primary; OS-specific behavior is gated cleanly with `#[cfg(target_os = "linux")]` and `#[cfg(target_os = "windows")]`.

---

### Phase 0: Shared `platform` Crate & `windows-latest` CI/CD

Eliminate duplicated `UnixStream`, `libc::flock`, `PR_SET_PDEATHSIG`, and `XDG_*` logic across all 8 crates, and establish automated Windows builds from day one.

#### [NEW] `platform/Cargo.toml` & `platform/src/`
- **`platform/src/ipc.rs`**:
  - Unified `IpcListener` & `IpcStream` (async `tokio` for `smartconnectd` and `files`; sync `std::io` for `mirror`, `display`, `crosscontrol`, `webcam`, `gui`).
  - Linux: `$XDG_RUNTIME_DIR/smartconnectd.sock` & `smartconnect-mirror.sock`.
  - Windows: Named Pipes `\\.\pipe\smartconnectd` & `\\.\pipe\smartconnect-mirror` with current-user SID DACL (`SECURITY_ATTRIBUTES`).
- **`platform/src/dirs.rs`**:
  - State (`%LOCALAPPDATA%\smartconnect\data`), Config (`%APPDATA%\smartconnect\config`), Cache (`%LOCALAPPDATA%\smartconnect\cache`), Runtime (`%LOCALAPPDATA%\smartconnect\run`), enforcing owner-only NTFS ACLs in `write_private` / `create_private_dir`.
- **`platform/src/lock.rs`**:
  - `InstanceLock`: Linux `flock` + PID + `SIGINT`/`SIGTERM`; Windows `CreateMutexW` (`Local\smartconnect-<name>`) + PID + named Win32 stop event (`Local\smartconnect-<name>-stop`).
- **`platform/src/process.rs`**:
  - `spawn_supervised`: Linux `pre_exec(PR_SET_PDEATHSIG)`; Windows Win32 Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) + `CREATE_NO_WINDOW`.

#### [MODIFY] [`Cargo.toml`](../Cargo.toml)
- Add `"platform"` to `[workspace].members` (compiled and tested on both Linux and Windows).
- Keep `[package] name = "smartconnect-linux"`, `[package].version` as the first `version =` line, `[profile.*]` in root only, and `[package.metadata.deb]` untouched.
- Move Linux-only deps (`bluer`, `x11rb`, `wayland-client`, `wayland-protocols`, `wayland-protocols-wlr`, `zbus`, `libc`) in root and all 7 member `*/Cargo.toml` manifests strictly under `[target.'cfg(target_os = "linux")'.dependencies]`.
- Add Windows deps (`windows` with minimal features, `tray-icon`, `winfsp`) strictly under `[target.'cfg(target_os = "windows")'.dependencies]` — ensuring `ashpd` stays Linux-only (`async-io`), `rustls`/`tokio-rustls` stay `ring`-only, and Windows-only COM/driver subprojects stay in `[workspace].exclude` (never bloating `cargo vendor --offline`).
- Keep `packaging/{appimage,arch,deb,flatpak,rpm,systemd}/*` completely untouched; gate any offline vendor step cleanly.

#### [NEW] `.github/workflows/windows-ci.yml`
- Runs on `windows-latest` (MSVC toolchain + GStreamer Windows SDK cache) on PRs/pushes touching Rust crates: builds workspace (`cargo build --workspace`) and executes `cargo test` for portable & Windows-enabled crates.

---

### Phase 1: Core Daemon (`smartconnectd.exe`) & `smartconnect-fex.exe`

#### [MODIFY] `fex/Cargo.toml` & [`fex/src/icons.rs`](../fex/src/icons.rs)
- Replace `libc::flock` with `platform::lock::FileLock` (`LockFileEx` on Windows); drop `libc` dependency from `fex`.

#### [MODIFY] [`src/main.rs`](../src/main.rs), [`src/server.rs`](../src/server.rs), [`src/control.rs`](../src/control.rs), [`src/helpers.rs`](../src/helpers.rs)
- Use `platform::ipc`, `platform::dirs`, `platform::process`; append `.exe` suffix in `helpers::binary` on Windows.
- Replace `tokio::signal::unix` with cross-platform shutdown listener (`ctrl_c` + Windows console/service stop).
- Gate `libc::malloc_trim(0)` behind `#[cfg(target_os = "linux")]`.

#### [MODIFY] [`src/identity.rs`](../src/identity.rs) & [`src/proto.rs`](../src/proto.rs)
- Windows `product_name()` via `GetSystemFirmwareTable(RSMB)` / BIOS registry key; `device_status_msg` sets `"model": "Windows PC"` on Windows.

#### [MODIFY] Daemon OS Modules (`src/`)
- [`src/discovery.rs`](../src/discovery.rs): Windows DNS-SD via `DnsServiceRegister` / `DnsServiceBrowse` / `DnsServiceResolve` (or `mdns-sd` fallback).
- [`src/ble_connect.rs`](../src/ble_connect.rs) & [`src/ble.rs`](../src/ble.rs): WinRT `BluetoothLEAdvertisementWatcher` + `BluetoothLEDevice::FromBluetoothAddressAsync` + GATT `0x5246`/`0x0722`/`0x0726` wake + `Radio::StateChanged` adapter power watcher. Legacy `ble.rs` peripheral gracefully skipped if adapter lacks peripheral support.
- [`src/clipboard.rs`](../src/clipboard.rs): Message-only `HWND_MESSAGE` + `AddClipboardFormatListener`, respecting `ExcludeClipboardContentFromMonitorProcessing` / `CanIncludeInClipboardHistory` formats for password-manager exclusion.
- [`src/notifications.rs`](../src/notifications.rs): WinRT `ToastNotificationManager` with registered AUMID, hero/app icon, action buttons, and native `<input id="replyText" type="text"/>` inline reply (replacing `reply.qml` on Windows).
- [`src/pc_lock.rs`](../src/pc_lock.rs): `LockWorkStation()` + `WTSRegisterSessionNotification` (`WM_WTSSESSION_CHANGE` for lock/unlock state tracking).
- [`src/hotspot.rs`](../src/hotspot.rs): `wlanapi.dll` (`WlanSetProfile`/`WlanConnect`/`WlanDeleteProfile`) to join/leave the phone SoftAP cleanly.
- [`src/reconnect.rs`](../src/reconnect.rs): `NotifyIpInterfaceChange` + `WM_POWERBROADCAST` (`PBT_APMRESUMEAUTOMATIC`) replacing `NETLINK_ROUTE` + `CLOCK_BOOTTIME`.

---

### Phase 2: Media, Input & Storage Helpers

#### [MODIFY] [`mirror/Cargo.toml`](../mirror/Cargo.toml) & [`mirror/src/main.rs`](../mirror/src/main.rs)
- Gate `x11rb` to Linux; use `platform::ipc` for daemon + stream host Named Pipe.
- Add Windows D3D11 backend: `d3d11h264dec` (fallback `avdec_h264`) -> `d3d11videosink` attached via `gst_video::VideoOverlay` to a DPI-aware Win32 `HWND` window per stream, forwarding `WM_KEYDOWN`/`WM_SYSKEYDOWN` set-1 scancodes (`lParam` bits `16..24` + extended bit `24`) and mouse/wheel events directly to `svc 16`.

#### [MODIFY] [`crosscontrol/Cargo.toml`](../crosscontrol/Cargo.toml) & [`crosscontrol/src/main.rs`](../crosscontrol/src/main.rs)
- Keep [`crosscontrol/src/core.rs`](../crosscontrol/src/core.rs) shared; gate `layer.rs` and `portal.rs` to Linux.
- **[NEW] `crosscontrol/src/windows.rs`**: `EnumDisplayMonitors` + `WH_MOUSE_LL`/`WH_KEYBOARD_LL` + Raw Input (`WM_INPUT`) edge barrier, cursor capture (`ClipCursor`), and `Ctrl+Alt+Esc` panic-exit.

#### [MODIFY] [`files/Cargo.toml`](../files/Cargo.toml) & [`files/src/localfs.rs`](../files/src/localfs.rs)
- Gate `fuser` and `files/src/fuse.rs` to Linux; update `localfs.rs` (`serve`, PC→Phone) to drop `OsStrExt::as_bytes()` and `libc::fcntl`/`poll` (replaced with cross-platform thread deadline reader for `ffmpeg` thumbnails) and synthesize Windows `fattr3` permissions.

#### [MODIFY] [`display/Cargo.toml`](../display/Cargo.toml), [`display/src/audio.rs`](../display/src/audio.rs), [`display/src/capture.rs`](../display/src/capture.rs), [`display/src/input.rs`](../display/src/input.rs)
- Gate Wayland/Portal/D-Bus capture & input backends to Linux.
- **[NEW] `display/src/capture/windows.rs`** (Mirror/Duplicate): `d3d11screencapturesrc` -> `d3d11convert` -> `nvh264enc`/`mfh264enc`/`qsvh264enc`/`x264enc`.
- **`display/src/audio.rs`**: `wasapi2src loopback=true` on Windows.
- **[NEW] `display/src/input/windows.rs`**: `SendInput` (`MOUSEEVENTF_VIRTUALDESK`, `KEYEVENTF_SCANCODE`) + `InitializeTouchInjection`/`InjectTouchInput` + `TabTip.exe` (`ITipInvocation`) OSK.

---

### Phase 3: Windows Desktop GUI (`gvsbuild` GTK4 + libadwaita), System Tray & Auto-Updater

- Add Windows `gvsbuild` (GTK4 >= `4.18`, libadwaita >= `1.7`, Pango/Cairo/GDK-Pixbuf) build environment in `.github/workflows/windows-ci.yml` and `packaging/windows/`.
- Replace `ksni` in [`gui/src/tray.rs`](../gui/src/tray.rs) with `tray-icon` (`Shell_NotifyIconW`) preserving live telemetry tooltip, context menu actions, and background hide-to-tray memory teardown.
- Replace `/proc`, `libc::flock`/`kill`/`malloc_trim`, and `UnixStream` calls in `gui/src/{daemon,display,webcam,crosscontrol,files,mirror,window,theme}.rs` with `platform::{ipc,lock,process}` and Win32 dark-mode detection (`AppsUseLightTheme` registry / WinRT `UISettings`).
- Adapt [`gui/src/cast.rs`](../gui/src/cast.rs) on Windows to implement **Cast to TV (Miracast)** natively via `Windows.Media.Casting.CastingDevicePicker` / Windows Wireless Display (`ms-settings-connectabledevices:devicediscovery`) combined with `wlanapi` Wi-Fi concurrency checks (`ConcurrentSafe` / `SingleChannelRisk` / `WillDropWifi`) so active phone links stay protected just like Linux `v0.4.0`.
- Adapt [`gui/src/updater.rs`](../gui/src/updater.rs) to detect Windows release assets (`.msi` / `-windows-x86_64.zip` / setup `.exe`) and invoke an out-of-process staged updater since Windows locks running `.exe` binaries.

---

### Phase 4: Windows Drivers & Storage Mount (Full Parity)

- **[NEW] `files/src/winmount.rs` & [`files/Cargo.toml`](../files/Cargo.toml)**: Phone storage mount (`mount`) using **`winfsp`** over existing `nfs3_client` + mTLS (mounting `/sdcard` at `P:\` or `%USERPROFILE%\Phone`, including stale-mount cleanup and reconnect).
- **[NEW] `webcam/windows-vcam/` + `webcam/src/output_windows.rs`**: Standalone COM `IMFMediaSource` DLL (`MFCreateVirtualCamera` on Win11 + DirectShow fallback on Win10, placed in `[workspace].exclude` so Linux `--workspace` builds/vendoring stay unaffected) fed by shared-memory frame ringbuffer from `smartconnect-webcam.exe`, preserving live camera flip, torch, zoom, and quality controls.
- **[NEW] `packaging/windows/drivers/idd/` + Extend support in `display/src/capture/windows.rs`**: Integrate permissive open-source signed `IddCx` Virtual Display Driver with IPC/pipe control + `SetDisplayConfig` positioning/rotation/DPI scaling matching `display.json`.

---

### Phase 5: Unified Release Automation & Packaging

#### [NEW] `packaging/windows/` (`smartconnect.wxs` / Inno Setup + firewall/AUMID/drivers)
- Bundles all 8 `.exe` binaries, `gvsbuild` GTK4/libadwaita DLLs & Adwaita icons/schemas, GStreamer Windows DLLs (`webrtcbin`, `libnice`, `d3d11`, `wasapi2`, `opus`, `openh264`/`mf`), WinFsp runtime installer, signed `IddCx` virtual display driver package, elevated `smartconnect_vcam.dll` registration, Start Menu AUMID shortcut (for WinRT Toast actions), and Windows Firewall rules (TCP `52020`, `2049`, UDP `5353`).

#### [NEW] `.github/workflows/release.yml`
- Triggered on `v*` tags (or manual dispatch): runs Linux package builds (`Flatpak`, `RPM`, `Arch`) + `windows-latest` build (`cargo test`, stripped binaries, GStreamer bundle, Windows installer + standalone `.zip` + `.sha256`), attaching both platforms to the same GitHub Release.
- Update [`.agents/skills/github-desktop-updater/SKILL.md`](../.agents/skills/github-desktop-updater/SKILL.md) and [`.agents/skills/website-release-publisher/SKILL.md`](../.agents/skills/website-release-publisher/SKILL.md) so future agent releases publish both Linux and Windows seamlessly.

---

## Verification Plan

### Automated Tests
1. **Cross-Platform Isolation & Linux Regression Gate**: Run `python3 .agents/skills/cross-platform-isolation/scripts/verify_os_isolation.py --strict-refactor` on Linux after every phase (verifies pure-module purity, manifest target isolation, feature unification, packaging invariants, `cargo check --workspace --locked`, and `cargo test --workspace --locked`).
2. **Windows CI Gate (`windows-latest`)**: `cargo test --workspace --locked` (plus separate build/test for excluded COM/driver subprojects) verifying handshake (`tests/handshake.rs`), FEX zip/TLS, NFSv3 `LocalFs`, Named Pipe IPC, Win32 scancode/input packet decoders, and single-instance lock handoff.
3. **Release Artifact Verification**: Automated SHA-256 verification and installer/Flatpak/RPM smoke checks in CI before publishing GitHub Release assets.

### Manual Verification (Windows 10/11 PC + Physical Motorola Phone)
1. Install Windows build on a clean Windows 11 PC; verify firewall rules and tray startup.
2. Pair via QR code from stock Motorola Smart Connect app; confirm app icons download (`fex`), mDNS reconnect, and BLE background wake (`0x5246`).
3. Verify WinRT Toast notifications + inline quick reply, two-way clipboard (with password-manager skip), `LockWorkStation` + unlock reporting, and Wi-Fi hotspot join/cleanup.
4. Verify full-screen mirror & app streaming (`d3d11videosink`), Cross Control multi-DPI edge switching, Phone as Display (Duplicate + audio, then Extend via `IddCx`), Phone Webcam in Chrome/OBS/Teams, and Phone Storage mount + PC Folder share.
