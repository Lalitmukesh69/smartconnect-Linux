# Crate & Module OS Boundaries (98 Rust Files)

Reference map across all 8 workspace crates documenting which files are pure shared logic, which are Linux-only, and how mixed files split into clean `linux.rs` / `windows.rs` backends.

---

## 1. Async Runtime Invariants (Do Not Unify!)

Different binaries deliberately use lightweight runtimes tailored to their workloads:
- `smartconnectd` (`src/`), `smartconnect-fex` (`fex/`), `smartconnect-files` (`files/`): **`tokio`** (`worker_threads(2)` in daemon/serve; `current_thread` for CLI probes).
- `smartconnect-display` (`display/`), `smartconnect-crosscontrol` (`crosscontrol/`): **`async-io`** (required by `ashpd` and `reis`; **must never pull in `ashpd/tokio`**) + GLib main loop (`display`).
- `smartconnect-mirror` (`mirror/`), `smartconnect-webcam` (`webcam/`): **GLib main loop** + `std::thread` (`GStreamer`).
- `smartconnect-gui` (`gui/`): **GTK4 / GLib (`gio::spawn_blocking` + `async-channel`)** — intentionally free of `tokio`.

**Rule:** Never force `tokio` into `display`, `crosscontrol`, `mirror`, `webcam`, or `gui` on Linux to accommodate Windows WinRT/Win32 APIs. Contain any Windows runtime or STA thread strictly inside `windows.rs`.

---

## 2. Crate-by-Crate Boundary Classification

### A. Root Daemon (`src/` — 22 files)
- **Pure Shared (must remain 100% OS-agnostic):**
  - `src/proto.rs` *(move `"Linux PC"` literal in `device_status_msg` to `platform::device_model()`)*
  - `src/sms.rs`, `src/webcam.rs`, `src/fex_host.rs`
  - `src/invite.rs`, `src/pairing.rs`, `src/app_icons.rs` *(delegates file/lock helpers to `platform`)*
- **Linux-Only Backends (`linux.rs` / `#[cfg(target_os = "linux")]`):**
  - `src/ble.rs` (`bluer` GATT peripheral)
  - `src/ble_connect.rs` (`bluer` GATT central wake -> pair with WinRT `windows.rs`)
  - `src/pc_lock.rs` (`loginctl`/`Noctalia`/`zbus` -> extract `is_lock_request` & `state_msg`, pair with `LockWorkStation` + `WTSRegisterSessionNotification`)
- **Mixed (Shared Core + `os` Module Split):**
  - `src/control.rs` -> shared JSON dispatch + `platform::ipc`
  - `src/clipboard.rs` -> shared `Session` / `LocalClipboard` + `clipboard/{linux,windows}.rs`
  - `src/discovery.rs` -> shared AES-GCM `seal`/`open`/WS dial + `discovery/{linux,windows}.rs` (`avahi` vs WinDNS/`mdns-sd`)
  - `src/helpers.rs` -> shared request/env helpers + `platform::{process,lock}`
  - `src/hotspot.rs` -> shared `HotspotConfig` / `Event` state machine + `hotspot/{linux,windows}.rs` (`nmcli` vs `wlanapi`)
  - `src/identity.rs` -> shared RSA-2048/cert/nonce + `platform::dirs` & `os::product_name()`
  - `src/notifications.rs` -> shared dedup/coalescing/mute/avatar logic + `notifications/{linux,windows}.rs` (`zbus`+`reply.qml` vs WinRT Toast inline reply)
  - `src/reconnect.rs` -> shared backoff/probe/`if_addrs` + `reconnect/{linux,windows}.rs` (`NETLINK_ROUTE`/`CLOCK_BOOTTIME` vs `NotifyIpInterfaceChange`/`WM_POWERBROADCAST`)
  - `src/server.rs`, `src/status.rs`, `src/main.rs`, `src/lib.rs` -> `platform::dirs`, cross-platform shutdown, Linux-only `libc::malloc_trim(0)` & `/sys/class/power_supply` battery helper.

### B. Desktop GUI (`gui/src/` — 23 files)
- **Pure Shared GTK4/UI (zero OS imports):**
  - `gui/src/components.rs`, `gui/src/tokens.rs`, `gui/src/palette.rs`, `gui/src/settings.rs`
- **Linux-Only (`#[cfg(target_os = "linux")]`):**
  - `gui/src/lifecycle.rs` (`systemctl --user`, `.desktop` autostart -> Windows startup/task scheduler equivalent)
  - `gui/src/setup.rs` (AppImage/Flatpak/ufw/firewalld onboarding -> Windows firewall/onboarding check if needed)
  - `gui/src/tray.rs` (`ksni` D-Bus -> extract `Command`, `State`, `PhoneTelemetry` view-model, pair with `tray-icon` `Shell_NotifyIconW`)
  - `gui/src/cast.rs` (GNOME Network Displays -> pair with Windows `CastingDevicePicker` / `wlanapi` check)
- **Mixed (GTK4 UI stays shared; OS glue uses `platform` / `os`):**
  - `gui/src/main.rs`, `gui/src/theme.rs`, `gui/src/window.rs` *(keep `malloc_trim` Linux-only)*
  - `gui/src/icons.rs`, `gui/src/lastdevice.rs`, `gui/src/prefs.rs`, `gui/src/daemon.rs`
  - `gui/src/mirror.rs`, `gui/src/apps.rs`, `gui/src/crosscontrol.rs`, `gui/src/display.rs`, `gui/src/webcam.rs`, `gui/src/files.rs`, `gui/src/share.rs`, `gui/src/updater.rs`

### C. Wireless Second Display (`display/src/` — 19 files)
- **Linux-Only Capture & Input (11 files under `#[cfg(target_os = "linux")]`):**
  - `display/src/capture/{gnome,hyprland,kwin,mutter,niri,portal,screencopy,sway}.rs`
  - `display/src/input/{kwin,mutter,wlr}.rs`
- **Shared Core + Windows Backends:**
  - `display/src/opts.rs`, `display/src/ice.rs` (`if_addrs` replaces `libc::getifaddrs`), `display/src/audio.rs` (`pulsesrc`/`pipewiresrc` vs `wasapi2src loopback=true`), `display/src/capture.rs` (add `capture/windows.rs`), `display/src/input.rs` (extract pure packet/gesture `Translator`, add `input/windows.rs`), `display/src/desktop.rs` (gate Wayland compositor logic, add Win32 `EnumDisplayMonitors`/`SetDisplayConfig`), `display/src/session.rs` & `display/src/main.rs`.

### D. Screen & App Mirroring (`mirror/src/` — 7 files)
- **Pure Shared (zero OS imports):** `mirror/src/actions.rs`, `mirror/src/keys.rs`, `mirror/src/resize.rs`, `mirror/src/views.rs`
- **Mixed:** `mirror/src/ice.rs` (`if_addrs` instead of `ip -j`), `mirror/src/icons.rs` (`platform::dirs`), `mirror/src/main.rs` (split `x11rb`/`glimagesink`/`hyprctl` into `linux.rs` vs `d3d11videosink`/Win32 `HWND` into `windows.rs`).

### E. Cross Control (`crosscontrol/src/` — 4 files)
- **Pure Shared (zero OS imports):** `crosscontrol/src/core.rs`
- **Linux-Only:** `crosscontrol/src/layer.rs`, `crosscontrol/src/portal.rs`
- **Mixed:** `crosscontrol/src/main.rs` (add `crosscontrol/src/windows.rs` + `platform::{ipc,dirs,lock}`).

### F. Files & Storage (`files/src/` — 10 files)
- **Pure Shared (zero OS imports):** `files/src/nfs.rs`, `files/src/router.rs`, `files/src/server.rs`, `files/src/tls.rs`
- **Linux-Only:** `files/src/fuse.rs` *(extract pure `Inodes` / `next_step` / `backoff`, pair with `winmount.rs` using `winfsp`)*
- **Mixed:** `files/src/cert.rs`, `files/src/daemon.rs`, `files/src/responder.rs`, `files/src/localfs.rs`, `files/src/main.rs`.

### G. File Exchange (`fex/src/` — 10 files)
- **Pure Shared (zero OS imports):** `fex/src/{lib,client,frame,http,mock_tests,server,tls,zip}.rs`
- **Mixed:** `fex/src/icons.rs` (`FetchLock` + `default_cache_dir` via `platform`), `fex/src/main.rs` (`platform::ipc`).

### H. Webcam (`webcam/src/` — 3 files)
- **Pure Shared (zero OS imports):** `webcam/src/proto.rs`
- **Linux-Only:** `webcam/src/output.rs` (`v4l2loopback`/PipeWire -> pair with `output_windows.rs`)
- **Mixed:** `webcam/src/main.rs` (`platform::{ipc,dirs,lock}` + D3D11/shared-memory sink on Windows).
