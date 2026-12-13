# GitHub Release Draft (`v0.4.0`)

> Use the fields below when creating the release at
> `https://github.com/Lalitmukesh69/smartconnect-Linux/releases/new`
>
> - **Tag:** `v0.4.0`
> - **Target:** `main`
> - **Release Title:** `Smart Connect for Linux v0.4.0`
> - **Pre-release:** Unchecked *(stable release)*
>
> ## Asset Checklist Before Uploading
> - **Built at `0.4.0` and verified in `dist/` (`(cd dist && sha256sum -c *.sha256)` OK):**
>   - `dist/smartconnect-gui` (`5,185,608 B` / `5.0M`, SHA-256 `dbb56b83ba243def139a6b7d893dcc26a45acacb59cf4d2d60273342bc0064f5`) + `.sha256`
>   - `dist/Smart_Connect-0.4.0-x86_64.flatpak` (`10,373,176 B` / `9.9M`, SHA-256 `b5a83c1e44c36d6f94fd8f9dfbb1f96713ef3b459fd4869fa4dfd9d478bd8b7a`) + `.sha256`
>   - `dist/smartconnect-linux-0.4.0-1.fc44.x86_64.rpm` (`11,491,721 B` / `11M`, SHA-256 `adfc8fe20b846d74bbbc4b89af12cf2e2fa34586f8f1ffd68c5972f21401fb51`) + `.sha256`
>   - `dist/smartconnect-linux-0.4.0-1.fc44.src.rpm` (`97,532,164 B` / `94M`, SHA-256 `dbc67110a9a0dcebc54d45272bd43ab35a1c384eea929368bd9d235264e9bf10`) + `.sha256`
>   - `dist/smartconnect-linux-0.4.0-1-x86_64.pkg.tar.zst` (`15,887,412 B` / `16M`, SHA-256 `bfddee6f3d68be64bd2d668d580ebcba7403b48aaf04329a70cdadfd08a800f4`) + `.sha256`
> - **Skipped for this release (as requested):** `.deb` (`packaging/deb/make-deb.sh`) and `.AppImage` (`packaging/appimage/make-appimage.sh`).
>
> Publish command:
> ```sh
> git tag -a v0.4.0 -m "Smart Connect for Linux v0.4.0"
> git push origin main v0.4.0
> gh release create v0.4.0 \
>   dist/smartconnect-gui \
>   dist/smartconnect-gui.sha256 \
>   dist/Smart_Connect-0.4.0-x86_64.flatpak \
>   dist/Smart_Connect-0.4.0-x86_64.flatpak.sha256 \
>   dist/smartconnect-linux-0.4.0-1.fc44.x86_64.rpm \
>   dist/smartconnect-linux-0.4.0-1.fc44.x86_64.rpm.sha256 \
>   dist/smartconnect-linux-0.4.0-1.fc44.src.rpm \
>   dist/smartconnect-linux-0.4.0-1.fc44.src.rpm.sha256 \
>   dist/smartconnect-linux-0.4.0-1-x86_64.pkg.tar.zst \
>   dist/smartconnect-linux-0.4.0-1-x86_64.pkg.tar.zst.sha256 \
>   --repo Lalitmukesh69/smartconnect-Linux \
>   --title "Smart Connect for Linux v0.4.0" \
>   --notes-file docs/releases/v0.4.0.md
> ```

---

<!-- Copy everything below this line into the "Describe this release" box on GitHub (mirrors docs/releases/v0.4.0.md) -->

# Smart Connect for Linux v0.4.0

## Highlights
- Cast to TV (Miracast): launch and manage GNOME Network Displays directly from the Display tab or Ctrl+K Command Palette across native, Flathub Flatpak, and Flatpak sandbox installs, with automatic Wi-Fi P2P conflict checks to protect active phone connections.
- Major RAM optimization across the workspace: fixed hidden GTK window construction in tray mode (-37.1% background RSS when sharing/auto-mounting), enabled true window teardown on close-to-tray (-29.7% Vulkan RSS / -59.0% anon heap; -31.0% Cairo RSS / -52.9% anon heap), deferred GStreamer init in smartconnect-mirror (-36.0% idle RSS), and trimmed daemon clipboard heap retention (-21.4% RSS / -57.5% anon after 1 MB copy).
- Bug fixes & memory leak elimination: fixed notification tmpfs icon file leaks on close, fixed FUSE inode lookup/forget eviction, prevented RefCell/widget teardown issues across hide/reopen cycles, and switched the default appearance theme to follow your desktop System theme live.
- Flatpak & README demo updates: added org.freedesktop.Flatpak host-spawn permission for sandboxed TV casting, plus updated README walkthrough and per-feature demo GIFs in Media/.

## Download & Verification
- Standalone updater binary: `smartconnect-gui` (`x86_64`, `5,185,608 B` / `4.95 MiB`)
- SHA-256: `dbb56b83ba243def139a6b7d893dcc26a45acacb59cf4d2d60273342bc0064f5`
- Verify checksum:
```sh
echo "dbb56b83ba243def139a6b7d893dcc26a45acacb59cf4d2d60273342bc0064f5  smartconnect-gui" | sha256sum -c -
```
- Also available via Flatpak (`Smart_Connect-0.4.0-x86_64.flatpak`), Fedora RPM/COPR SRPM (`0.4.0-1.fc44`), Arch Linux (`.pkg.tar.zst` / AUR), or `./packaging/install.sh --enable`.

---

## What's Changed

### Cast to TV (Miracast)
- Added a dedicated **Cast to TV (Miracast)** card (`gui/src/cast.rs`, `CastSection` + `CastService`) inside the **Display** tab (below **Arrangement** and above **Phone as display** settings) and wired `action:cast` (*Cast to TV (Miracast)* / *Stop casting to TV*) into the `Ctrl+K` Command Palette (`gui/src/window.rs`, `gui/src/main.rs`) alongside a new vector `IconKind::Cast` icon (`gui/src/theme.rs`). Works independently even when your phone is disconnected.
- Wraps **GNOME Network Displays** cleanly without duplicating a Miracast stack, supporting custom overrides (`$SMARTCONNECT_CAST_BIN`), native `gnome-network-displays` on `$PATH`, host `org.gnome.NetworkDisplays` Flatpak installs (`--die-with-parent`), and transparent `flatpak-spawn --host --watch-bus` execution when running inside Smart Connect's own Flatpak.
- Event-driven, zero-wakeup architecture: runs no polling timers and spawns zero subprocesses at startup, in `--background` tray mode, or on tab switch. Prerequisite checks (`iw list`, `iw dev`, `nmcli`, `flatpak info`, `gst-inspect-1.0`, `org.freedesktop.NetworkManager` / `org.freedesktop.portal.Desktop` D-Bus readiness, and PipeWire socket detection) run on demand only when clicking **Cast to TV** or **Check**.
- Active Wi-Fi & phone-link safety checks: analyzes `iw list` (`Supported interface modes` and `valid interface combinations`), `iw dev`, `nmcli`, `/sys/class/net/<iface>/wireless`, and the daemon's active `pc_address` (`libc::getifaddrs`) to classify `ConcurrentSafe`, `SingleChannelRisk`, `WillDropWifi`, `Unsupported`, and `Unknown`, warning via a confirmation modal (`DialogPrimitive`) before launching if Wi-Fi P2P could interrupt the active phone connection.
- Automatic OS distro install guidance: detects the host OS from `/run/host/os-release` (in Flatpak) or `/etc/os-release` (native) and displays inline copyable install commands for Fedora, Arch Linux, Debian/Ubuntu, and Flathub Flatpak (plus Flatpak permission recovery hints if sandboxed host-spawn is blocked).
- Process ownership persists across window hide/reopen via `AppController`, tracks `Idle` / `Starting` / `Casting` / `Error` passively over `G_MESSAGES_DEBUG=Gnd` pipes and a reaper thread (`async_channel`), and terminates cleanly with zero orphan processes (`PR_SET_PDEATHSIG`, process-group `SIGTERM`/`SIGKILL`, `--die-with-parent`, `--watch-bus`, and `flatpak kill`).

### RAM Usage Optimization & Leak Fixes
- **GUI tray supervision & zero premature window build (`gui/src/files.rs`, `gui/src/share.rs`, `gui/src/window.rs`):** Moved `MountService` and `ShareService` ownership out of `Ui` into `AppController`, so `--background` tray mode keeps FUSE mounts and PC folder sharing running automatically on phone connect without instantiating a hidden GTK4 window (`74,540 KiB -> 46,872 KiB` RSS, `-37.1%`).
- **Real window teardown on hide (`gui/src/window.rs`, `gui/src/apps.rs`, `gui/src/icons.rs`, `gui/src/theme.rs`):** Closing the window to the tray (`hide_ui` + `Ui::prepare_destroy` + `AppsPage::dispose`) now destroys GTK4 widget trees, clears cached textures/Cairo surfaces (`icons::clear_caches`, `theme::trim_hidden`), and returns freed arenas via `libc::malloc_trim(0)` while keeping active mirrors, Cross Control, FUSE mounts, folder shares, and TV casts alive (`182,152 -> 128,112 KiB` Vulkan RSS, `-29.7%`; `118,112 -> 81,472 KiB` Cairo RSS, `-31.0%`).
- **Scaled wallpaper & bounded icon decoding (`gui/src/window.rs`, `gui/src/icons.rs`):** `show_wallpaper` decodes wallpapers at 2x thumbnail cover dimensions via `GdkPixbuf::from_file_at_scale` instead of retaining full-resolution phone images; `IconSlot` creates `adw::Avatar` widgets lazily only on initials fallback, bounds concurrent decodes (`MAX_CONCURRENT_DECODES = 4`), and caps hot decoded icon textures (`MAX_HOT_TEXTURES = 48`).
- **Reduced helper polling & log allocations (`gui/src/share.rs`, `gui/src/webcam.rs`, `gui/src/display.rs`, `gui/src/files.rs`, `gui/src/apps.rs`, `gui/src/palette.rs`, `gui/src/daemon.rs`, `gui/src/crosscontrol.rs`):** Bounded log-tail reads (`read_tail_into`), cleared/shrunk temporary share-log buffers, and reduced unnecessary helper churn.
- **Daemon memory & thread trimming (`src/main.rs`, `src/server.rs`, `src/clipboard.rs`, `src/notifications.rs`, `src/fex_host.rs`, `src/helpers.rs`, `src/control.rs`, `src/sms.rs`, `src/hotspot.rs`, `src/pc_lock.rs`):**
  - Tuned `smartconnectd` Tokio worker threads to `2` (`7 -> 5` runtime threads) and called `libc::malloc_trim(0)` after phone disconnect.
  - Replaced raw up-to-4 MiB retained clipboard strings (`last_synced`) with compact SHA-256 + byte-length tags (`text_tag`), cleared obsolete `current_image` buffers when text replaces selection, clamped outgoing clipboard text (`MAX_TEXT_CHARS = 100_000`), and scheduled TTL pruning of unclaimed clipboard image fex offers (`smartconnectd` 1 MB clipboard RSS `17,168 -> 13,496 KiB`, `-21.4%`; `VmHWM` `17,756 -> 15,232 KiB`; anon `5,976 -> 2,540 KiB`, `-57.5%`).
  - Bounded notification `image_hashes` to `96` entries and fixed tmpfs cleanup on notification dismissal/close.
- **Deferred GStreamer in Mirror host (`mirror/src/main.rs`):** `smartconnect-mirror --host` defers GStreamer, GL, X11, and Wayland sink initialization until a stream session actually begins (`14,952 -> 9,564 KiB` idle RSS, `-36.0%`; `9,320 -> 4,907 KiB` PSS, `-47.3%`; `4,824 -> 1,032 KiB` anon heap, `-78.6%`).
- **File station & FEX memory efficiency (`files/src/main.rs`, `files/src/localfs.rs`, `files/src/router.rs`, `files/src/fuse.rs`, `fex/src/zip.rs`, `fex/src/server.rs`, `fex/src/icons.rs`, `fex/src/http.rs`):**
  - Shared `Arc<Path>` path/inode interning in `LocalFs` across bidirectional lookup tables, zero-DOM byte-buffer JSON assembly (`push_entry_json`) for `READCATEGORYDIR`, semaphore-bounded concurrent thumbnail decoding (`THUMB_SEM = 2`), right-sized Tokio runtimes (`current_thread` for CLI/mount probe; `worker_threads(2)` for `serve`), and `Arc<[u8]>` entry names in `fuse.rs`.
  - Streaming ZIP entry traversal via `zip::visit_all()` for Stored entries without duplicating precompressed app-icon archives in memory, plus shrinking empty offer vectors in `Registry::prune_expired()`.
- **Display & Cross Control framebuffer reduction (`display/src/capture/screencopy.rs`, `crosscontrol/src/layer.rs`, `crosscontrol/src/main.rs`):**
  - Reuses pre-allocated frame memory across screencopy frames via `gst::BufferPool` (`2..6` buffers) instead of per-frame heap/buffer allocations.
  - Replaced full-monitor ARGB `wl_shm` transparent surfaces in `crosscontrol` with a `1x1` buffer scaled by `wp_viewporter`, and deferred layer-shell probing cleanly inside `layer::try_run()`.

### Bug Fixes & Appearance Polish
- **System theme by default (`gui/src/prefs.rs`, `gui/src/theme.rs`, `gui/src/settings.rs`):** Changed `AppearancePrefs::default()`, `AppearancePrefs::sanitized()` fallback, `ThemeMode::from_str` fallback, and initial `ACTIVE_MODE` from `"day"` (Light Mode) to `"system"` (`ThemeMode::System`), while normalizing `"light"` -> `"day"`, `"dark"` -> `"night"`, and `"auto"`/unknown -> `"system"`.
- **Non-portal dark-mode detection & CSS reload guard (`gui/src/theme.rs`):** Added `system_prefers_dark()` fallback (`GTK_THEME` `:dark`/`-dark` and `gtk_application_prefer_dark_theme`) when `StyleManager::system_supports_color_schemes()` is false, and guarded `reload_css()` with `LAST_APPLIED_DARK` to avoid redundant GTK stylesheet parsing on transitions.
- **Live Settings Appearance sync (`gui/src/settings.rs`):** Connected `adw::StyleManager::default().connect_dark_notify` in `SettingsView` (disconnected cleanly in `Drop`) reading `tokens::is_dark_active()` so the Night mode switch and Day/Night/System preview cards update live when the desktop OS polarity changes.
- **Simplified Settings -> Appearance (`gui/src/settings.rs`, `gui/src/theme.rs`, `gui/src/tokens.rs`, `gui/src/window.rs`):** Removed the duplicate **Layout -> Sidebar** (`Expanded` | `Compact`) segmented control along with unused `.sc-seg-control` / `.sc-seg-btn` rules and `--seg-track-bg` / `--seg-active-bg` tokens. Sidebar collapse remains available via the header sidebar toggle button, `Ctrl+B` / `Ctrl+\` / `F9`, and the `< 1000sp` narrow window breakpoint.
- **Notification tmpfs leak fix (`src/notifications.rs`):** Closing or removing notifications now unlinks per-notification `pic-*` and `person-*` files from `$XDG_RUNTIME_DIR/smartconnectd/icons/` and removes corresponding map entries (verified post-clear tmpfs count dropped from 70 files / 110 KiB to 35 files / 55 KiB).
- **FUSE inode eviction fix (`files/src/fuse.rs`):** Implemented `lookups` reference counting and kernel `FORGET` eviction so unreferenced FUSE inodes do not accumulate over long sessions.
- **Background tray & service lifecycle fixes (`gui/src/window.rs`, `gui/src/files.rs`, `gui/src/share.rs`):** Eliminated silent full-window instantiation in `--background` when auto-mount/share triggers, and ensured clean widget/callback detachment on hide without stopping active background services.

### Packaging, Documentation & Media
- **Flatpak manifest (`packaging/flatpak/dev.smartconnect.Linux.json`):** Added `"--talk-name=org.freedesktop.Flatpak"` to `finish-args` so sandboxed Flatpak installs can probe and run host `gnome-network-displays` or `org.gnome.NetworkDisplays` via `flatpak-spawn --host`.
- **README & Feature Walkthrough Media (`README.md`, `Media/`, commits `ecd8455..2948de4`):** Replaced the main walkthrough demo with `Media/main smart connect 0.3.0.gif`, added per-feature demo GIFs (`pairing`, `app streaming`, `wireless second monitor`, `cross control`, `webcam`, `phone storage mount & PC folder sharing`, `notifications & quick reply`, `native desktop app & tray integration`), and aligned 840px demo GIFs directly above feature descriptions.

### Early R&D & In-Progress Tracks (Not Yet Shipped in Code)
- **Wired USB Connectivity (`.notes/usb-connectivity-progress.md`):** Completed Phase 0 APK/framework bytecode analysis (`MotoDesktopCore` `aidlVersion=126`, AOAP and USB NCM/RNDIS paths) and initial live Motorola Edge 50 Neo hardware probes ahead of future wired USB transport implementation.
- **Multi-Arch (`aarch64`) CI & Updater Design:** Architectural plan documented for native `ubuntu-24.04-arm` release builds, 16 KiB Apple Silicon page-size alignment verification, and architecture-aware in-app binary updates (not yet implemented in code).

---

## RAM & Resource Report (Before vs After)

Measured in isolated sandboxed sessions (`XDG_*` temp dirs, private `dbus-daemon`, mock `smartconnectd.sock`, and `gtk4-broadwayd` / Vulkan / Cairo renderers) on 4 CPUs, 7.4 GiB RAM, comparing `HEAD` (`2948de4`, v0.3.0 codebase) against the current v0.4.0 working tree.

### Daemon & Helper Processes

| Workload Scenario | Baseline RSS / Anon | After RSS / Anon | Change (RSS / Anon) |
|---|---:|---:|---|
| `smartconnectd` idle | 11,828 KiB / 1,276 KiB | 11,388 KiB / 1,084 KiB | -440 KiB (-3.7%) / -192 KiB (-15.0%) |
| `smartconnectd` (35 notifs + wallpaper) | 13,124 KiB / 1,932 KiB | 12,488 KiB / 1,532 KiB | -636 KiB (-4.8%) / -400 KiB (-20.7%) |
| `smartconnectd` post-notif-clear (tmpfs) | 13,168 KiB (70 files, 110 KB) | 12,500 KiB (35 files, 55 KB) | -668 KiB (-5.1%) / -50% tmpfs files |
| `smartconnectd` after 1 MB clipboard text | 17,168 KiB / 5,976 KiB (`VmHWM` 17,756K) | 13,496 KiB / 2,540 KiB (`VmHWM` 15,232K) | -3,672 KiB (-21.4%) / -3,436 KiB (-57.5%) |
| `smartconnect-mirror --host` idle | 14,952 KiB / 4,824 KiB (`PSS` 9,320K) | 9,564 KiB / 1,032 KiB (`PSS` 4,907K) | -5,388 KiB (-36.0%) / -3,792 KiB (-78.6%) |
| `smartconnect-files serve` idle | 6,380 KiB / 508 KiB (5 threads) | 6,388 KiB / 472 KiB (3 threads) | +8 KiB (+0.1%) / -36 KiB (-7.1%) |

### GTK GUI (`smartconnect-gui`)

| Scenario | Baseline RSS / PSS / Anon | After RSS / PSS / Anon | RSS Saved | Anon Heap Saved |
|---|---:|---:|---:|---|
| `--background` (`autoMount=false`) | 47,220 / 29,775 / 8,528 KiB | 46,720 / 33,930 / 8,540 KiB | -500 KiB (-1.1%) | +12 KiB |
| `--background` (connected, share/auto-mount ON) | 74,540 / 57,280 / 33,928 KiB | 46,872 / 34,120 / 8,532 KiB | **-27,668 KiB (-37.1%)** | **-25,396 KiB (-74.9%)** |
| Window initial open (Default Vulkan) | 172,668 / 150,566 / 85,280 KiB | 156,052 / 120,159 / 65,936 KiB | **-16,616 KiB (-9.6%)** | **-19,344 KiB (-22.7%)** |
| Window after Apps tab (Default Vulkan) | 182,148 / 158,222 / 90,420 KiB | 162,612 / 142,949 / 71,560 KiB | **-19,536 KiB (-10.7%)** | **-18,860 KiB (-20.9%)** |
| Window hidden to tray (Default Vulkan) | 182,152 / 158,226 / 90,424 KiB | 128,112 / 108,463 / 37,076 KiB | **-54,040 KiB (-29.7%)** | **-53,348 KiB (-59.0%)** |
| Window initial open (Cairo renderer) | 104,436 / 81,450 / 52,344 KiB | 74,720 / 55,826 / 19,880 KiB | **-29,716 KiB (-28.5%)** | **-32,464 KiB (-62.0%)** |
| Window after Apps tab (Cairo renderer) | 120,228 / 95,391 / 63,680 KiB | 89,308 / 68,912 / 33,764 KiB | **-30,920 KiB (-25.7%)** | **-29,916 KiB (-47.0%)** |
| Window hidden to tray (Cairo renderer) | 118,112 / 94,273 / 63,560 KiB | 81,472 / 63,072 / 29,920 KiB | **-36,640 KiB (-31.0%)** | **-33,640 KiB (-52.9%)** |

### Release Binary Sizes (`target/release/*`, Measured Baseline Benchmark Workspace Build & `v0.4.0` Standalone GUI)

| Binary | Size (Bytes) |
|---|---:|
| `smartconnectd` | 11,250,064 B |
| `smartconnect-gui` (`v0.4.0` `dist/smartconnect-gui`) | 5,185,608 B |
| `smartconnect-files` | 5,454,288 B |
| `smartconnect-display` | 4,965,248 B |
| `smartconnect-crosscontrol` | 4,187,040 B |
| `smartconnect-fex` | 3,763,472 B |
| `smartconnect-mirror` | 1,074,944 B |
| `smartconnect-webcam` | 812,760 B |

---

## Verification & Build Status

- `cargo test --workspace --release --locked --no-fail-fast`: **258 passed, 0 failed, 21 ignored** across all 8 workspace crates (`smartconnect-crosscontrol`: 4 passed; `smartconnect-display`: 42 passed / 17 ignored; `smartconnect-fex`: 27 passed; `smartconnect-files`: 28 passed / 1 ignored; `smartconnect-gui`: 62 passed / 2 ignored, including 8 `cast::tests::*`; `smartconnect-linux`: 48 unit + 6 handshake integration passed / 1 ignored; `smartconnect-mirror`: 29 passed; `smartconnect-webcam`: 12 passed). *(Note: an earlier piped `cargo test` run hit a single transient failure in `smartconnect-files`; the full `--no-fail-fast` workspace run subsequently passed 28/28.)*
- Packaging build & check verification (`0.4.0`):
  - Standalone `dist/smartconnect-gui` (`cargo build --release --locked -p smartconnect-gui`): compiled cleanly with 0 errors.
  - Fedora RPM (`./packaging/rpm/make-rpm.sh`): built `.rpm` and offline-vendored `.src.rpm`, passing `desktop-file-validate` and `cargo test --release --workspace --frozen` in `%check`.
  - Flatpak (`./packaging/flatpak/make-flatpak.sh`): built inside GNOME 50 SDK container (`org.gnome.Platform//50`) with AppStream compose passing.
  - Arch Linux (`./packaging/arch/make-arch.sh`): built `.pkg.tar.zst` in `archlinux:latest` container, passed `makepkg` `check()` tests, and regenerated `.SRCINFO` files for both AUR recipes.
  - `(cd dist && sha256sum -c *.sha256)`: all 5 checksum files verified `OK`.
- Isolated runtime & lifecycle checks:
  - Verified `smartconnect-gui --background` (`46,720 KiB` RSS idle, `46,872 KiB` RSS connected with share/auto-mount) and earlier pre-optimization-end idle-wakeup checks with `cast` (`0.00/s` voluntary context switches in `--background` and idle Display tab, 0 idle child spawns).
  - Verified GUI open -> Apps tab -> hide -> reopen -> Files tab cycle with zero panics or critical GTK errors.
  - Verified `flatpak-spawn --host --watch-bus` cleanup leaves zero orphan processes when the parent exits, and validated `packaging/flatpak/dev.smartconnect.Linux.json` JSON syntax.
- **Not yet run on hardware:**
  - Live end-to-end Miracast casting to a physical TV (no `gnome-network-displays` installed on the dev machine and local `phy0`/`phy1` Wi-Fi cards do not advertise `P2P-client`/`P2P-GO`).

---

## Packages & Installation

### 1. Standalone In-App Updater Binary (`smartconnect-gui`, `x86_64`)

Verify checksum:
```sh
echo "dbb56b83ba243def139a6b7d893dcc26a45acacb59cf4d2d60273342bc0064f5  smartconnect-gui" | sha256sum -c -
```

If you are already running Smart Connect (`v0.3.0` or earlier in `~/.local/bin` or `~/.local/opt/smartconnect-linux`):
1. Open **Settings** or App Menu (`...`) and click **Check for Updates...** (or press `Ctrl+K` and type `update`).
2. Click **Update Now**, then click **Restart Smart Connect**.

Standalone frontend replacement (if matching `smartconnectd` and helpers are already installed):
```sh
chmod +x smartconnect-gui
install -m755 smartconnect-gui ~/.local/bin/smartconnect-gui
```

### 2. Flatpak Bundle (Any Linux Distro)
Runs on `org.gnome.Platform//50` with bundled `wl-clipboard`, `avahi` tools (`gdbm`), `xkbcli`, and `--talk-name=org.freedesktop.Flatpak` for host Cast to TV launch:
```sh
flatpak install --user Smart_Connect-0.4.0-x86_64.flatpak
flatpak run dev.smartconnect.Linux
```
- Attached asset: `Smart_Connect-0.4.0-x86_64.flatpak` (`9.9M` / `10,373,176 B`, SHA-256 `b5a83c1e44c36d6f94fd8f9dfbb1f96713ef3b459fd4869fa4dfd9d478bd8b7a`).

### 3. Fedora RPM & COPR Source Package (`.rpm` / `.src.rpm`)
```sh
sudo dnf install ./smartconnect-linux-0.4.0-1.fc44.x86_64.rpm
systemctl --user enable --now smartconnectd
```
- Attached assets:
  - `smartconnect-linux-0.4.0-1.fc44.x86_64.rpm` (`11M` / `11,491,721 B`, SHA-256 `adfc8fe20b846d74bbbc4b89af12cf2e2fa34586f8f1ffd68c5972f21401fb51`)
  - `smartconnect-linux-0.4.0-1.fc44.src.rpm` (`94M` / `97,532,164 B`, SHA-256 `dbc67110a9a0dcebc54d45272bd43ab35a1c384eea929368bd9d235264e9bf10`, offline-vendored for Fedora COPR)

### 4. Arch Linux Package & AUR Metadata (`.pkg.tar.zst` / AUR)
```sh
sudo pacman -U ./smartconnect-linux-0.4.0-1-x86_64.pkg.tar.zst
systemctl --user enable --now smartconnectd
```
- Attached asset: `smartconnect-linux-0.4.0-1-x86_64.pkg.tar.zst` (`16M` / `15,887,412 B`, SHA-256 `bfddee6f3d68be64bd2d668d580ebcba7403b48aaf04329a70cdadfd08a800f4`)
- Updated AUR `.SRCINFO` and `PKGBUILD` recipes live under `packaging/arch/aur/`.

### 5. Full Install from Source (Fedora, Ubuntu, Debian, Arch)
```sh
git clone https://github.com/Lalitmukesh69/smartconnect-Linux.git
cd smartconnect-Linux
./packaging/install.sh --enable
```

## Requirements

- 64-bit Linux (`x86_64`), Wayland or X11
- GTK4 >= `4.18`, libadwaita >= `1.7`, GStreamer (`gst-plugins-good`, `gst-plugins-bad`, `libnice`, `gst-libav`), Avahi, BlueZ, `wl-clipboard`
- Optional for **Cast to TV (Miracast)**: `gnome-network-displays` (native or `org.gnome.NetworkDisplays` Flatpak), `NetworkManager`, `wpa_supplicant`, PipeWire, `xdg-desktop-portal`, and a Wi-Fi adapter supporting `P2P-client`/`P2P-GO`
