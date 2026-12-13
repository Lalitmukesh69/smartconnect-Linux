# Smart Connect for Linux — USB Connectivity Investigation Tracker

> **Last Updated:** 2026-12-12 19:45 IST  
> **Overall Status:** **Phase 0 (Bytecode Analysis & Live Device Verification)** — In Progress  
> **Approved Plan:** [implementation_plan.md](file:///home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/implementation_plan.md)  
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

1. **Exact PC -> Phone Wired Initiation Mechanism:**
   - Why does `ParingActivity` crash on OS `USB_ACCESSORY_ATTACHED` when `18d1:2d01` enumerates in version `09.0.4.005.0`? How does Windows Smart Connect trigger wired mode on a non-ADB stock phone without hitting that crash — does it speak on AOAP Interface 0 bulk endpoints, keep `ParingActivity` / `DashBoardActivity` active first, switch to `2048` (`readyfor`) / `ncm` / `rndis` differently, or rely on a different USB mechanism?
2. **`nk7` (`RdpNetworkManager`) Initialization & `g76` Caller Audit:**
   - Still need to inspect `nk7.h` callers (indexed in [steps/641/output.txt](file:///home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/.system_generated/steps/641/output.txt)) to see what initializes `nk7` cleanly and what calls `g76.Q0` (`setNcmFunction`) / `g76.Y0` (`setTetheringFunction`) (`192.168.201.161/24` vs `162/24`).
3. **Why `usb0` Under `ncm` Lacked IPv4 (`10.239.6.210`) & Whether `rndis` Works:**
   - Need to test `svc usb setFunctions rndis` and check why `ncm` lost/lacked `10.239.6.210` (check `ip rule` / `ip route show table all` / `IpServer` logs) vs `TetheringManager.startTethering` triggered by Smart Connect itself (`192.168.201.161/24`).
4. **Full-Feature WebRTC & Socket Verification Over Wired Link:**
   - Once wired IP (`rndis` / `ncm` / `adb forward` + `hk7` or `192.168.201.16x`) is up with `nk7` active: verify mDNS (`_readyfor._tcp.local.`), TLS WS, `File Station`, and **WebRTC ICE candidate gathering + video/audio streaming** (`NetworkMonitorAutoDetect` behavior on tethered USB NICs vs `127.0.0.1`).

---

## 5. Exact Continuation Checklist (Next Session)

1. **Static Bytecode Follow-ups (can run even before plugging phone in):**
   - Check callers of `nk7.h` (from `steps/641/output.txt`) and locate `[ Tethering ]` logger class in `classes1.asm` / `classes2.dex.asm` to see why `14224` didn't instantiate `nk7`/`fk7`.
   - Find exact callers of `g76.Q0` (`setNcmFunction`) and `g76.Y0` (`setTetheringFunction`), and check `AndroidManifest.xml` in `base.apk` for all USB intents/receivers/activities (`AccessoryHandlerActivity`, `ParingActivity`, `BootCompleted`, etc.).
   - Check `bk7` + `vy9` + `gx6` + `ak7` (`UsbAccessory`) vs `usb_device_filter` to clarify every role of AOAP vs NCM/RNDIS/ADB.
2. **Live Edge 50 Neo Verification (when phone is reconnected & unlocked):**
   - Reset USB mode cleanly (`svc usb setFunctions`) if needed, open Smart Connect (`com.motorola.mobiledesktop`) once so `nk7` is verified active in `MotoDesktopLog`.
   - Test **USB RNDIS** (`svc usb setFunctions rndis`) and inspect `ip addr show dev rndis0`/`usb0`, `ip route show table all`, `/proc/net/arp`, and `MotoDesktopLog` (`UsbNetSM`, `UsbDiscoveryManager`).
   - Test **NCM** again with full `logcat` around `IpServer` / `DhcpServer` to see why `10.239.6.210` wasn't on `usb0`, and test triggering `TetheringManager` / Smart Connect `"setup_usb_conn"` (`DashBoardActivity` / `EXTERNAL_SETUP`) to observe real `setNcmFunction` (`192.168.201.161/24`) behavior!
   - Test **AOAP** while holding Interface 0 (`0x81`/`0x01`) open and observing `ParingActivity` / `bk7` when `mobiledesktop` is already initialized/foreground.
   - Verify end-to-end **mDNS -> TLS WS -> File Station -> WebRTC ICE / Screen Mirroring / Second Display / Webcam** over the working wired interface (plus evaluate ADB reverse/forward compatibility path).
3. **Plan Finalization & Implementation:**
   - Update [implementation_plan.md](file:///home/lalitmukesh/.gemini/antigravity/brain/d65b2074-d82c-42c2-9034-b39b3575d50a/implementation_plan.md) with the finalized wired transport architecture and begin Phase 1 code changes.
