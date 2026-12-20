# Smart Connect for Linux v0.5.0

## Highlights

- Smart Connect now connects over a USB cable with Bluetooth and Wi-Fi both off. It detects Linux USB NCM/RNDIS network links (`cdc_ncm`, `cdc_ether`, `rndis_host`, `VID 0x22b8`), advertises `_readyfor._tcp` via Avahi, and answers `/readyfor/rdp` discovery handshakes directly over USB. Unmodified Motorola phones connect in `< 1 s` with zero runtime `adb` calls.
- Routing is now transport aware, with fast failover. The daemon keeps transient USB endpoints separate from the persisted Wi-Fi `phone-endpoints.json`, puts `"usb"` ahead of `"wifi"` in invite `policies`, and watches `RTMGRP_LINK | RTMGRP_IPV4_IFADDR` netlink events for sub-second attach and detach handling. It also falls back to a NetworkManager DHCP lease when `/proc/net/arp` has not resolved yet.
- The helpers follow the active transport when you switch between USB and Wi-Fi. `smartconnect-mirror` no longer caches a stale `pcAddress`, `smartconnect-webcam` pins WebRTC ICE candidates to the daemon's active `pcAddress`, File Station offers refresh their IPs on handshake, and `smartconnect-files mount` watches `transportGeneration` and reconnects automatically when the transport changes.
- `smartconnect-gui` now shuts down cleanly and leaves no orphaned helpers. It handles `SIGTERM` and `SIGINT`, installs `PR_SET_PDEATHSIG` on `smartconnect-files mount` and `serve`, uses a bounded `terminate_and_wait` that falls back to `SIGKILL`, cleans up stale mounts on exit, and releases the `gio::ApplicationHoldGuard`, so quitting never hangs or leaves orphan helpers behind.
- The deferred Windows port plan is in `docs/windows-port-plan.md`, and the automated `verify_os_isolation.py` check keeps all 29 shared Rust modules 100% OS-agnostic and the Linux packaging invariants intact.

## Download and verification

- Standalone updater binary: `smartconnect-gui` (`x86_64`)
- Packages (this initial `v0.5.0` drop): Arch Linux (`smartconnect-linux-0.5.0-1-x86_64.pkg.tar.zst` / AUR), or install from scratch with `./packaging/install.sh --enable` (Flatpak and Fedora RPM/COPR SRPM packages for `v0.5.0` will be added later)

Every asset has a matching `.sha256` file. To verify one, download both into the same directory and run:

```sh
sha256sum -c smartconnect-gui.sha256
```

## What's changed

### Wired USB connectivity and zero-BLE discovery

- Linux USB NIC detection (`src/usb.rs`, `src/lib.rs`): added isolated sysfs (`/sys/class/net/<iface>`) and procfs (`/proc/net/{route,arp}`) detection for wired USB network links (`cdc_ncm`, `cdc_ether`, `rndis_host`, `cdc_mbim`, `ipheth`, `cdc_subset`, `ax88179_178a`, `r8152`, `asix`, `plusb`). It captures the interface name, local IPv4, prefix length, gateway, neighbor IP, driver, `VID` (`0x22b8` / `0x18d1`), link speed (`speed_mbps`), and carrier state, and it rejects USB Wi-Fi adapters.
- NetworkManager DHCP neighbor fallback (`src/usb.rs`): added `build_usb_links_with_nm` and `nm_dhcp_server_for_iface`, which read `dhcp4.dhcp_server_identifier=`, `dhcp4.next_server=`, and `next-server=` from `/run/NetworkManager/devices/<ifindex>` when `/proc/net/arp` does not yet hold a usable entry.
- Zero-BLE `_readyfor._tcp` advertising and `/readyfor/rdp` endpoint (`src/discovery.rs`, `src/main.rs`):
  - Added `advertise_usb` (`avahi-publish -s ... _readyfor._tcp` with `appType=1`, `type=4`, `os=6`, `cap=0`, `timestamp`, `fp`, `appVer`, `verName`, `verCode`, `scType=2`), so Motorola's `UsbDiscoveryManager` finds the PC automatically over USB without Bluetooth or Wi-Fi.
  - Added `serve_usb_rdp` on `/readyfor/rdp` (`UsbWsGattManager` / `R4UsbChannel`). It coalesces `serviceId:1 action:1` with `serviceId:19 cmd:0 reqId:N` (with a `250 ms` fallback) to emit a single USB-scoped `cmd:1` invite matching `reqId`, and it supports both the plaintext USB handshake and encrypted binary frames.
- Explicit USB and Wi-Fi invite policies (`src/invite.rs`, `src/discovery.rs`, `src/ble_connect.rs`):
  - Added `policies_json(wifi_ips, usb_ips)`, which emits `{"usb": [...]}` ahead of `{"wifi": [...]}`, deduplicates USB IPs out of `"wifi"`, and omits empty lists. Also added `Invite::with_usb_ips`, `invite_json_for`, and `sealed_invite_for_transport`.
  - Scoped `dial_phone`, `/readyfor/mdns` `cmd:0` replies, and `ble_connect::connect_for` wakes to the active or requested `Transport` (`Usb`, `Wifi`, or `Auto`).
- Session isolation, offline startup, and fast failover (`src/server.rs`, `src/reconnect.rs`, `src/main.rs`):
  - Separated ephemeral USB discovery state (`phone_usb_mdns`, `usb_phone_ip`, `usb_links`) from the persisted Wi-Fi `phone-endpoints.json`, so transient USB addresses never overwrite Wi-Fi endpoints.
  - Replaced the single shared kick `Notify` with per-session `ActiveSession` handles (`drop_active_for_switch`), and added `Transport` (`auto`/`usb`/`wifi`) and `UsbChange` tracking (`changed`, `plugged_in`, `unplugged_active_usb`).
  - Allowed `smartconnectd` to start cleanly with no active LAN or USB IPv4 address (`"no active LAN or USB IPv4 address yet; waiting for Wi-Fi or USB cable"`), put USB NIC IPv4s ahead of Wi-Fi/LAN in `detect_lan_ips()` / `order_lan_ips()`, and made auto-reconnect probe all candidate USB and Wi-Fi phone endpoints.
  - Expanded `reconnect::watch_system` to react to `RTMGRP_LINK | RTMGRP_IPV4_IFADDR` netlink updates. `remember_phone_ip` now populates `usb_phone_address` immediately, and bounded `500 ms` follow-up checks (6 retries) run whenever `has_unresolved_usb_neighbor()` is true.
- Control socket API and status fields (`src/control.rs`, `src/status.rs`, `docs/control-socket-api.md`):
  - Extended `connect` to accept JSON `{"cmd":"connect","transport":"auto|usb|wifi"}`, and added `{"cmd":"switch_transport","transport":"usb|wifi|auto"}` to switch between USB and Wi-Fi without marking the phone user-disconnected.
  - Added `StatusHub::update_if` to suppress redundant `subscribe` frames, plus seven additive `PhoneStatus` fields: `transport`, `transportGeneration`, `usbAvailable`, `usbInterface`, `usbPcAddress`, `usbPhoneAddress`, and `usbSpeedMbps`.

### Helper transport alignment

- `smartconnect-files` (`files/src/daemon.rs`, `files/src/fuse.rs`, `files/src/main.rs`, `files/src/responder.rs`):
  - `daemon::daemon_status()` now parses `transportGeneration`, and `fuse::Core::transport_gen` tracks it, so idle mounted sessions notice daemon transport switches and reconnect NFSv3-on-mTLS automatically.
  - `responder::run` now accepts `ip_pinned`. When the IP is unpinned, it refreshes `pcAddress` from the daemon on each handshake, and it sends an updated `type:1` reply immediately when the host IP shifts between Wi-Fi and USB.
- `smartconnect-mirror` (`mirror/src/main.rs`): removed the 30-second `cached_pc_address` cache, so every new stream session queries the daemon's live `pcAddress`.
- `smartconnect-webcam` (`webcam/src/main.rs`, `webcam/src/proto.rs`): added `daemon_pc_address()` and `keep_local_candidate_for(candidate, pc_address, phone_ip)`, so WebRTC ICE prefers the daemon's active `pcAddress` over the `/24` fallback across USB and Wi-Fi links.

### Clean GUI shutdown and helper orphan prevention

- Signal handling (`gui/src/main.rs`): registered `glib::unix_signal_add_local` handlers for `SIGTERM` and `SIGINT` (`#[cfg(unix)]`) that call `ctrl.shutdown()` and `app.quit()` instead of exiting abruptly.
- FUSE mount helper safety (`gui/src/files.rs`): added an async-signal-safe `pre_exec` hook on `smartconnect-files mount` that resets `SIGINT`/`SIGTERM` to `SIG_DFL` and sets `prctl(PR_SET_PDEATHSIG, SIGTERM)`. Extracted `terminate_and_wait(child, grace_iters)`, which tries a graceful exit, sends `SIGTERM`, waits up to `400 ms`, and falls back to `SIGKILL` + `wait()`, so an unresponsive FUSE helper cannot hang close or quit. Added `cleanup_mount(&dir)` to `MountService::shutdown()`.
- PC folder share helper safety (`gui/src/share.rs`): added the matching `pre_exec` hook (`SIG_DFL` for `SIGINT`/`SIGTERM` + `PR_SET_PDEATHSIG`) on `smartconnect-files serve`, so the share server cannot outlive `smartconnect-gui`.
- Prompt process exit (`gui/src/window.rs`): `AppController::shutdown()` now releases `self.hold` (`gio::ApplicationHoldGuard`), so `adw::Application` terminates as soon as service teardown completes.

### Cross-platform isolation, documentation, and versioning

- OS isolation guardrails and Windows roadmap (`.agents/skills/cross-platform-isolation/`, `docs/windows-port-plan.md`, `docs/index.md`):
  - Added the deferred cross-platform Windows 10/11 port plan. `main` stays 100% Linux-releasable, and `feat/windows-support` tracks future Windows parity across Phases 0 to 5 using `gvsbuild` GTK4/libadwaita, `WinFsp`, signed `IddCx` VDD, and a custom COM virtual camera DLL.
  - Added the `cross-platform-isolation` skill, its crate boundary and Linux packaging invariants references, and the `verify_os_isolation.py` checker, which enforces zero OS-specific code in shared modules, the `Cargo.toml` anchors, and the 8-binary Linux inventory.
- USB R&D notes and test runbook (`.notes/usb-connectivity-progress.md`, `.notes/usb-connectivity-testing-runbook.md`, `.notes/index.md`): recorded a bytecode audit of the Edge 50 Neo (`09.0.4.005.0`, `aidlVersion=126`). It confirmed that AOAP data tunneling (`ak7.read` / `Api.tunnel_OpenAsServer`) is unused and that `setNcmFunction` + `JmDNS` is the active wired transport. The notes also explain the `ParingActivity` AOAP NPE and lazy `nk7` init, and log the live test results and runbook steps.
- README v0.4.0 follow-up (`README.md`, commit `7eda601`): committed right after the `v0.4.0` tag to document Cast to TV, the Flatpak/RPM/Arch packages, and the updated feature status rows.
- Workspace version bump to `0.5.0`: bumped `Cargo.toml`, all 7 member crate manifests (`crosscontrol`, `display`, `fex`, `files`, `gui`, `mirror`, `webcam`), `Cargo.lock`, `noctalia-plugin/smart-connect/manifest.json`, and the packaging files (`packaging/arch/PKGBUILD`, `packaging/arch/aur/*`, `packaging/rpm/smartconnect-linux.spec`, `packaging/flatpak/dev.smartconnect.Linux.metainfo.xml`) from `0.4.0` to `0.5.0`.

## Live hardware verification (Motorola Edge 50 Neo `ZD222Q86CH`)

Tests ran against stock `com.motorola.mobiledesktop` `09.0.4.005.0` (`aidlVersion=126`, no root, no extra APKs) on Fedora Linux (`enp4s0f3u2` `192.168.201.219` <-> `192.168.201.65`, `480 Mbps`):

- Zero-BLE / zero-Wi-Fi USB connect: the phone connected in `< 1 s` with its Bluetooth off, its Wi-Fi disconnected, and `smartconnectd --no-ble --no-ble-wake`. `phone-endpoints.json` stayed free of USB IPs.
- Control, telemetry, and FEX: `transport: "usb"`, `transportGeneration`, `usbPhoneAddress: "192.168.201.65"`, wallpaper (`782,529 B`), `subscribe` events, and `smartconnect-fex fetch-app-icons` (`93/96` icons) all checked out.
- Clipboard (PC -> Phone): `wl-copy` sent `svc 9 cmd 3`, and the text appeared in `ShareHubClipboardManager` (`svc 9` NEGO bidirectional).
- SMS (`svc 204`): `sms_threads` and `sms_thread` synced 6 conversations (`enabled: true`).
- Cross Control (`svc 26` + `svc 25`): `smartconnect-crosscontrol --accept` armed (`cmd 1`), accepted (`1200x2670`, `supportTouch: true`), merged tile cap `26`, and stopped (`cmd 5`/`cmd 6`).
- Mirroring and app streaming (`smartconnect-mirror`): `--desktop` and `--app com.google.android.calculator` bound ICE strictly to `192.168.201.219`, reached `ICE: Completed` (`H.264`), received video, and closed cleanly via `--close`.
- Webcam and File Station, checked earlier on the USB link: `smartconnect-webcam --start` (`87 frames`, `20.7 fps`, `1280x720`), `smartconnect-files list`, `mount`, and `serve` (`MOUNT_SUCCESS`).
- USB disconnect and reconnect failover: `nmcli device disconnect enp4s0f3u2` tore down the USB session (`transportGeneration` `1 -> 2`, `connected: false`, `usbAvailable: false`). Re-activating the device and running `EXTERNAL_SETUP` re-resolved `usbPhoneAddress` via the `500 ms` poll and reconnected over `_readyfor._tcp` (`transportGeneration: 3`).
- Deferred or environment-bound items:
  - `smartconnect-display` live extend/mirror testing over USB was skipped on purpose.
  - Live RF Wi-Fi <-> USB round-trip switching could not keep `wlan0` associated (AP RSSI `-92..-96 dBm`), and `switch_transport` to `"wifi"` failed cleanly with `ok: false`.

## Verification and test results

- `python3 .agents/skills/cross-platform-isolation/scripts/verify_os_isolation.py` (includes `cargo check --workspace --locked` and `cargo test --workspace --locked`) passed, with 266 passed, 0 failed, and 21 ignored:
  - `smartconnect-crosscontrol`: 4 passed
  - `smartconnect-display`: 42 passed, 17 ignored
  - `smartconnect-fex`: 27 passed
  - `smartconnect-files`: 28 passed, 1 ignored
  - `smartconnect-gui`: 62 passed, 2 ignored
  - `smartconnect-linux` (unit + `tests/handshake.rs`): 56 unit + 6 integration passed, 1 ignored
  - `smartconnect-mirror`: 29 passed
  - `smartconnect-webcam`: 12 passed
- The OS-isolation and packaging checks found all 29 pure shared Rust modules 100% OS-agnostic, and the root `Cargo.toml` anchors, 8 workspace manifests, and 8-binary Linux packaging inventory intact. They also found zero runtime `adb` calls in `src/`.
- The targeted `smartconnect-gui` run (`cargo test -p smartconnect-gui --locked`) after the shutdown and orphan-prevention changes: 62 passed, 0 failed, 2 ignored.
- Not yet run for `v0.5.0`: the live GUI `SIGTERM` / wedged-FUSE manual stress test.

## Requirements

- 64-bit Linux (`x86_64`), Wayland or X11
- GTK4 >= `4.18`, libadwaita >= `1.7`, GStreamer (`gst-plugins-good`, `gst-plugins-bad`, `libnice`, `gst-libav`), Avahi (`avahi-tools` / `avahi-utils` for `avahi-publish` zero-BLE `_readyfor._tcp` USB discovery), BlueZ, `wl-clipboard`
- Optional for Cast to TV (Miracast): `gnome-network-displays` (native or `org.gnome.NetworkDisplays` Flatpak), `NetworkManager`, `wpa_supplicant`, PipeWire, `xdg-desktop-portal`, and a Wi-Fi adapter supporting `P2P-client`/`P2P-GO`