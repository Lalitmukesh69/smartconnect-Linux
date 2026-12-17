# Smart Connect for Linux — USB Connectivity Investigation Tracker

> **Last Updated:** 2026-12-17 23:02 IST  
> **Overall Status:** **Phase 1 & Live Non-Display USB Verification Complete** (Zero-BLE `_readyfor._tcp` -> `/readyfor/rdp`, USB policy routing, NM DHCP neighbor fallback, and live Edge 50 Neo non-display features verified; `verify_os_isolation.py` green with 266 passed, 0 failed, 21 ignored)  
> **Approved Plan:** [implementation_plan.md](file:///home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/implementation_plan.md)  
> **Live Test Runbook:** [usb-connectivity-testing-runbook.md](usb-connectivity-testing-runbook.md)  
> **Artifact Copy:** [usb_progress_tracker.md](file:///home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/usb_progress_tracker.md)

---

## 1. Goal & Constraints

- **Objective:** Implement wired **USB connectivity** for **Smart Connect for Linux** against an **unmodified Motorola phone** running stock **Smart Connect** (`com.motorola.mobiledesktop`), with **no root** and **no extra APKs**, preserving all Smart Connect features (Control, Screen Mirroring, App Streaming, Phone as Second Display, Webcam, Cross Control, File Station `mount`/`serve`/`fex`, Clipboard, Notifications, SMS).
- **Phase 0 Exit Gate:** Complete static bytecode verification + live Motorola hardware probes before modifying implementation code, then update [implementation_plan.md](file:///home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/implementation_plan.md) with the finalized wired transport architecture and proceed to Phase 1.

---

## 2. Verified Environment & Live Hardware Baseline

Captured live from the user's attached phone prior to USB disconnect:

- **Device:** Motorola Edge 50 Neo, serial `ZD222Q86CH`, Android `16` (SDK `36`) *(detached from USB at end of session while in `ncm` test state)*
- **USB / HAL Stack:**
  - `sys.usb.controller=11201000.usb0`, `usb_hal_version=20`, Gadget HAL `V2_0` (`android.hardware.usb.gadget-aidl-service.mediatekv1.0`, PID `1367`, UID `1000`)
  - USB Speed observed on current port/cable: `480 Mbps` (High Speed)
  - Observed VID:PIDs:
    - `22b8:2e81`: Default charging + ADB
    - `18d1:2d01`: Android Open Accessory + ADB (Interface 0 `Android Accessory Interface` EP `0x81` IN / `0x01` OUT; Interface 1 `ADB Interface` EP `0x02` OUT / `0x82` IN)
    - `22b8:2e45`: USB NCM + ADB (`usb0` on phone, `enp4s0f3u2` on Fedora host)
- **Installed Stock Packages:**
  - `com.motorola.mobiledesktop`: `09.0.4.005.0` (`versionCode=9040052`, UID `10211`)
  - `com.motorola.mobiledesktop.core`: `03.16.0000.07` (`versionCode=316000007`, UID `10300`)
  - `MotoDesktopService$5.aidlVersion()`: **`126`** (`0x7e`)
- **Tethering Configuration (`dumpsys tethering`):**
  - `tetherableUsbRegexs: [rndis\d]`
  - `tetherableNcmRegexs: [usb\d, ncm\d]`
  - `mUsbTetheringFunction: RNDIS`
  - Phone Wi-Fi hotspot (`ap0` `10.60.248.83/24`) was active during testing with desktop `wlo1` at `10.60.248.150/24` (preserve `ap0` and keep `,adb` intact during all tests).
- **Linux Host Capabilities (Fedora):**
  - `/dev/bus/usb/...` grants `rw-` to desktop user via `uaccess` ACL (no root or custom `udev` rule required on this host for AOAP control transfers).
  - Kernel modules present: `cdc_ncm.ko.xz`, `cdc_ether.ko.xz`, `usbnet.ko.xz`.
  - Toolchain present: `gcc`, `cargo`, `rustc`, `libudev`, `usbhid-dump`, `adb`, Python 3 (`fcntl.ioctl` + `USBDEVFS_CONTROL` works without `pyusb`).

---

## 3. Work Completed So Far

### A. Static Bytecode Extraction & Analysis

All APKs, native `.so`, and framework JARs pulled from the Edge 50 Neo are cached under `/home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/scratch/apk/` (~846 MB total).

#### Completed & Indexed Slices
- **Android Framework & System Services:**
  - [fw_usb.asm](file:///home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/scratch/apk/fw_usb.asm): `UsbManager` function bitmasks verified (`1=adb`, `2=accessory`, `4=mtp`, `8=midi`, `16=ptp`, `32=rndis`, `64=audio_source`, `128=uvc`, `256=mtp,cdrom`, `512=webcam`, `1024=ncm`, `2048=readyfor`, `4096=securevault`). Verified `UsbHandler.getAppliedFunctions(J)` preserves `adb` (`| 1`) whenever `functions != 0 && isAdbEnabled()`, and `UsbDeviceManager.startAccessoryMode([String])` sets `functions=2` (`accessory`).
  - [fw_motodesktop.asm](file:///home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/scratch/apk/fw_motodesktop.asm): `MotoDesktopManager.isReadyForAccessory(Context)` checks `UsbManager.getCurrentAccessoryStrings()` for `[0]="Motorola"` and `[1]="Smart Connect"`.
- **`MotoDesktopCore.apk` (`MotoDesktopService$5`):**
  - [core_methods.asm](file:///home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/scratch/apk/core_methods.asm): `aidlVersion()` returns `126`. `startAccessory` invokes `UsbManager.startAccessory(String[])`. `setNcmFunction` delegates to `setTetheringFunction(enable, false, serverIp, clientIp, cb)` calling `TetheringManager.startTethering` with `TetheringRequest.Builder(1)` (`TETHERING_USB`), `setStaticIpv4Addresses`, and `connectivityScope=2`.
- **Stock App USB State Machines & Protocol Paths:**
  - **USB Host-mode AOAP path (`j86`/`i86`, `cm9`/`bm9`, `am9`/`zl9`, `pq8`/`qq8`):** Uses `UsbManager.openDevice(UsbDevice)` and `0x18d1:0x2d00`/`0x2d01` with `"MOTOR4\x00\x01"` / `"MOTORFA"` / `"VER"` (`usb_remaining.asm`, `usb_callers2.asm`, `usb_jn6_i86.asm`) — confirmed as Android USB **Host** mode (phone/tablet-to-phone connections), not PC-to-phone gadget mode.
  - **USB Device-side Accessory path (`bk7` `AccNetSM`, `ParingActivity`, `vy9`):**
    - `accessory_filter.xml` / `dumpsys usb`: `manufacturer="Motorola"`, `model="Smart Connect"`, `version=1` maps to `com.motorola.readyfor.pairing.ui.ParingActivity`.
    - `DashBoardActivity.p` & `R4MainActivity.n` ([usb_gaps2.asm](file:///home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/scratch/apk/usb_gaps2.asm)): on `"EXTERNAL_SETUP"`, if `!du4.F && du4.G0`, calls `bk7.D()` (`startAccessory`); otherwise sends `MSG_REQUEST_LOCAL_ONLY` (`fk7.o(6)`) and launches `ParingActivity` with extra `"setup_usb_conn"=true`.
    - `bk7.C` -> `vy9.A` opens `UsbAccessory` (`ak7`) and runs `gx6(ak7, 16)` (loops `ak7.h.read(16KB)` discarding bytes).
    - `xy9` ([usb_ze2_xy9.asm](file:///home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/scratch/apk/usb_ze2_xy9.asm)) for `bk7` handles `msg 2` -> `bk7.D()` + delayed `msg 3` (`5000ms`), and `msg 3` -> `nk7.d(bk7.t, 7, null)` + `g76.Z0(0L)` if `nk7.o == 2`.
  - **USB Network Tethering path (`fk7` `UsbNetSM`, `ek7`, `uy9`, `jm9`, `ue6`):**
    - [fk7.asm](file:///home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/scratch/apk/fk7.asm) & [usb_gaps2.asm](file:///home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/scratch/apk/usb_gaps2.asm): Message IDs `0=MSG_USB_DISCONNECTED`, `1=MSG_USB_CONNECTED`, `2=MSG_USB_LOCAL_ONLY`, `3=MSG_USB_TETHERED`, `4=MSG_RELEASE_NETWORK`, `5=MSG_DETECT_IP_TIMEOUT`, `6=MSG_REQUEST_LOCAL_ONLY`, `7=MSG_REQUEST_TETHERED`, `8=MSG_CORE_CONNECTED`, `9=MSG_CORE_DISCONNECTED`.
    - `fk7.E` (`ACTION_USB_STATE`): triggers `UsbNetSM` only when `connected && (ncm || rndis || (usbCurrentFunctions & 2048 != 0))`.
    - When `du4.F == false` (`aidlv=126`), `uy9` calls `setNcmFunction("192.168.201.161/24", "192.168.201.162/24", true)`.
    - Once IP + `/proc/net/arp` peer are resolved (`ue6.f`), `xy9` (case `fk7`) registers `networkType=2` (`nk7.b`), calls `l0()` (`onUsbTethered`), and starts `jm9.discoverServices()` (`JmDNS` `_readyfor._tcp.local.` on USB NIC IP + `ju6` WS). `/proc/net/arp` was verified readable via `adb shell cat /proc/net/arp`.
  - **WebRTC `NetworkMonitorAutoDetect` (`usb_remaining.asm`):** `getActiveNetworkList()` inspects `connectivityManager.getAllNetworks()` requiring `LinkProperties != null`, non-null `getInterfaceName()`, and `getConnectionType() != CONNECTION_NONE` (it does **not** filter by `hasInternetCapability`, which is only in `getDefaultNetId()`). Still requires live verification whether USB tethered NICs appear to WebRTC ICE.
  - **Loopback Proxy path (`hk7` / `rq8`):** `yy9.A` ([steps/632/output.txt](file:///home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/.system_generated/steps/632/output.txt)) starts `rq8` loopback proxy and registers `networkType=5` (`127.0.0.1`).

---

### B. Live Hardware Probes on Motorola Edge 50 Neo

#### Probe 1: AOAP Handshake (`Motorola` / `Smart Connect`)
- **Script:** [aoap_probe.py](file:///home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/scratch/apk/aoap_probe.py)
- **What Worked:**
  - Unprivileged `USBDEVFS_CONTROL` (`bRequest=51` GET_PROTOCOL -> `v2`, `bRequest=52` SEND_STRING x6, `bRequest=53` START) succeeded on `22b8:2e81` (`/dev/bus/usb/001/004`).
  - Phone switched USB gadget to `18d1:2d01` (`accessory,adb`), kept ADB online after brief re-enumeration, set `current_accessory` to `Motorola / Smart Connect / v1`, and showed system notification `"USB Smart Connect Mode"`.
- **Anomalies / Gaps Observed ([steps/617/output.txt](file:///home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/.system_generated/steps/617/output.txt), [steps/620/output.txt](file:///home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/.system_generated/steps/620/output.txt)):**
  1. Android launched `ParingActivity` (`USB_ACCESSORY_ATTACHED`). Because neither `BARCODE_RESULT` nor `setup_usb_conn` extra was present, `ParingActivity.onCreate()` left `this.e` (`lz`) as `null` and called `finish()`, causing **`NullPointerException` in `ParingActivity.onDestroy()`** (attempting to read `lz.f` on `null`), crashing `com.motorola.mobiledesktop` PID `4240`.
  2. After Android restarted `com.motorola.mobiledesktop` (PID `14224`), `MotoDesktopLog` logged `[ Tethering ] - ACTION_USB_STATE connected:true configured:true usbCurrentFunctions:2`, **no USB NIC came up**, and neither `UsbNetSM` nor `AccNetSM` initiated a Ready For / Smart Connect session.
  3. *(Note: `aoap_probe.py` closed `/dev/bus/usb/...` immediately after `START` without claiming Interface 0 on `18d1:2d01`, and Smart Connect UI had not been opened on the phone prior to the crash.)*

#### Probe 2: USB NCM via `adb shell svc usb setFunctions ncm`
- **What Worked:**
  - Gadget HAL `V2_0` switched cleanly to `22b8:2e45` (`ncm,adb`) with ADB preserved (`status:0`).
  - Phone created `usb0` (`<BROADCAST,MULTICAST,UP,LOWER_UP>`, `58: usb0`).
  - Fedora Linux brought up `enp4s0f3u2` with DHCPv4 IP `10.239.6.59/24` (route `10.239.6.210 metric 20100`).
  - `Tethering` logged `Started tethering with placeholder request: TetheringRequest[ TETHERING_NCM, PLACEHOLDER, showProvisioningUi, CONNECTIVITY_SCOPE_GLOBAL ]`, and `10.239.6.210/32` briefly appeared in `dumpsys tethering` `Exempt prefixes`.
- **Anomalies / Gaps Observed ([steps/641/output.txt](file:///home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/.system_generated/steps/641/output.txt)):**
  1. Phone `Tethering` logged errors: `[BpfCoordinator] ERROR Could not attach program: tc filter add dev (58[usb0]) ... Invalid argument` and `[OffloadHalAidlImpl] ERROR addDownstream(usb0, 10.239.6.0/24) failed with IllegalArgumentException: Invalid interface name`.
  2. When checked afterwards, `ip addr show dev usb0` on the phone had **no IPv4 address** (only `fe80::...`), `/proc/net/arp` had no `usb0` entry, and `ping 10.239.6.210` failed (`Destination Host Unreachable`).
  3. In PID `14224`, `[ Tethering ]` logged `usbCurrentFunctions:1024`, but `[ UsbNetSM ]` (`fk7.E`) did not log (`nk7` appears uninitialized in the restarted background-services-only process `14224`).

---

## 4. Current Blockers & Open Technical Questions

1. **Exact PC -> Phone Wired Initiation Mechanism (Static Resolved; Live Confirmation Pending):**
   - **Static finding (resolved):** `ak7.read([B)J` returns literal `0`, `gx6` case `16` drains `FileInputStream.read(16KB)` in a loop discarding bytes, and `Api.tunnel_OpenAsServer` / `Api.tunnel_OpenAsClient` have **zero callers** in `classes1.asm` (only a dead `"tunnel_StartAsServer error:"` catch string in `vy9` remains). `tunnel_Forward` / `tunnel_Reverse` are only called for `p2p_Connect` (Wi-Fi Direct). Furthermore, `du4.F` (`aidlVersion >= 30 && < 116`) evaluates to **`false`** on Edge 50 Neo (`aidlVersion=126 >= 116`), while `du4.G0` (`isSupportAcc`) reflects `UsbManager.startAccessory([String])` availability. Therefore, when USB tethering / NCM is active (`192.168.201.161/24` phone <-> `192.168.201.162/24` PC via `uy9` -> `g76.Q0` -> `MotoDesktopService$5.setNcmFunction` + `jw2` `startRemoveDhcpGateways`), `jm9` binds `JmDNS` directly to the USB NIC IPs (`fk7.p`/`fk7.q`) for `_readyfor._tcp.local.` mDNS discovery (`wi9.l` -> `NsdReadyForDevice` -> `service/e.r`).
   - **Live check needed when plugged in:** Confirm on live Edge 50 Neo whether `du4.G0` is `false` or `true` at `aidlVersion=126`, whether `TetheringConfirmActivity` / USB tethering / `"setup_usb_conn"` (`DashBoardActivity` / `EXTERNAL_SETUP`) brings up `192.168.201.161/24` automatically or via Android Settings USB tethering (`rndis` / `ncm`).
2. **`nk7` (`RdpNetworkManager`) Initialization & `g76` Caller Audit (Resolved):**
   - Verified `MobileDesktopApplication.onCreate` does **not** instantiate `nk7`. Instead, `nk7.h(ctx)` is instantiated lazily by UI/service/lifecycle entrypoints (`ParingActivity`, `DashBoardActivity`, `QRcodeFragment`, `o36.onWifiStateChanged`, `mh7`, `wf7`, `wg7`, `yv5.h`). That explains why restarted background-only PID `14224` logged `usbCurrentFunctions:1024` in `[ Tethering ]` without `[ UsbNetSM ]` running until an entrypoint (`o36`, `yv5`, `ParingActivity`, `DashBoardActivity`) initializes `nk7`.
   - Verified `ParingActivity.onCreate()` only initializes `this.e` (`lz` / `wi9` when `"setup_usb_conn"=true`) if `"BARCODE_RESULT"` or `"setup_usb_conn"` extra is present; otherwise `USB_ACCESSORY_ATTACHED` calls `bk7.C(intent)` and hits `finish()` with `this.e == null`, crashing in `onDestroy()` when reading `lz.f`.
3. **Why `usb0` Under `ncm` Lacked IPv4 (`10.239.6.210`) & Whether `rndis` Works (Live Check Pending):**
   - Test `svc usb setFunctions rndis` and `setNcmFunction` (`192.168.201.161/24` / `setup_usb_conn`) with full `logcat` around `IpServer` / `DhcpServer` once cable is connected.
4. **Full-Feature WebRTC & Socket Verification Over Wired Link (Live Check Pending):**
   - Once wired USB IP (`192.168.201.16x`, `rndis`, or `ncm`) is up with `nk7` active: verify mDNS (`_readyfor._tcp.local.`), TLS WS, `File Station`, and **WebRTC ICE candidate gathering + video/audio streaming** (`NetworkMonitorAutoDetect` behavior on tethered USB NICs vs `127.0.0.1`).

---

## 5. Exact Continuation Checklist (Next Session)

1. **Static Bytecode Follow-ups (DONE — 2026-12-17):**
   - Audited `ak7`, `gx6` case `16`, `vy9.A`, `wi9`, `MobileDesktopApplication`, `ConnectForegroundService`, `RdpReceiver`, `du4.F`/`G0`/`J`, and `nk7.h` callers. Confirmed AOAP data tunneling (`tunnel_OpenAsServer`) has zero callers and `ak7.read` returns `0`; USB NCM/RNDIS + `JmDNS` (`192.168.201.161/24` or generic USB tethering IPv4 + `transport` failover) is the live wired transport path.
2. **Live Edge 50 Neo Verification (when phone is reconnected & unlocked):**
   - Reset USB mode cleanly (`svc usb setFunctions`) if needed, open Smart Connect (`com.motorola.mobiledesktop`) once so `nk7` is verified active in `MotoDesktopLog`.
   - Test **USB RNDIS** (`svc usb setFunctions rndis`) and inspect `ip addr show dev rndis0`/`usb0`, `ip route show table all`, `/proc/net/arp`, and `MotoDesktopLog` (`UsbNetSM`, `UsbDiscoveryManager`).
   - Test **NCM** again with full `logcat` around `IpServer` / `DhcpServer` to see why `10.239.6.210` wasn't on `usb0`, and test triggering `TetheringManager` / Smart Connect `"setup_usb_conn"` (`DashBoardActivity` / `EXTERNAL_SETUP`) to observe real `setNcmFunction` (`192.168.201.161/24`) behavior!
   - Test **AOAP** while holding Interface 0 (`0x81`/`0x01`) open and observing `ParingActivity` / `bk7` when `mobiledesktop` is already initialized/foreground.
   - Verify end-to-end **mDNS -> TLS WS -> File Station -> WebRTC ICE / Screen Mirroring / Second Display / Webcam** over the working wired interface (plus evaluate ADB reverse/forward compatibility path).
3. **Phase 1 Core USB Transport & Failover Scaffolding (DONE — 2026-12-17, pre-hardware):**
   - `src/usb.rs`: Linux sysfs (`/sys/class/net/<iface>`) + procfs (`/proc/net/{route,arp}`) USB NIC detection (`cdc_ncm`, `cdc_ether`, `rndis_host`, VID `0x22b8`, USB link speed, carrier, rejecting USB Wi-Fi adapters).
   - `src/main.rs`, `src/reconnect.rs`: Offline/cable-only startup without bailing on empty LAN, USB-prioritized invite IPs (`192.168.201.162` / USB first), `RTMGRP_LINK | RTMGRP_IPV4_IFADDR` netlink link-state monitoring for fast USB attach/detach failover.
   - `src/server.rs`, `src/status.rs`, `src/discovery.rs`, `src/ble_connect.rs`, `src/control.rs`, `docs/control-socket-api.md`: Transient USB endpoints separated from persisted `phone-endpoints.json`, additive `PhoneStatus` USB fields & `transportGeneration`, per-session kick handles (`drop_active_for_switch`), transport-scoped `connect` (`usb`/`wifi`/`auto`) & `switch_transport`, and USB-scoped BLE wake invites.
   - Helper alignment: removed 30 s `cached_pc_address` cache in `mirror/src/main.rs`, added `keep_local_candidate_for` (`pcAddress` priority) in `webcam/src/proto.rs` + `main.rs`, refreshed `pcAddress` on handshakes in `files/src/responder.rs`, and watched `transportGeneration` in `files/src/daemon.rs` + `files/src/fuse.rs`.
   - Passed `python3 .agents/skills/cross-platform-isolation/scripts/verify_os_isolation.py` cleanly across all 8 workspace crates (zero OS-isolation regressions).

---

## 6. Live Edge 50 Neo Verification & Protocol Fixes (2026-12-17 Night)

### Fixes Implemented & Unit-Tested
- **Explicit USB vs Wi-Fi Invite Policies ([`src/invite.rs`](../src/invite.rs), [`src/discovery.rs`](../src/discovery.rs), [`src/ble_connect.rs`](../src/ble_connect.rs), [`src/server.rs`](../src/server.rs)):**
  - `policies_json(wifi_ips, usb_ips)` emits `{"usb": [...]}` ahead of `{"wifi": [...]}` and deduplicates USB IPs out of `"wifi"`.
  - `invite_json_for`, `sealed_invite_for_transport`, `Daemon::policy_ips`, and `dial_phone` scope invites per `Transport` (`Usb` / `Wifi` / `Auto`).
- **USB Neighbor IP Discovery & Race Fix ([`src/usb.rs`](../src/usb.rs), [`src/server.rs`](../src/server.rs), [`src/reconnect.rs`](../src/reconnect.rs)):**
  - Added NetworkManager lease fallback (`nm_dhcp_server_for_iface` parsing `/run/NetworkManager/devices/<ifindex>` `dhcp4.dhcp_server_identifier=` / `next-server=`) when `/proc/net/arp` has not resolved yet.
  - Updated `Daemon::remember_phone_ip` so matching USB sessions populate `usb_links[*].neighbor_ip` and `status.usb_phone_address` immediately, and added bounded `500 ms` follow-up checks in `watch_system` whenever `has_unresolved_usb_neighbor()` is true.
- **Zero-BLE / Zero-Wi-Fi USB Auto-Connect ([`src/discovery.rs`](../src/discovery.rs), [`src/server.rs`](../src/server.rs), [`src/main.rs`](../src/main.rs)):**
  - Added `advertise_usb` (`_readyfor._tcp` with `scType=2`, `verCode=903013000`, `verName=09.0.3.013.000`, `appVer`, `fp`, `os=6`, `type=4`, `cap=0`, `deviceId`, `deviceName`, `timestamp`).
  - Added `serve_usb_rdp` on `/readyfor/rdp` (`UsbWsGattManager` / `R4UsbChannel`), coalescing `serviceId:1 action:1` with `serviceId:19 cmd:0 reqId:N` (~13 ms later) to send one plaintext USB `cmd:1` invite with the matching `reqId` (with a 250 ms fallback if no `cmd:0` arrives).

### Live Hardware Results on Motorola Edge 50 Neo (`ZD222Q86CH`)
- **Zero-BLE USB Connect (`enp4s0f3u2` `192.168.201.219` ↔ `192.168.201.65`, `480 Mbps`):** Connected in `< 1 s` with phone Bluetooth disabled (`Bluetooth is turned off`), phone Wi-Fi disconnected (`wifi:false`), and daemon started with `--no-ble --no-ble-wake`. Verified paired `phone-endpoints.json` remained absent/unpolluted by USB IPs.
- **Control & Telemetry:** `transport: "usb"`, `transportGeneration`, `usbPhoneAddress: "192.168.201.65"`, wallpaper (`782529` bytes), `subscribe` events, and `smartconnect-fex fetch-app-icons` (93/96 icons verified) all succeeded over USB.
- **Clipboard (PC → Phone):** `wl-copy` triggered `svc 9 cmd 3` and appeared in `ShareHubClipboardManager` (`ClipboardOverlay`) on the phone (`svc 9` NEGO confirmed bidirectional).
- **SMS (`svc 204`):** `sms_threads` and `sms_thread` synced 6 conversations (`enabled: true`).
- **Cross Control (`svc 26` + `svc 25`):** `smartconnect-crosscontrol --accept` armed (`cmd 1`), accepted (`1200x2670`, `supportTouch: true`), merged tile cap `26`, and stopped (`cmd 5`/`cmd 6`).
- **App Streaming & Mirroring (`smartconnect-mirror`):** Both `--desktop` and `--app com.google.android.calculator` bound ICE strictly to `192.168.201.219`, reached `ICE: Completed` (`H.264`), received video, and closed cleanly via `--close`.
- **Webcam & File Station (verified earlier on the USB link):** `smartconnect-webcam --start` (`87 frames`, `20.7 fps`, `1280x720`), `smartconnect-files list` / `mount` / `serve` (`MOUNT_SUCCESS`).
- **USB Disconnect Failover:** `nmcli device disconnect enp4s0f3u2` immediately tore down the USB session (`transportGeneration` `1 -> 2`, `connected: false`, `usbAvailable: false`), and re-activating + `EXTERNAL_SETUP` re-resolved `usbPhoneAddress` via the 500 ms neighbor poll and reconnected over `_readyfor._tcp` (`transportGeneration: 3`).
- **Deferred / Environment-Bound Items:**
  - `smartconnect-display` live extend/mirror testing was **not run** further per user instruction ("leave the display features testing rest all is working").
  - Live RF Wi-Fi ↔ USB switching could not keep `wlan0` associated because the AP `scotpio` was at `-92..-96 dBm` (`REASON_FRAMEWORK_DISCONNECT_CONNECTED_SCORE`); `switch_transport` to `"wifi"` failed cleanly with `ok: false`.

### Verification Gate
- `python3 .agents/skills/cross-platform-isolation/scripts/verify_os_isolation.py`: **passed** (`passed=266, failed=0, ignored=21`, zero OS-isolation violations across 29 pure shared modules).
- Zero runtime `adb` calls exist anywhere in `src/`.
