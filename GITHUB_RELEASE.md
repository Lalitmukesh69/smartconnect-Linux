# GitHub Release Draft (`v0.5.0`)

> **LOCAL DRAFT ONLY** — do not publish yet until versions are bumped from `0.5.0-dev` to `0.5.0`, `dist/` packages are rebuilt, and `<SIZE_TBD>` / `<SHA256_TBD>` placeholders are filled in.
>
> Target URL when ready: `https://github.com/Lalitmukesh69/smartconnect-Linux/releases/new`
>
> - **Tag:** `v0.5.0` *(not created yet)*
> - **Target:** `main`
> - **Release Title:** `Smart Connect for Linux v0.5.0`
> - **Pre-release:** Unchecked *(stable release)*
>
> ## Asset Checklist Before Uploading
> - [ ] `dist/smartconnect-gui` + `.sha256` (`<SHA256_TBD>`)
> - [ ] `dist/Smart_Connect-0.5.0-x86_64.flatpak` + `.sha256` (`<SHA256_TBD>`)
> - [ ] `dist/smartconnect-linux-0.5.0-1.fc44.x86_64.rpm` + `.sha256` (`<SHA256_TBD>`)
> - [ ] `dist/smartconnect-linux-0.5.0-1.fc44.src.rpm` + `.sha256` (`<SHA256_TBD>`)
> - [ ] `dist/smartconnect-linux-0.5.0-1-x86_64.pkg.tar.zst` + `.sha256` (`<SHA256_TBD>`)
>
> Publish command (run only after assets are built and checksums updated):
> ```sh
> git tag -a v0.5.0 -m "Smart Connect for Linux v0.5.0"
> git push origin main v0.5.0
> gh release create v0.5.0 \
>   dist/smartconnect-gui \
>   dist/smartconnect-gui.sha256 \
>   dist/Smart_Connect-0.5.0-x86_64.flatpak \
>   dist/Smart_Connect-0.5.0-x86_64.flatpak.sha256 \
>   dist/smartconnect-linux-0.5.0-1.fc44.x86_64.rpm \
>   dist/smartconnect-linux-0.5.0-1.fc44.rpm.sha256 \
>   dist/smartconnect-linux-0.5.0-1.fc44.src.rpm \
>   dist/smartconnect-linux-0.5.0-1.fc44.src.rpm.sha256 \
>   dist/smartconnect-linux-0.5.0-1-x86_64.pkg.tar.zst \
>   dist/smartconnect-linux-0.5.0-1-x86_64.pkg.tar.zst.sha256 \
>   --repo Lalitmukesh69/smartconnect-Linux \
>   --title "Smart Connect for Linux v0.5.0" \
>   --notes-file docs/releases/v0.5.0.md
> ```

---

<!-- Copy everything below this line into the "Describe this release" box on GitHub (mirrors docs/releases/v0.5.0.md) -->

# Smart Connect for Linux v0.5.0

> **Status:** Local pre-release draft — workspace crates are currently at `0.5.0-dev`, `packaging/` and `Website/` remain at `0.4.0`, and release binaries/checksums/GitHub tag have not been built or published yet.

## Highlights
- **Wired USB Connectivity (Zero-BLE & Zero-Wi-Fi):** Automatically detects Linux USB NCM/RNDIS network links (`cdc_ncm`, `cdc_ether`, `rndis_host`, `VID 0x22b8`), advertises `_readyfor._tcp` via Avahi, answers `/readyfor/rdp` discovery handshakes directly over USB, and connects to unmodified Motorola phones over a cable in `< 1 s` with Bluetooth and Wi-Fi off — with zero runtime `adb` calls.
- **Transport-Aware Routing & Fast Failover:** Separates transient USB endpoints from persisted Wi-Fi `phone-endpoints.json`, puts `"usb"` ahead of `"wifi"` in invite `policies`, monitors `RTMGRP_LINK | RTMGRP_IPV4_IFADDR` netlink events for sub-second attach/detach handling, and adds NetworkManager DHCP lease fallback when `/proc/net/arp` has not resolved yet.
- **Helper Alignment Across USB & Wi-Fi Switches:** Removes stale `pcAddress` caching in `smartconnect-mirror`, pins WebRTC ICE candidates in `smartconnect-webcam` to the daemon's active `pcAddress`, refreshes File Station offer IPs on handshake, and watches `transportGeneration` so `smartconnect-files mount` reconnects automatically on transport changes.
- **Clean GUI Shutdown & Orphan Prevention:** Adds `SIGTERM`/`SIGINT` handlers in `smartconnect-gui`, installs `PR_SET_PDEATHSIG` on `smartconnect-files mount` and `serve`, adds bounded `terminate_and_wait` fallback to `SIGKILL` plus stale mount cleanup on exit, and releases the `gio::ApplicationHoldGuard` so quitting never hangs or leaves orphan helpers behind.
- **Cross-Platform OS Isolation & Windows Roadmap:** Adds the deferred Windows port plan (`docs/windows-port-plan.md`) and the automated `verify_os_isolation.py` guardrail keeping all 29 shared Rust modules 100% OS-agnostic and Linux packaging invariants intact.

## Download & Verification
- **Status:** Release binaries for `v0.5.0` have **not** been compiled or uploaded yet. Replace the placeholders below once `v0.5.0` artifacts are built into `dist/` and tagged.
- Standalone updater binary: `smartconnect-gui` (`x86_64`, `<SIZE_TBD>`)
- SHA-256: `<SHA256_TBD>`
- Verify checksum:
```sh
echo "<SHA256_TBD>  smartconnect-gui" | sha256sum -c -
```
- Planned release packages: Flatpak (`Smart_Connect-0.5.0-x86_64.flatpak`), Fedora RPM/COPR SRPM (`0.5.0-1.fc44`), Arch Linux (`.pkg.tar.zst` / AUR), or `./packaging/install.sh --enable`.

---

## What's Changed

### Wired USB Connectivity & Zero-BLE Discovery
- **Linux USB NIC detection (`src/usb.rs`, `src/lib.rs`):** Added isolated sysfs (`/sys/class/net/<iface>`) and procfs (`/proc/net/{route,arp}`) detection for wired USB network links (`cdc_ncm`, `cdc_ether`, `rndis_host`, `cdc_mbim`, `ipheth`, `cdc_subset`, `ax88179_178a`, `r8152`, `asix`, `plusb`), capturing interface name, local IPv4, prefix length, gateway, neighbor IP, driver, `VID` (`0x22b8` / `0x18d1`), link speed (`speed_mbps`), and carrier state while rejecting USB Wi-Fi adapters.
- **NetworkManager DHCP neighbor fallback (`src/usb.rs`):** Added `build_usb_links_with_nm` / `nm_dhcp_server_for_iface` to read `dhcp4.dhcp_server_identifier=`, `dhcp4.next_server=`, and `next-server=` from `/run/NetworkManager/devices/<ifindex>` when `/proc/net/arp` does not yet hold a usable entry.
- **Zero-BLE `_readyfor._tcp` advertising & `/readyfor/rdp` endpoint (`src/discovery.rs`, `src/main.rs`):**
  - Added `advertise_usb` (`avahi-publish -s ... _readyfor._tcp` with `appType=1`, `type=4`, `os=6`, `cap=0`, `timestamp`, `fp`, `appVer`, `verName`, `verCode`, `scType=2`) so Motorola's `UsbDiscoveryManager` finds the PC automatically over USB without Bluetooth or Wi-Fi.
  - Added `serve_usb_rdp` on `/readyfor/rdp` (`UsbWsGattManager` / `R4UsbChannel`), coalescing `serviceId:1 action:1` with `serviceId:19 cmd:0 reqId:N` (with a `250 ms` fallback) to emit a single USB-scoped `cmd:1` invite matching `reqId` (supporting both plaintext USB handshake and encrypted binary frames).
- **Explicit USB vs Wi-Fi invite policies (`src/invite.rs`, `src/discovery.rs`, `src/ble_connect.rs`):**
  - Added `policies_json(wifi_ips, usb_ips)` to emit `{"usb": [...]}` ahead of `{"wifi": [...]}` while deduplicating USB IPs out of `"wifi"` and omitting empty lists, plus `Invite::with_usb_ips`, `invite_json_for`, and `sealed_invite_for_transport`.
  - Scoped `dial_phone`, `/readyfor/mdns` `cmd:0` replies, and `ble_connect::connect_for` wakes to the active/requested `Transport` (`Usb`, `Wifi`, or `Auto`).
- **Session isolation, offline startup & fast failover (`src/server.rs`, `src/reconnect.rs`, `src/main.rs`):**
  - Separated ephemeral USB discovery state (`phone_usb_mdns`, `usb_phone_ip`, `usb_links`) from persisted Wi-Fi `phone-endpoints.json` so transient USB addresses never overwrite Wi-Fi endpoints.
  - Replaced the single shared kick `Notify` with per-session `ActiveSession` handles (`drop_active_for_switch`) and added `Transport` (`auto`/`usb`/`wifi`) and `UsbChange` tracking (`changed`, `plugged_in`, `unplugged_active_usb`).
  - Allowed `smartconnectd` to start cleanly with no active LAN or USB IPv4 address (`"no active LAN or USB IPv4 address yet; waiting for Wi-Fi or USB cable"`), prioritized USB NIC IPv4s ahead of Wi-Fi/LAN in `detect_lan_ips()` / `order_lan_ips()`, and probed all candidate USB/Wi-Fi phone endpoints during auto-reconnect.
  - Expanded `reconnect::watch_system` to react to `RTMGRP_LINK | RTMGRP_IPV4_IFADDR` netlink updates, immediately populate `usb_phone_address` in `remember_phone_ip`, and run bounded `500 ms` follow-up checks (6 retries) whenever `has_unresolved_usb_neighbor()` is true.
- **Control socket API & status fields (`src/control.rs`, `src/status.rs`, `docs/control-socket-api.md`):**
  - Extended `connect` to accept JSON `{"cmd":"connect","transport":"auto|usb|wifi"}` and added `{"cmd":"switch_transport","transport":"usb|wifi|auto"}` to switch between USB and Wi-Fi without marking the phone user-disconnected.
  - Added `StatusHub::update_if` to suppress redundant `subscribe` frames and added seven additive `PhoneStatus` fields: `transport`, `transportGeneration`, `usbAvailable`, `usbInterface`, `usbPcAddress`, `usbPhoneAddress`, and `usbSpeedMbps`.

### Helper Transport Alignment
- **`smartconnect-files` (`files/src/daemon.rs`, `files/src/fuse.rs`, `files/src/main.rs`, `files/src/responder.rs`):**
  - Parsed `transportGeneration` in `daemon::daemon_status()` and tracked it in `fuse::Core::transport_gen` so idle mounted sessions detect daemon transport switches and reconnect NFSv3-on-mTLS automatically.
  - Updated `responder::run` to accept `ip_pinned` and refresh `pcAddress` from the daemon on each handshake when unpinned, immediately sending an updated `type:1` reply when the host IP shifts between Wi-Fi and USB.
- **`smartconnect-mirror` (`mirror/src/main.rs`):** Removed the 30-second `cached_pc_address` cache so every new stream session queries the daemon's live `pcAddress`.
- **`smartconnect-webcam` (`webcam/src/main.rs`, `webcam/src/proto.rs`):** Added `daemon_pc_address()` and `keep_local_candidate_for(candidate, pc_address, phone_ip)` so WebRTC ICE prioritizes the daemon's active `pcAddress` over `/24` fallback across USB and Wi-Fi links.

### Clean GUI Shutdown & Helper Orphan Prevention
- **Signal handling (`gui/src/main.rs`):** Registered `glib::unix_signal_add_local` handlers for `SIGTERM` and `SIGINT` (`#[cfg(unix)]`) to invoke `ctrl.shutdown()` and `app.quit()` cleanly instead of exiting abruptly.
- **FUSE mount helper safety (`gui/src/files.rs`):** Added an async-signal-safe `pre_exec` hook on `smartconnect-files mount` resetting `SIGINT`/`SIGTERM` to `SIG_DFL` and setting `prctl(PR_SET_PDEATHSIG, SIGTERM)`. Extracted `terminate_and_wait(child, grace_iters)` to try graceful exit, send `SIGTERM`, wait up to `400 ms`, and fall back to `SIGKILL` + `wait()` so unresponsive FUSE helpers cannot hang close/quit. Added `cleanup_mount(&dir)` in `MountService::shutdown()`.
- **PC folder share helper safety (`gui/src/share.rs`):** Added the matching `pre_exec` hook (`SIG_DFL` for `SIGINT`/`SIGTERM` + `PR_SET_PDEATHSIG`) on `smartconnect-files serve` so the share server cannot survive `smartconnect-gui` exit.
- **Prompt process exit (`gui/src/window.rs`):** Released `self.hold` (`gio::ApplicationHoldGuard`) in `AppController::shutdown()` so `adw::Application` terminates immediately after service teardown completes.

### Cross-Platform Isolation, Documentation & Versioning
- **OS isolation guardrails & Windows roadmap (`.agents/skills/cross-platform-isolation/`, `docs/windows-port-plan.md`, `docs/index.md`):**
  - Added the deferred cross-platform Windows 10/11 port plan (`main` stays 100% Linux-releasable; `feat/windows-support` tracks future Windows parity across Phases 0–5 using `gvsbuild` GTK4/libadwaita, `WinFsp`, signed `IddCx` VDD, and a custom COM virtual camera DLL).
  - Added the `cross-platform-isolation` skill, crate boundary & Linux packaging invariants references, and `verify_os_isolation.py` checker enforcing zero OS-specific code in shared modules, `Cargo.toml` anchors, and the 8-binary Linux inventory.
- **USB R&D notes & test runbook (`.notes/usb-connectivity-progress.md`, `.notes/usb-connectivity-testing-runbook.md`, `.notes/index.md`):** Recorded the Edge 50 Neo (`09.0.4.005.0`, `aidlVersion=126`) bytecode audit confirming AOAP data tunneling (`ak7.read` / `Api.tunnel_OpenAsServer`) is unused and `setNcmFunction` + `JmDNS` is the active wired transport, explained `ParingActivity` AOAP NPE and lazy `nk7` init, and logged live test results and runbook steps.
- **README v0.4.0 follow-up (`README.md`, commit `7eda601`):** Committed immediately after the `v0.4.0` tag to document Cast to TV, Flatpak/RPM/Arch packages, and updated feature status rows.
- **Workspace `0.5.0-dev` version bump (commits `924344b`..`3ea99ae`):** Bumped `Cargo.toml`, all 7 member crate manifests (`crosscontrol`, `display`, `fex`, `files`, `gui`, `mirror`, `webcam`), `Cargo.lock`, and `noctalia-plugin/smart-connect/manifest.json` from `0.4.0` to `0.5.0-dev`.

---

## Live Hardware Verification (Motorola Edge 50 Neo `ZD222Q86CH`)

Executed against stock `com.motorola.mobiledesktop` `09.0.4.005.0` (`aidlVersion=126`, no root, no extra APKs) on Fedora Linux (`enp4s0f3u2` `192.168.201.219` <-> `192.168.201.65`, `480 Mbps`):

- **Zero-BLE / zero-Wi-Fi USB connect:** Connected in `< 1 s` with phone Bluetooth turned off, phone Wi-Fi disconnected, and `smartconnectd --no-ble --no-ble-wake`; verified `phone-endpoints.json` stayed unpolluted by USB IPs.
- **Control, telemetry & FEX:** Verified `transport: "usb"`, `transportGeneration`, `usbPhoneAddress: "192.168.201.65"`, wallpaper (`782,529 B`), `subscribe` events, and `smartconnect-fex fetch-app-icons` (`93/96` icons).
- **Clipboard (PC -> Phone):** Verified `wl-copy` sent `svc 9 cmd 3` and appeared in `ShareHubClipboardManager` (`svc 9` NEGO bidirectional).
- **SMS (`svc 204`):** Verified `sms_threads` and `sms_thread` synced 6 conversations (`enabled: true`).
- **Cross Control (`svc 26` + `svc 25`):** Verified `smartconnect-crosscontrol --accept` armed (`cmd 1`), accepted (`1200x2670`, `supportTouch: true`), merged tile cap `26`, and stopped (`cmd 5`/`cmd 6`).
- **Mirroring & app streaming (`smartconnect-mirror`):** Verified `--desktop` and `--app com.google.android.calculator` bound ICE strictly to `192.168.201.219`, reached `ICE: Completed` (`H.264`), received video, and closed cleanly via `--close`.
- **Webcam & File Station:** Verified earlier on the USB link: `smartconnect-webcam --start` (`87 frames`, `20.7 fps`, `1280x720`), `smartconnect-files list`, `mount`, and `serve` (`MOUNT_SUCCESS`).
- **USB disconnect & reconnect failover:** `nmcli device disconnect enp4s0f3u2` tore down the USB session (`transportGeneration` `1 -> 2`, `connected: false`, `usbAvailable: false`); re-activating + `EXTERNAL_SETUP` re-resolved `usbPhoneAddress` via the `500 ms` poll and reconnected over `_readyfor._tcp` (`transportGeneration: 3`).
- **Deferred / environment-bound items:**
  - `smartconnect-display` live extend/mirror testing over USB was intentionally skipped per user direction.
  - Live RF Wi-Fi <-> USB round-trip switching could not keep `wlan0` associated (AP RSSI `-92..-96 dBm`); `switch_transport` to `"wifi"` failed cleanly with `ok: false`.

---

## Verification & Build Status

- `python3 .agents/skills/cross-platform-isolation/scripts/verify_os_isolation.py` (includes `cargo check --workspace --locked` and `cargo test --workspace --locked`): **passed — 266 passed, 0 failed, 21 ignored**
  - `smartconnect-crosscontrol`: 4 passed
  - `smartconnect-display`: 42 passed, 17 ignored
  - `smartconnect-fex`: 27 passed
  - `smartconnect-files`: 28 passed, 1 ignored
  - `smartconnect-gui`: 62 passed, 2 ignored
  - `smartconnect-linux` (unit + `tests/handshake.rs`): 56 unit + 6 integration passed, 1 ignored
  - `smartconnect-mirror`: 29 passed
  - `smartconnect-webcam`: 12 passed
- OS-isolation & packaging checks: all **29** pure shared Rust modules verified 100% OS-agnostic; root `Cargo.toml` anchors, 8 workspace manifests, and 8-binary Linux packaging inventory verified intact; **zero** runtime `adb` calls in `src/`.
- `smartconnect-gui` targeted test run (`cargo test -p smartconnect-gui --locked`) after the shutdown/orphan-prevention changes: **62 passed, 0 failed, 2 ignored**.
- **Not yet run for `v0.5.0`:** Release binary builds (`dist/smartconnect-gui`), Flatpak / RPM / COPR SRPM / Arch `.pkg.tar.zst` packaging, and live GUI `SIGTERM` / wedged-FUSE manual stress test.

---

## Pre-Release Checklist (Before Tagging & Publishing `v0.5.0`)
1. Review and finalize these release notes.
2. Bump versions from `0.5.0-dev` / `0.4.0` to `0.5.0` across:
   - `Cargo.toml`, all 7 member `*/Cargo.toml`, `Cargo.lock`, `noctalia-plugin/smart-connect/manifest.json`
   - `packaging/arch/PKGBUILD`, `packaging/arch/aur/*`, `packaging/rpm/smartconnect-linux.spec`, `packaging/flatpak/dev.smartconnect.Linux.metainfo.xml`
3. Build release binaries & packages into `dist/` and compute/verify `.sha256` checksums (`smartconnect-gui`, `.flatpak`, `.rpm`, `.src.rpm`, `.pkg.tar.zst`).
4. Replace `<SIZE_TBD>` and `<SHA256_TBD>` placeholders in `docs/releases/v0.5.0.md` and `GITHUB_RELEASE.md`, update `CHANGELOG.md` date, and sync `Website/` via `.agents/skills/website-release-publisher/scripts/update_website_version.py`.
5. Commit, create annotated tag `v0.5.0`, push `main v0.5.0`, and publish the GitHub Release via `gh release create`.

---

## Requirements

- 64-bit Linux (`x86_64`), Wayland or X11
- GTK4 >= `4.18`, libadwaita >= `1.7`, GStreamer (`gst-plugins-good`, `gst-plugins-bad`, `libnice`, `gst-libav`), Avahi (`avahi-tools` / `avahi-utils` for `avahi-publish` zero-BLE `_readyfor._tcp` USB discovery), BlueZ, `wl-clipboard`
- Optional for **Cast to TV (Miracast)**: `gnome-network-displays` (native or `org.gnome.NetworkDisplays` Flatpak), `NetworkManager`, `wpa_supplicant`, PipeWire, `xdg-desktop-portal`, and a Wi-Fi adapter supporting `P2P-client`/`P2P-GO`
