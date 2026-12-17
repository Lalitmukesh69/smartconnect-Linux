# Tomorrow's USB Cable Testing & Verification Runbook

> **Created:** 2026-12-17 03:30 IST (while hardware cable was unavailable)  
> **Companion Tracker:** [usb-connectivity-progress.md](usb-connectivity-progress.md)  
> **Target Phone:** Motorola Edge 50 Neo (`ZD222Q86CH`, stock `com.motorola.mobiledesktop` `09.0.4.005.0`, `aidlVersion=126`, no root, no extra APKs)

---

## 1. What Has Already Been Built & Verified (Offline — Pre-Cable)

### A. Static APK Bytecode Audit Finished (`09.0.4.005.0`)
- **AOAP tunneling (`ak7` / `gx6` / `vy9`):** Confirmed `ak7.read([B)J` returns literal `0`, `gx6.run` case `16` drains `FileInputStream.read(16 KB)` discarding the payload, and `Api.tunnel_OpenAsServer` / `tunnel_OpenAsClient` have **zero callers** in `classes1.asm` (only a dead `"tunnel_StartAsServer error:"` catch string remains in `vy9`). `tunnel_Forward` / `tunnel_Reverse` are only called for Wi-Fi Direct (`p2p_Connect`).
- **`ParingActivity` AOAP NPE explained:** On `USB_ACCESSORY_ATTACHED`, `ParingActivity.onCreate` runs `bk7.C(intent)`, then looks for extras `BARCODE_RESULT` or `setup_usb_conn`. When absent, it calls `finish()` with `this.e` (`lz`) still `null`, causing `onDestroy()` to throw `NullPointerException` on `lz.f`.
- **`nk7` (`RdpNetworkManager`) lazy init explained:** `MobileDesktopApplication.onCreate` does **not** instantiate `nk7`. It is created lazily by `ParingActivity`, `DashBoardActivity`, `QRcodeFragment`, `o36.onWifiStateChanged`, `mh7`, `wf7`, `wg7`, or `yv5.h` (explaining why restarted background-only PID `14224` didn't start `UsbNetSM`).
- **USB IP transport mechanism confirmed:** `du4.F` (`aidlVersion >= 30 && < 116`) is **`false`** (`126 >= 116`). In `uy9`, Smart Connect calls `g76.Q0` → `IMotoDesktopManager.setNcmFunction(true, "192.168.201.161/24", "192.168.201.162/24", cb)` + `jw2` (`startRemoveDhcpGateways`), and `jm9` binds `JmDNS` directly to USB NIC IPs (`fk7.p`/`fk7.q`) to discover `_readyfor._tcp.local.`.

### B. Rust USB Transport & Helper Failover Implemented & Unit-Tested
All workspace checks pass via `python3 .agents/skills/cross-platform-isolation/scripts/verify_os_isolation.py` (**263 passed, 0 failed, 21 ignored**; zero OS-isolation violations across 29 pure shared modules):
- [src/usb.rs](../src/usb.rs): Linux sysfs + `/proc/net/{route,arp}` USB NIC classification (`cdc_ncm`, `cdc_ether`, `rndis_host`, VID `0x22b8`, link speed, carrier, excluding USB Wi-Fi adapters).
- [src/main.rs](../src/main.rs) & [src/reconnect.rs](../src/reconnect.rs): clean startup when no LAN/USB interface is up yet; USB IPs prioritized first in `detect_lan_ips()`; `RTMGRP_LINK | RTMGRP_IPV4_IFADDR` netlink watcher for sub-second attach/detach failover.
- [src/server.rs](../src/server.rs), [src/status.rs](../src/status.rs), [src/discovery.rs](../src/discovery.rs), [src/ble_connect.rs](../src/ble_connect.rs), [src/control.rs](../src/control.rs), [docs/control-socket-api.md](../docs/control-socket-api.md):
  - Transient USB endpoints (`phone_usb_mdns`) isolated from persisted `phone-endpoints.json`.
  - Per-session `ActiveSession` kick handles (`drop_active_for_switch`) replacing the single shared notify.
  - Additive `PhoneStatus` fields: `transport`, `transportGeneration`, `usbAvailable`, `usbInterface`, `usbPcAddress`, `usbPhoneAddress`, `usbSpeedMbps`.
  - JSON control commands: `{"cmd":"connect","transport":"auto|usb|wifi"}` and `{"cmd":"switch_transport","transport":"usb|wifi|auto"}`.
  - Transport-scoped invites in `dial_phone` and `ble_connect::connect_for`.
- Helpers: removed 30 s `cached_pc_address` cache in [mirror/src/main.rs](../mirror/src/main.rs); added `keep_local_candidate_for` (`pcAddress` priority) in [webcam/src/proto.rs](../webcam/src/proto.rs) and [webcam/src/main.rs](../webcam/src/main.rs); refreshed `pcAddress` per File Station handshake in [files/src/responder.rs](../files/src/responder.rs); added `transportGeneration` reconnect trigger in [files/src/daemon.rs](../files/src/daemon.rs) and [files/src/fuse.rs](../files/src/fuse.rs).

---

## 2. Step-by-Step Cable Testing Sequence (When Phone + Cable Are Connected)

### Pre-Flight (Right After Plugging In Phone & Unlocking Screen)
```bash
lsusb
ip -4 addr
cat /proc/net/route
cat /proc/net/arp
adb devices -l
adb shell svc usb getFunctions
```
Reset USB gadget if still stuck from an earlier test:
```bash
adb shell svc usb setFunctions
```

### Probe A — Phone USB Mode Initiation (`du4.G0`, `ncm` vs `rndis`, `setNcmFunction`)
1. Open **Smart Connect** on the phone once so `nk7` (`RdpNetworkManager`) initializes cleanly, and verify in logcat:
   ```bash
   adb logcat -d | grep -E "MotoDesktopLog|UsbNetSM|AccNetSM|USBConnectingModel|isSupportAcc|setNcmFunction"
   ```
   Confirm:
   - What value `du4.G0` (`isSupportAcc`) actually takes on `aidlVersion=126`.
   - Whether triggering **DashBoardActivity `EXTERNAL_SETUP` / `"setup_usb_conn"`** or enabling Android **USB tethering** (`ncm` / `rndis`) brings up `192.168.201.161/24` on the phone and `192.168.201.162/24` on Linux, OR DHCP `10.x` (`rndis0` / `usb0`).
2. Test `rndis` & `ncm` if `usb0` doesn't come up automatically via app UI:
   ```bash
   adb shell svc usb setFunctions rndis
   adb shell ip -4 addr
   cat /proc/net/route /proc/net/arp
   adb shell dumpsys tethering
   ```
   Capture full `logcat` around `IpServer`, `DhcpServer`, `BpfCoordinator`, and `UsbDiscoveryManager` (`JmDNS`) to confirm whether `JmDNS` advertises `_readyformdns._tcp` on the USB interface and check USB 2.0 (`480 Mbps`) vs USB 3.x (`5000 Mbps`) link speed (`cat /sys/class/net/<iface>/../../speed` or `/sys/class/net/<iface>/device/../speed`).
3. **Important end-user check:** Test with **USB Debugging (ADB) turned OFF** once the flow works, to verify end users do not need ADB enabled!

### Probe B — `smartconnectd` USB Detection, Connect, and BLE-Over-USB Wake
Build and run the debug daemon & CLI from the workspace root:
```bash
cargo build --workspace
RUST_LOG=info ./target/debug/smartconnectd
```
In a second terminal:
```bash
./target/debug/smartconnectd status | python3 -m json.tool
```
Verify:
- `usbAvailable` is `true`, `usbInterface`, `usbPcAddress`, `usbPhoneAddress`, `usbSpeedMbps` are populated.
- `smartconnectd connect` (or `echo '{"cmd":"connect","transport":"usb"}' | socat - UNIX-CONNECT:$XDG_RUNTIME_DIR/smartconnectd.sock`) connects with `transport == "usb"`.
- Check `~/.local/share/smartconnect-linux/phone-endpoints.json` to confirm it **still holds the Wi-Fi endpoint** (never overwritten by `192.168.201.161` or `10.x`).
- Turn PC + phone Wi-Fi **OFF** (or test on isolated USB subnet) with Smart Connect backgrounded on phone, run `{"cmd":"connect","transport":"usb"}`, and verify **BLE wake (`0x5246`) pushes a USB-only invite** and connects back over the USB interface.

### Probe C — Every Smart Connect Feature Over Wired USB (Wi-Fi Disabled AND Wi-Fi Co-Existing)
Test every feature below on wired USB (`transport == "usb"`), first with **Wi-Fi OFF**, then with **both USB and Wi-Fi ON** to confirm ICE/NFS/HTTP stay pinned to the USB IP (`pcAddress` / `phoneAddress`):

| # | Feature | Command / Action | Verify |
|---|---|---|---|
| 1 | Control, battery, wallpaper, notifications | `smartconnectd subscribe`, send test notification + reply/action click | Live events arrive; reply succeeds over USB |
| 2 | Clipboard sync (text + image) | Copy text & image PC ↔ phone | Bidirectional text + image via `fex_host` on USB |
| 3 | SMS sync & send | `sms_threads`, `sms_thread`, `sms_mark_read` | Threads & updates flow over USB WS |
| 4 | App Icons & Fex transfer | `./target/debug/smartconnect-fex fetch-app-icons` | Downloads zip from USB `phoneAddress` |
| 5 | Screen Mirroring | `smartconnect-mirror --desktop` (or via phone tile) | WebRTC ICE selects USB host candidate (`pcAddress`); smooth video + input |
| 6 | App Streaming | Launch phone app from GUI Apps / `smartconnect-mirror --app <pkg>` | Opens on USB candidate without stale cache |
| 7 | Phone as Second Display | `smartconnect-display --mode extend --follow-rotation --audio` | Capture + WebRTC video/audio + touch/keyboard data channel over USB |
| 8 | Phone as Webcam | `smartconnect-webcam` (`v4l2` / `pipewire`) | `keep_local_candidate_for` offers exact USB `pcAddress`; video decodes cleanly (`NetworkMonitorAutoDetect` passes USB NIC) |
| 9 | File Station (Phone → PC) | `smartconnect-files list`, `smartconnect-files mount --mountpoint /tmp/phone` | FUSE mounts & reads over USB mutual TLS; unmounts cleanly |
| 10 | File Station (PC → Phone) | `smartconnect-files serve --sharedir ~/Public` | Phone browses PC share over USB; dynamic `pcAddress` updates on transport switch |
| 11 | Cross Control | `smartconnect-crosscontrol` | Pointer/keyboard crosses seamlessly between PC & phone |
| 12 | PC Lock / Hotspot tiles | Trigger from phone tiles | Status & behavior match Wi-Fi |

### Probe D — Live Plug / Unplug & Switch Failover Tests
1. **Offline boot → USB plug-in:** Start `smartconnectd` with **both Wi-Fi OFF and USB unplugged** -> confirm daemon stays running (`waiting for Wi-Fi or USB cable`), then plug in USB -> confirm netlink triggers detection and auto-connects.
2. **USB → Wi-Fi mid-session failover:** Stream mirror/display/webcam or mount `smartconnect-files mount` over USB -> physically **yank USB cable** -> confirm `RTMGRP_LINK` closes the dead USB session in `< 1 s`, `user_disconnected` stays `false`, daemon reconnects over Wi-Fi, and `files mount` / helpers recover onto Wi-Fi.
3. **Wi-Fi → USB explicit switch:** Connected on Wi-Fi -> plug in USB -> run `echo '{"cmd":"switch_transport","transport":"usb"}' | socat - UNIX-CONNECT:$XDG_RUNTIME_DIR/smartconnectd.sock` -> confirm `transportGeneration` increments, active session switches cleanly to `"usb"`, `files mount` & `files serve` move to USB, and new streams bind to USB IP.
4. **USB → Wi-Fi explicit switch:** Connected on USB with Wi-Fi also available -> run `{"cmd":"switch_transport","transport":"wifi"}` -> confirm switch back to `"wifi"`.
5. **GUI / Noctalia follow-up:** Once protocol & WebRTC over USB are 100% verified live, wire `transport` badge / USB indicator and transport switch action into `smartconnect-gui` and `noctalia-plugin` if needed.

---

## 3. Executed Run Status (2026-12-17 Live Session on `ZD222Q86CH`)

- **Passed live over USB:** Zero-BLE `_readyfor._tcp` -> `/readyfor/rdp` auto-connect, `usbPhoneAddress` immediate population, session telemetry/wallpaper/`subscribe`, `smartconnect-fex fetch-app-icons`, `smartconnect-files list`/`mount`/`serve`, `smartconnect-webcam --start`, `smartconnect-mirror --desktop` & `--app com.google.android.calculator` & `--close`, PC → phone `wl-copy` clipboard sync (`svc 9`), `sms_threads`/`sms_thread` (`svc 204`), `smartconnect-crosscontrol --accept` (`svc 26`), and USB interface drop/reconnect failover (`transportGeneration` increment + neighbor re-poll).
- **Intentionally skipped:** `smartconnect-display` live extend/mirror testing per user direction.
- **Not runnable due to weak AP RSSI (`-92..-96 dBm`):** Live RF Wi-Fi ↔ USB round-trip switch (`switch_transport` to `"wifi"` reported unreachable cleanly).
