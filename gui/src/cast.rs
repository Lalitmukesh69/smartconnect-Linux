//! "Cast to TV" (Miracast via GNOME Network Displays) in the Display tab.
//!
//! Launches and supervises `gnome-network-displays` (native binary or Flathub
//! `org.gnome.NetworkDisplays`, transparently using `flatpak-spawn --host` when running inside
//! Smart Connect's own Flatpak sandbox).
//!
//! Design invariants:
//! - **Zero idle wakeups / zero eager spawns:** No polling timers exist anywhere in this module,
//!   and no subprocess is spawned until the user explicitly clicks **Cast to TV** (or **Check**).
//! - **Event-driven supervision:** `G_MESSAGES_DEBUG=Gnd` stdout/stderr pipes and a `child.wait()`
//!   reaper thread stream state transitions (`Idle` / `Starting` / `Casting` / `Error`) over an
//!   `async_channel` to the GTK main loop.
//! - **No orphan processes:** Children run in their own process group with `PR_SET_PDEATHSIG`
//!   (native), `--die-with-parent` (Flatpak), and `--watch-bus` (`flatpak-spawn`), and `stop()` /
//!   `shutdown()` cleanly terminate and reap them.
//! - **Protect active phone links:** Inspects `iw list`, `iw dev`, `nmcli`, and `pc_address`
//!   before launching and warns in plain language whenever Wi-Fi P2P would drop or disrupt Wi-Fi.

use std::cell::RefCell;
use std::collections::HashSet;
use std::env;
use std::ffi::CStr;
use std::io::{BufRead, BufReader};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gio, glib};

use crate::components::*;
use crate::theme::{IconKind, ModernIcon};

const NATIVE_BIN: &str = "gnome-network-displays";
const FLATPAK_APP_ID: &str = "org.gnome.NetworkDisplays";
const SELF_FLATPAK_ID: &str = "dev.smartconnect.Linux";
const CAST_BIN_ENV: &str = "SMARTCONNECT_CAST_BIN";

pub const INSTALL_FEDORA: &str = "sudo dnf install gnome-network-displays";
pub const INSTALL_ARCH: &str = "yay -S gnome-network-displays dnsmasq";
pub const INSTALL_DEBIAN: &str = "sudo apt install gnome-network-displays";
pub const INSTALL_FLATPAK: &str = "flatpak install flathub org.gnome.NetworkDisplays";
pub const FLATPAK_OVERRIDE_CMD: &str = "flatpak override --user --talk-name=org.freedesktop.Flatpak dev.smartconnect.Linux";

// ── State & Events ──────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CastState {
    Idle,
    Starting(String),
    Casting,
    Error(String),
}

impl Default for CastState {
    fn default() -> Self {
        Self::Idle
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Distro {
    Fedora,
    Arch,
    DebianUbuntu,
    Other,
}

impl Distro {
    pub fn label(self) -> &'static str {
        match self {
            Self::Fedora => "Fedora",
            Self::Arch => "Arch Linux",
            Self::DebianUbuntu => "Debian / Ubuntu",
            Self::Other => "Linux",
        }
    }

    pub fn install_command(self) -> &'static str {
        match self {
            Self::Fedora => INSTALL_FEDORA,
            Self::Arch => INSTALL_ARCH,
            Self::DebianUbuntu => INSTALL_DEBIAN,
            Self::Other => INSTALL_FLATPAK,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Backend {
    /// Custom override (`$SMARTCONNECT_CAST_BIN`) or native `gnome-network-displays` on `$PATH`.
    Native(PathBuf),
    /// Native host `flatpak run --die-with-parent org.gnome.NetworkDisplays`.
    HostFlatpak,
    /// Running inside Smart Connect Flatpak, spawning host native `gnome-network-displays`.
    SandboxHostNative(PathBuf),
    /// Running inside Smart Connect Flatpak, spawning host `org.gnome.NetworkDisplays` Flatpak.
    SandboxHostFlatpak,
}

impl Backend {
    fn is_flatpak_target(&self) -> bool {
        matches!(self, Self::HostFlatpak | Self::SandboxHostFlatpak)
    }

    fn uses_sandbox_spawn(&self) -> bool {
        matches!(self, Self::SandboxHostNative(_) | Self::SandboxHostFlatpak)
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Native(_) | Self::SandboxHostNative(_) => "native GNOME Network Displays",
            Self::HostFlatpak | Self::SandboxHostFlatpak => "GNOME Network Displays (Flatpak)",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Availability {
    Available(Backend),
    Missing { distro: Distro },
    SandboxBlocked { distro: Distro },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum P2pRisk {
    /// Hardware supports simultaneous STA + P2P across channels, or phone uses a separate link/radio.
    ConcurrentSafe { summary: String },
    /// Hardware supports STA + P2P only on a single shared channel (`#channels <= 1`).
    SingleChannelRisk { detail: String },
    /// Hardware cannot run STA (`managed`) and P2P at the same time; active Wi-Fi will drop.
    WillDropWifi { detail: String },
    /// No Wi-Fi P2P capability (`P2P-client`/`P2P-GO`) found on any wireless adapter.
    Unsupported { detail: String },
    /// Could not inspect Wi-Fi combinations (e.g. `iw` missing or sandbox blocked).
    Unknown { detail: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrereqReport {
    pub availability: Availability,
    pub p2p: P2pRisk,
    pub nm_running: Option<bool>,
    pub nm_has_p2p_device: Option<bool>,
    pub wayland: bool,
    pub pipewire_ok: bool,
    pub portal_ok: Option<bool>,
    pub missing_gst: Vec<String>,
    pub notes: Vec<String>,
}

impl PrereqReport {
    /// Plain-language warning that should be confirmed by the user BEFORE spawning anything.
    pub fn pre_launch_warning(&self, phone_connected: bool, phone_name: Option<&str>) -> Option<PreLaunchWarning> {
        let phone = phone_name.filter(|n| !n.trim().is_empty()).unwrap_or("your phone");

        match &self.p2p {
            P2pRisk::WillDropWifi { detail } if phone_connected => {
                return Some(PreLaunchWarning {
                    title: "Casting will disconnect your phone".into(),
                    body: format!(
                        "{detail}\n\nStarting GNOME Network Displays activates Wi-Fi Direct discovery \
                         and will drop your Wi-Fi link to {phone}. Active phone features (mirroring, \
                         files, notifications) will pause until Wi-Fi reconnects."
                    ),
                    confirm_label: "Cast anyway".into(),
                    destructive: true,
                });
            }
            P2pRisk::WillDropWifi { detail } => {
                return Some(PreLaunchWarning {
                    title: "Casting will disconnect Wi-Fi".into(),
                    body: format!(
                        "{detail}\n\nStarting Miracast on this single-radio card will disconnect your \
                         PC's normal Wi-Fi network while casting."
                    ),
                    confirm_label: "Cast anyway".into(),
                    destructive: true,
                });
            }
            P2pRisk::SingleChannelRisk { detail } if phone_connected => {
                return Some(PreLaunchWarning {
                    title: "Casting may interrupt your phone link".into(),
                    body: format!(
                        "{detail}\n\nYour PC is connected to {phone} over Wi-Fi. If the TV chooses a \
                         different channel than your router, Wi-Fi may stutter or disconnect."
                    ),
                    confirm_label: "Cast anyway".into(),
                    destructive: false,
                });
            }
            P2pRisk::Unsupported { detail } => {
                return Some(PreLaunchWarning {
                    title: "Wi-Fi P2P (Miracast) is not supported".into(),
                    body: format!(
                        "{detail}\n\nMiracast TVs will not appear on this adapter. You can still open \
                         GNOME Network Displays if you want to check for Chromecast / network receivers."
                    ),
                    confirm_label: "Open anyway".into(),
                    destructive: false,
                });
            }
            P2pRisk::Unknown { detail } if phone_connected => {
                return Some(PreLaunchWarning {
                    title: "Could not verify Wi-Fi P2P concurrency".into(),
                    body: format!(
                        "{detail}\n\nStarting Miracast may temporarily interrupt or disconnect the \
                         Wi-Fi link to {phone} on single-radio adapters."
                    ),
                    confirm_label: "Cast anyway".into(),
                    destructive: false,
                });
            }
            _ => {}
        }

        if self.nm_running == Some(false) {
            return Some(PreLaunchWarning {
                title: "NetworkManager is not running".into(),
                body: "GNOME Network Displays needs NetworkManager (with wpa_supplicant) for Miracast \
                       Wi-Fi P2P discovery. Chromecast receivers on your LAN may still appear."
                    .into(),
                confirm_label: "Open anyway".into(),
                destructive: false,
            });
        }
        if self.wayland && (!self.pipewire_ok || self.portal_ok == Some(false)) {
            return Some(PreLaunchWarning {
                title: "Wayland screen capture portal unavailable".into(),
                body: "PipeWire or xdg-desktop-portal was not detected in this session. Screen capture \
                       in GNOME Network Displays may fail to start."
                    .into(),
                confirm_label: "Open anyway".into(),
                destructive: false,
            });
        }
        if !self.missing_gst.is_empty() {
            return Some(PreLaunchWarning {
                title: "Missing GStreamer casting plugins".into(),
                body: format!(
                    "Some GStreamer elements expected by GNOME Network Displays were not found ({}). \
                     Video or audio streaming may fail unless those codec plugins are installed.",
                    self.missing_gst.join(", ")
                ),
                confirm_label: "Open anyway".into(),
                destructive: false,
            });
        }

        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreLaunchWarning {
    pub title: String,
    pub body: String,
    pub confirm_label: String,
    pub destructive: bool,
}

#[derive(Debug)]
enum CastEvent {
    PreflightDone {
        report: PrereqReport,
        launch_after: bool,
    },
    LogLine {
        run_id: u64,
        line: String,
    },
    Exited {
        run_id: u64,
        status: Option<ExitStatus>,
    },
}

// ── Distro & Environment Detection ──────────────────────────────────────────

pub fn in_flatpak() -> bool {
    env::var_os("FLATPAK_ID").is_some_and(|v| !v.is_empty()) || Path::new("/.flatpak-info").exists()
}

pub fn detect_distro() -> Distro {
    let paths = if in_flatpak() {
        ["/run/host/os-release", "/run/host/etc/os-release", "/etc/os-release"]
    } else {
        ["/etc/os-release", "/usr/lib/os-release", "/etc/os-release"]
    };
    for p in paths {
        if let Ok(text) = std::fs::read_to_string(p) {
            let d = parse_os_release(&text);
            if d != Distro::Other {
                return d;
            }
        }
    }
    Distro::Other
}

pub fn parse_os_release(text: &str) -> Distro {
    let mut id = String::new();
    let mut id_like = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let val = v.trim().trim_matches('"').trim_matches('\'').to_ascii_lowercase();
            match k.trim() {
                "ID" => id = val,
                "ID_LIKE" => id_like = val,
                _ => {}
            }
        }
    }
    let has_token = |haystack: &str, needles: &[&str]| {
        haystack
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
            .any(|tok| needles.contains(&tok))
    };
    if has_token(&id, &["fedora", "rhel", "centos", "rocky", "almalinux", "nobara"])
        || has_token(&id_like, &["fedora", "rhel"])
    {
        Distro::Fedora
    } else if has_token(&id, &["arch", "manjaro", "endeavouros", "cachyos", "garuda"])
        || has_token(&id_like, &["arch"])
    {
        Distro::Arch
    } else if has_token(&id, &["debian", "ubuntu", "pop", "linuxmint", "elementary", "zorin"])
        || has_token(&id_like, &["debian", "ubuntu"])
    {
        Distro::DebianUbuntu
    } else {
        Distro::Other
    }
}

fn is_executable(p: &Path) -> bool {
    p.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn find_in_path(name: &str, extra_dirs: &[&str]) -> Option<PathBuf> {
    if let Some(path) = env::var_os("PATH") {
        if let Some(found) = env::split_paths(&path).map(|d| d.join(name)).find(|p| is_executable(p)) {
            return Some(found);
        }
    }
    extra_dirs
        .iter()
        .map(|d| Path::new(d).join(name))
        .find(|p| is_executable(p))
}

fn run_cmd(program: &str, args: &[&str], via_host_spawn: bool) -> Option<std::process::Output> {
    let mut cmd = if via_host_spawn {
        let mut c = Command::new("flatpak-spawn");
        c.arg("--host").arg(program).args(args);
        c
    } else {
        let mut c = Command::new(program);
        c.args(args);
        c
    };
    cmd.stdin(Stdio::null()).output().ok()
}

fn run_cmd_stdout(program: &str, args: &[&str], via_host_spawn: bool) -> Option<String> {
    let out = run_cmd(program, args, via_host_spawn)?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn can_flatpak_spawn_host() -> bool {
    Command::new("flatpak-spawn")
        .args(["--host", "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn detect_availability(sandboxed: bool, distro: Distro) -> (Availability, bool) {
    // Allow deterministic stub/override binary via `$SMARTCONNECT_CAST_BIN`.
    if let Some(override_bin) = env::var_os(CAST_BIN_ENV).filter(|v| !v.is_empty()) {
        let p = PathBuf::from(override_bin);
        if is_executable(&p) {
            return (Availability::Available(Backend::Native(p)), false);
        }
        if let Some(name) = p.to_str() {
            if let Some(found) = find_in_path(name, &[]) {
                return (Availability::Available(Backend::Native(found)), false);
            }
        }
    }

    if sandboxed {
        if !can_flatpak_spawn_host() {
            return (Availability::SandboxBlocked { distro }, false);
        }
        if let Some(path) = run_cmd_stdout("sh", &["-c", &format!("command -v {NATIVE_BIN}")], true)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
        {
            return (Availability::Available(Backend::SandboxHostNative(PathBuf::from(path))), true);
        }
        if run_cmd("flatpak", &["info", FLATPAK_APP_ID], true).is_some_and(|o| o.status.success()) {
            return (Availability::Available(Backend::SandboxHostFlatpak), true);
        }
        return (Availability::Missing { distro }, true);
    }

    if let Some(bin) = find_in_path(NATIVE_BIN, &["/usr/bin", "/usr/local/bin"]) {
        return (Availability::Available(Backend::Native(bin)), false);
    }
    if find_in_path("flatpak", &["/usr/bin"]).is_some()
        && run_cmd("flatpak", &["info", FLATPAK_APP_ID], false).is_some_and(|o| o.status.success())
    {
        return (Availability::Available(Backend::HostFlatpak), false);
    }
    (Availability::Missing { distro }, false)
}

// ── iw list / NetworkManager / Link Topology Analysis ───────────────────────

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhyCap {
    pub name: String,
    pub index: Option<u32>,
    pub modes: Vec<String>,
    pub combinations: Vec<IfaceCombo>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IfaceCombo {
    /// Each `#{ mode1, mode2 } <= limit` group in a single `*` combination rule.
    pub groups: Vec<(Vec<String>, u32)>,
    pub total: u32,
    pub channels: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PhyConcurrency {
    NoP2p,
    Exclusive,
    SingleChannel,
    MultiChannel,
}

impl PhyCap {
    pub fn has_p2p(&self) -> bool {
        self.modes.iter().any(|m| m == "P2P-client" || m == "P2P-GO")
    }

    pub fn concurrency(&self) -> PhyConcurrency {
        if !self.has_p2p() {
            return PhyConcurrency::NoP2p;
        }
        let mut best = PhyConcurrency::Exclusive;
        for c in &self.combinations {
            if !c.supports_concurrent_managed_p2p() {
                continue;
            }
            if c.channels >= 2 {
                return PhyConcurrency::MultiChannel;
            }
            best = PhyConcurrency::SingleChannel;
        }
        best
    }
}

impl IfaceCombo {
    fn supports_concurrent_managed_p2p(&self) -> bool {
        if self.total < 2 {
            return false;
        }
        let is_p2p = |m: &str| m == "P2P-client" || m == "P2P-GO";
        let mut managed_groups = Vec::new();
        let mut p2p_groups = Vec::new();
        for (idx, (modes, limit)) in self.groups.iter().enumerate() {
            if *limit == 0 {
                continue;
            }
            if modes.iter().any(|m| m == "managed") {
                managed_groups.push((idx, *limit));
            }
            if modes.iter().any(|m| is_p2p(m)) {
                p2p_groups.push((idx, *limit));
            }
        }
        for (mi, m_lim) in &managed_groups {
            for (pi, p_lim) in &p2p_groups {
                if mi != pi {
                    return true;
                }
                if *m_lim >= 2 && *p_lim >= 2 {
                    return true;
                }
            }
        }
        false
    }
}

pub fn parse_iw_list(text: &str) -> Vec<PhyCap> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Sec {
        None,
        Modes,
        Combos,
    }
    let mut phys = Vec::new();
    let mut cur: Option<PhyCap> = None;
    let mut sec = Sec::None;
    let mut pending_combo: Option<String> = None;

    let flush_combo = |cur: &mut Option<PhyCap>, pending: &mut Option<String>| {
        if let (Some(phy), Some(raw)) = (cur.as_mut(), pending.take()) {
            if let Some(c) = parse_combo_rule(&raw) {
                phy.combinations.push(c);
            }
        }
    };

    for line in text.lines() {
        if let Some(name) = line.strip_prefix("Wiphy ") {
            flush_combo(&mut cur, &mut pending_combo);
            if let Some(p) = cur.take() {
                phys.push(p);
            }
            cur = Some(PhyCap { name: name.trim().to_owned(), ..PhyCap::default() });
            sec = Sec::None;
            continue;
        }
        let Some(phy) = cur.as_mut() else { continue };
        let trimmed = line.trim();

        if let Some(idx_str) = trimmed.strip_prefix("wiphy index:") {
            if let Ok(idx) = idx_str.trim().parse::<u32>() {
                phy.index = Some(idx);
            }
            continue;
        }
        if trimmed == "Supported interface modes:" {
            flush_combo(&mut cur, &mut pending_combo);
            sec = Sec::Modes;
            continue;
        }
        if trimmed == "valid interface combinations:" {
            flush_combo(&mut cur, &mut pending_combo);
            sec = Sec::Combos;
            continue;
        }
        if trimmed == "interface combinations are not supported" {
            flush_combo(&mut cur, &mut pending_combo);
            sec = Sec::None;
            continue;
        }

        // Top-level subsections under a Wiphy start with a single `\t` (and not `\t\t` or `\t *`).
        let single_tab_header = line.starts_with('\t') && !line.starts_with("\t\t") && !trimmed.starts_with('*');
        if single_tab_header {
            flush_combo(&mut cur, &mut pending_combo);
            sec = Sec::None;
            continue;
        }

        match sec {
            Sec::Modes => {
                if let Some(mode) = trimmed.strip_prefix("* ") {
                    phy.modes.push(mode.trim().to_owned());
                } else if !trimmed.is_empty() && !trimmed.starts_with('*') {
                    sec = Sec::None;
                }
            }
            Sec::Combos => {
                if let Some(rule) = trimmed.strip_prefix("* ") {
                    flush_combo(&mut cur, &mut pending_combo);
                    pending_combo = Some(rule.to_owned());
                } else if let Some(buf) = pending_combo.as_mut() {
                    if !trimmed.is_empty() {
                        buf.push(' ');
                        buf.push_str(trimmed);
                    }
                }
            }
            Sec::None => {}
        }
    }
    flush_combo(&mut cur, &mut pending_combo);
    if let Some(p) = cur {
        phys.push(p);
    }
    phys
}

fn parse_combo_rule(raw: &str) -> Option<IfaceCombo> {
    let mut groups = Vec::new();
    let mut rest = raw;
    while let Some(start) = rest.find("#{") {
        let after_brace = &rest[start + 2..];
        let Some(end_brace) = after_brace.find('}') else { break };
        let modes: Vec<String> = after_brace[..end_brace]
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        let after = &after_brace[end_brace + 1..];
        let limit = parse_le_number(after).unwrap_or(1);
        groups.push((modes, limit));
        rest = after;
    }
    if groups.is_empty() {
        return None;
    }
    let total = raw
        .split("total")
        .nth(1)
        .and_then(parse_le_number)
        .unwrap_or_else(|| groups.iter().map(|(_, l)| *l).sum());
    let channels = raw
        .split("#channels")
        .nth(1)
        .and_then(parse_le_number)
        .unwrap_or(1);
    Some(IfaceCombo { groups, total, channels })
}

fn parse_le_number(s: &str) -> Option<u32> {
    let idx = s.find("<=")?;
    let tail = s[idx + 2..].trim_start();
    let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NmDevice {
    device: String,
    dev_type: String,
    state: String,
    connection: String,
}

fn split_nmcli_escaped(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut escaped = false;
    for ch in line.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == ':' {
            fields.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    fields.push(cur);
    fields
}

fn parse_nmcli_devices(text: &str) -> Vec<NmDevice> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| {
            let f = split_nmcli_escaped(l);
            if f.len() < 3 {
                return None;
            }
            Some(NmDevice {
                device: f[0].clone(),
                dev_type: f[1].clone(),
                state: f[2].clone(),
                connection: f.get(3).cloned().unwrap_or_default(),
            })
        })
        .collect()
}

/// Maps local IP addresses to network interface names using `getifaddrs(3)` (no subprocesses).
fn interface_for_ip(target: IpAddr) -> Option<String> {
    let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` initializes `ifap` on success; freed with `freeifaddrs` before return.
    if unsafe { libc::getifaddrs(&mut ifap) } != 0 || ifap.is_null() {
        return None;
    }
    let mut found = None;
    let mut cur = ifap;
    while !cur.is_null() {
        // SAFETY: `cur` walks a valid linked list returned by `getifaddrs`.
        let ifa = unsafe { &*cur };
        if !ifa.ifa_addr.is_null() && !ifa.ifa_name.is_null() {
            // SAFETY: `ifa_addr` points to a valid `sockaddr` of family `sa_family`.
            let family = unsafe { (*ifa.ifa_addr).sa_family as i32 };
            let ip_opt = match (family, target) {
                (libc::AF_INET, IpAddr::V4(_)) => {
                    // SAFETY: family is `AF_INET`, so `sockaddr_in` is valid.
                    let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                    Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr))))
                }
                (libc::AF_INET6, IpAddr::V6(_)) => {
                    // SAFETY: family is `AF_INET6`, so `sockaddr_in6` is valid.
                    let sin6 = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in6) };
                    Some(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr)))
                }
                _ => None,
            };
            if ip_opt == Some(target) {
                // SAFETY: `ifa_name` is a NUL-terminated C string.
                let name = unsafe { CStr::from_ptr(ifa.ifa_name) }.to_string_lossy().into_owned();
                found = Some(name);
                break;
            }
        }
        cur = ifa.ifa_next;
    }
    // SAFETY: `ifap` came from `getifaddrs` above.
    unsafe { libc::freeifaddrs(ifap) };
    found
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiLinkInfo {
    iface: String,
    phy_index: Option<u32>,
    is_wireless: bool,
}

fn inspect_net_iface(iface: &str) -> WifiLinkInfo {
    let base = Path::new("/sys/class/net").join(iface);
    let is_wireless = base.join("wireless").exists() || base.join("phy80211").exists();
    let phy_index = std::fs::read_to_string(base.join("phy80211/index"))
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok());
    WifiLinkInfo { iface: iface.to_owned(), phy_index, is_wireless }
}

fn active_wifi_ifaces(nm_devs: &[NmDevice]) -> Vec<WifiLinkInfo> {
    if !nm_devs.is_empty() {
        return nm_devs
            .iter()
            .filter(|d| d.dev_type == "wifi" && d.state.starts_with("connected"))
            .map(|d| inspect_net_iface(&d.device))
            .collect();
    }
    let Ok(entries) = std::fs::read_dir("/sys/class/net") else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name != "lo")
        .filter_map(|name| {
            let info = inspect_net_iface(&name);
            if !info.is_wireless {
                return None;
            }
            let up = std::fs::read_to_string(Path::new("/sys/class/net").join(&name).join("operstate"))
                .ok()
                .is_some_and(|s| s.trim() == "up");
            up.then_some(info)
        })
        .collect()
}

/// Evaluates Miracast P2P readiness and whether launching will affect the active Wi-Fi / phone link.
pub fn evaluate_p2p_risk(
    phys: &[PhyCap],
    iw_available: bool,
    nm_has_p2p: Option<bool>,
    phone_link: Option<&WifiLinkInfo>,
    active_wifi: &[WifiLinkInfo],
) -> P2pRisk {
    if phys.is_empty() {
        if iw_available {
            return P2pRisk::Unsupported { detail: "No wireless (802.11) adapters were found by `iw list`.".into() };
        }
        return match nm_has_p2p {
            Some(false) => P2pRisk::Unsupported {
                detail: "NetworkManager reports no Wi-Fi P2P (`wifi-p2p`) device on this PC.".into(),
            },
            Some(true) => P2pRisk::Unknown {
                detail: "`iw` is not installed, so Wi-Fi P2P + router concurrency could not be checked.".into(),
            },
            None => P2pRisk::Unknown {
                detail: "Neither `iw` nor `nmcli` could be queried to check Wi-Fi P2P capabilities.".into(),
            },
        };
    }

    let p2p_phys: Vec<&PhyCap> = phys.iter().filter(|p| p.has_p2p()).collect();
    if p2p_phys.is_empty() {
        return P2pRisk::Unsupported {
            detail: "Your Wi-Fi adapter driver does not list `P2P-client` or `P2P-GO` modes in `iw list`.".into(),
        };
    }

    // If the phone link explicitly runs over a non-wireless interface (e.g., wired Ethernet), phone won't drop.
    let phone_on_wired = phone_link.is_some_and(|l| !l.is_wireless);
    if phone_on_wired {
        return P2pRisk::ConcurrentSafe {
            summary: format!(
                "Phone link runs on wired interface {} (Miracast Wi-Fi P2P won't interrupt it).",
                phone_link.map_or("Ethernet", |l| l.iface.as_str())
            ),
        };
    }

    // Determine which phy(s) carry the active Wi-Fi / phone link.
    let phone_phy = phone_link.and_then(|l| l.phy_index);
    let active_wifi_phys: HashSet<u32> = active_wifi.iter().filter_map(|w| w.phy_index).collect();

    // If another P2P-capable phy exists that does NOT carry the phone/active Wi-Fi link, safe!
    if let Some(dedicated) = p2p_phys.iter().find(|p| {
        p.index
            .is_some_and(|idx| Some(idx) != phone_phy && !active_wifi_phys.contains(&idx))
    }) {
        return P2pRisk::ConcurrentSafe {
            summary: format!("Dedicated P2P-capable radio ({}) available alongside active Wi-Fi.", dedicated.name),
        };
    }

    // Focus on the phy carrying the phone/active Wi-Fi link (or best P2P phy if Wi-Fi is idle).
    let target_phy = phone_phy
        .and_then(|idx| p2p_phys.iter().copied().find(|p| p.index == Some(idx)))
        .or_else(|| {
            p2p_phys
                .iter()
                .copied()
                .find(|p| p.index.is_some_and(|idx| active_wifi_phys.contains(&idx)))
        })
        .unwrap_or(p2p_phys[0]);

    let wifi_busy = phone_link.is_some_and(|l| l.is_wireless) || !active_wifi.is_empty();
    match target_phy.concurrency() {
        PhyConcurrency::MultiChannel => P2pRisk::ConcurrentSafe {
            summary: format!(
                "{} supports concurrent managed Wi-Fi and P2P across multiple channels.",
                target_phy.name
            ),
        },
        PhyConcurrency::SingleChannel if wifi_busy => P2pRisk::SingleChannelRisk {
            detail: format!(
                "{} supports simultaneous Wi-Fi and P2P only on a single channel (#channels <= 1).",
                target_phy.name
            ),
        },
        PhyConcurrency::SingleChannel => P2pRisk::ConcurrentSafe {
            summary: format!("{} supports Wi-Fi P2P (single-channel concurrency).", target_phy.name),
        },
        PhyConcurrency::Exclusive if wifi_busy => P2pRisk::WillDropWifi {
            detail: format!(
                "{} cannot maintain a router Wi-Fi (`managed`) link and a Miracast P2P link at the same time.",
                target_phy.name
            ),
        },
        PhyConcurrency::Exclusive => P2pRisk::ConcurrentSafe {
            summary: format!("{} supports Wi-Fi P2P (no active Wi-Fi connection at risk).", target_phy.name),
        },
        PhyConcurrency::NoP2p => P2pRisk::Unsupported {
            detail: "No Wi-Fi P2P capability found.".into(),
        },
    }
}

// ── System / Portal / GStreamer Prerequisites ───────────────────────────────

fn dbus_name_has_owner(bus: gio::BusType, name: &str) -> Option<bool> {
    let conn = gio::bus_get_sync(bus, gio::Cancellable::NONE).ok()?;
    let reply = conn
        .call_sync(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameHasOwner",
            Some(&(name,).to_variant()),
            Some(glib::VariantTy::new("(b)").expect("valid variant ty")),
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
        )
        .ok()?;
    let (owned,): (bool,) = glib::Variant::from(reply).get()?;
    if owned {
        return Some(true);
    }
    let act = conn
        .call_sync(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "ListActivatableNames",
            None,
            Some(glib::VariantTy::new("(as)").expect("valid variant ty")),
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
        )
        .ok()?;
    let (names,): (Vec<String>,) = glib::Variant::from(act).get()?;
    Some(names.iter().any(|n| n == name))
}

fn pipewire_socket_exists() -> bool {
    let runtime = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() })));
    let p = runtime.join("pipewire-0");
    p.metadata().is_ok_and(|m| m.file_type().is_socket())
}

fn check_gstreamer_elements(wayland: bool, host_spawn: bool) -> Vec<String> {
    let source = if wayland { "pipewiresrc" } else { "ximagesrc" };
    let script = format!(
        "command -v gst-inspect-1.0 >/dev/null 2>&1 || exit 42; \
         for el in {source} mpegtsmux rtpmp2tpay h264parse openh264enc x264enc vah264enc vaapih264enc; do \
           gst-inspect-1.0 \"$el\" >/dev/null 2>&1 || echo \"$el\"; \
         done"
    );
    let Some(out) = run_cmd("sh", &["-c", &script], host_spawn) else {
        return Vec::new();
    };
    if out.status.code() == Some(42) || !out.status.success() && out.stdout.is_empty() {
        return Vec::new();
    }
    let failed: HashSet<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect();

    let mut missing = Vec::new();
    if failed.contains(source) {
        missing.push(if wayland {
            "pipewiresrc (pipewire-gstreamer)".into()
        } else {
            "ximagesrc".into()
        });
    }
    for req in ["mpegtsmux", "rtpmp2tpay", "h264parse"] {
        if failed.contains(req) {
            missing.push(req.into());
        }
    }
    if ["openh264enc", "x264enc", "vah264enc", "vaapih264enc"]
        .iter()
        .all(|enc| failed.contains(*enc))
    {
        missing.push("H.264 encoder (openh264enc / x264enc / vah264enc)".into());
    }
    missing
}

fn gather_prereqs(phone_connected: bool, pc_address: Option<String>) -> PrereqReport {
    let sandboxed = in_flatpak();
    let distro = detect_distro();
    let (availability, host_spawn) = detect_availability(sandboxed, distro);

    // Run `iw list` on host (or locally if native).
    let iw_out = if sandboxed && host_spawn {
        run_cmd_stdout("sh", &["-c", "PATH=\"$PATH:/usr/sbin:/sbin\" iw list"], true)
    } else if !sandboxed {
        find_in_path("iw", &["/usr/sbin", "/sbin"]).and_then(|p| {
            run_cmd_stdout(&p.to_string_lossy(), &["list"], false)
        })
    } else {
        None
    };
    let iw_available = iw_out.is_some();
    let phys = iw_out.as_deref().map(parse_iw_list).unwrap_or_default();

    // Query `nmcli` device list (tells us NM status, wifi-p2p presence, and connected Wi-Fi links).
    let nm_raw = if !sandboxed || host_spawn {
        run_cmd_stdout("nmcli", &["-t", "-f", "DEVICE,TYPE,STATE,CONNECTION", "device"], host_spawn)
    } else {
        None
    };
    let nm_devs = nm_raw.as_deref().map(parse_nmcli_devices).unwrap_or_default();
    let nm_running = if nm_raw.is_some() {
        Some(true)
    } else {
        dbus_name_has_owner(gio::BusType::System, "org.freedesktop.NetworkManager")
    };
    let nm_has_p2p_device = if !nm_devs.is_empty() {
        Some(nm_devs.iter().any(|d| d.dev_type == "wifi-p2p"))
    } else {
        None
    };

    let phone_link = if phone_connected {
        pc_address
            .as_deref()
            .and_then(|s| s.parse::<IpAddr>().ok())
            .and_then(interface_for_ip)
            .map(|iface| inspect_net_iface(&iface))
    } else {
        None
    };
    let active_wifi = active_wifi_ifaces(&nm_devs);
    let mut p2p = evaluate_p2p_risk(&phys, iw_available, nm_has_p2p_device, phone_link.as_ref(), &active_wifi);

    // Even if `iw list` showed P2P modes, if NM explicitly has no `wifi-p2p` device (e.g. `iwd` backend), flag it.
    let mut notes = Vec::new();
    if nm_running == Some(true) && nm_has_p2p_device == Some(false) && !matches!(p2p, P2pRisk::Unsupported { .. }) {
        p2p = P2pRisk::Unsupported {
            detail: "NetworkManager shows no `wifi-p2p` device (wpa_supplicant P2P may be disabled or using iwd).".into(),
        };
    }

    let wayland = env::var("XDG_SESSION_TYPE")
        .map(|v| v.eq_ignore_ascii_case("wayland"))
        .unwrap_or_else(|_| env::var_os("WAYLAND_DISPLAY").is_some());
    let pipewire_ok = pipewire_socket_exists();
    let portal_ok = if wayland {
        dbus_name_has_owner(gio::BusType::Session, "org.freedesktop.portal.Desktop")
    } else {
        None
    };

    let is_flatpak_target = matches!(&availability, Availability::Available(b) if b.is_flatpak_target());
    let is_custom_stub = matches!(&availability, Availability::Available(Backend::Native(_)))
        && env::var_os(CAST_BIN_ENV).is_some_and(|v| !v.is_empty());
    let missing_gst = if matches!(&availability, Availability::Available(_)) && !is_flatpak_target && !is_custom_stub {
        check_gstreamer_elements(wayland, host_spawn)
    } else {
        Vec::new()
    };

    if matches!(p2p, P2pRisk::ConcurrentSafe { .. }) {
        if let P2pRisk::ConcurrentSafe { ref summary } = p2p {
            notes.push(summary.clone());
        }
    }
    if nm_running == Some(false) {
        notes.push("NetworkManager is not running (required for Miracast P2P).".into());
    }
    if wayland && !pipewire_ok {
        notes.push("PipeWire socket not found (required for Wayland screen capture).".into());
    }
    if wayland && portal_ok == Some(false) {
        notes.push("xdg-desktop-portal is not running (required for Wayland screen selection).".into());
    }
    if !missing_gst.is_empty() {
        notes.push(format!("Missing GStreamer plugins: {}", missing_gst.join(", ")));
    }

    PrereqReport {
        availability,
        p2p,
        nm_running,
        nm_has_p2p_device,
        wayland,
        pipewire_ok,
        portal_ok,
        missing_gst,
        notes,
    }
}

// ── Gnd Output Parser ───────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogSignal {
    Started,
    State(CastState),
    Warning(String),
}

/// Parses one line of `G_MESSAGES_DEBUG=Gnd` stdout/stderr from `gnome-network-displays`.
pub fn parse_gnd_line(line: &str) -> Option<LogSignal> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains("GNOME Network Displays v") && trimmed.contains("started") {
        return Some(LogSignal::Started);
    }
    if trimmed.contains("ND_SINK_STATE_STREAMING") {
        return Some(LogSignal::State(CastState::Casting));
    }
    if trimmed.contains("ND_SINK_STATE_ENSURE_FIREWALL") {
        return Some(LogSignal::State(CastState::Starting("Configuring firewall…".into())));
    }
    if trimmed.contains("ND_SINK_STATE_WAIT_P2P") {
        return Some(LogSignal::State(CastState::Starting("Connecting to receiver via Wi-Fi P2P…".into())));
    }
    if trimmed.contains("ND_SINK_STATE_WAIT_SOCKET") {
        return Some(LogSignal::State(CastState::Starting("Negotiating RTSP stream socket…".into())));
    }
    if trimmed.contains("ND_SINK_STATE_WAIT_STREAMING") {
        return Some(LogSignal::State(CastState::Starting("Starting wireless video stream…".into())));
    }
    if trimmed.contains("ND_SINK_STATE_DISCONNECTED") {
        return Some(LogSignal::State(CastState::Starting(
            "Receiver disconnected — select a display or close the window".into(),
        )));
    }
    if trimmed.contains("ND_SINK_STATE_ERROR") {
        return Some(LogSignal::State(CastState::Error(
            "Streaming failed in GNOME Network Displays".into(),
        )));
    }
    if trimmed.contains("Screencasting portal is unavailable") {
        return Some(LogSignal::Warning(
            "Screen capture portal is unavailable (PipeWire / xdg-desktop-portal)".into(),
        ));
    }
    if let Some(idx) = trimmed.find("Failed to create screencast session:") {
        return Some(LogSignal::Warning(trimmed[idx..].to_owned()));
    }
    if trimmed.contains("Error creating video source element") {
        return Some(LogSignal::State(CastState::Error(
            "Missing GStreamer video source plugin (pipewiresrc / ximagesrc)".into(),
        )));
    }
    if trimmed.contains("Error creating intervideosink") {
        return Some(LogSignal::State(CastState::Error(
            "Missing GStreamer elements required for streaming".into(),
        )));
    }
    None
}

// ── CastService (Shared Headless Lifecycle Owner) ───────────────────────────

struct ActiveProcess {
    run_id: u64,
    backend: Backend,
    pid: Arc<Mutex<Option<libc::pid_t>>>,
    stop_requested: Arc<AtomicBool>,
    started_at: Instant,
    saw_startup_log: bool,
    last_error: Option<String>,
}

struct ServiceInner {
    state: CastState,
    checking: bool,
    prereqs: Option<PrereqReport>,
    phone_connected: bool,
    phone_name: Option<String>,
    pc_address: Option<String>,
    next_run_id: u64,
    active: Option<ActiveProcess>,
    pending_confirm: bool,
    on_state: Option<Rc<dyn Fn()>>,
    on_toast: Option<Rc<dyn Fn(&str)>>,
    on_confirm: Option<Rc<dyn Fn(PreLaunchWarning, Backend)>>,
}

impl Default for ServiceInner {
    fn default() -> Self {
        Self {
            state: CastState::Idle,
            checking: false,
            prereqs: None,
            phone_connected: false,
            phone_name: None,
            pc_address: None,
            next_run_id: 1,
            active: None,
            pending_confirm: false,
            on_state: None,
            on_toast: None,
            on_confirm: None,
        }
    }
}

pub struct CastService {
    inner: RefCell<ServiceInner>,
    tx: async_channel::Sender<CastEvent>,
    rx: RefCell<Option<async_channel::Receiver<CastEvent>>>,
    loop_started: std::cell::Cell<bool>,
}

impl CastService {
    pub fn new() -> Rc<Self> {
        let (tx, rx) = async_channel::unbounded();
        Rc::new(Self {
            inner: RefCell::default(),
            tx,
            rx: RefCell::new(Some(rx)),
            loop_started: std::cell::Cell::new(false),
        })
    }

    /// Starts the passive `async_channel` consumer only on first interactive action (0 idle wakeups).
    fn ensure_event_loop(self: &Rc<Self>) {
        if self.loop_started.replace(true) {
            return;
        }
        let Some(rx) = self.rx.borrow_mut().take() else { return };
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(ev) = rx.recv().await {
                let Some(svc) = weak.upgrade() else { break };
                svc.handle_event(ev);
            }
        });
    }

    pub fn set_phone_link(&self, connected: bool, pc_address: Option<&str>, phone_name: Option<&str>) {
        let mut st = self.inner.borrow_mut();
        let changed = st.phone_connected != connected || st.pc_address.as_deref() != pc_address;
        st.phone_connected = connected;
        st.pc_address = pc_address.map(str::to_owned);
        st.phone_name = phone_name.map(str::to_owned);
        if changed {
            // Link topology changed; clear cached prereq result so the next Cast click re-checks.
            st.prereqs = None;
        }
    }

    pub fn state(&self) -> CastState {
        self.inner.borrow().state.clone()
    }

    pub fn checking(&self) -> bool {
        self.inner.borrow().checking
    }

    pub fn prereqs(&self) -> Option<PrereqReport> {
        self.inner.borrow().prereqs.clone()
    }

    pub fn active_backend_label(&self) -> Option<&'static str> {
        self.inner.borrow().active.as_ref().map(|a| a.backend.label())
    }

    pub fn is_running(&self) -> bool {
        self.inner.borrow().active.is_some()
    }

    pub fn attach_callbacks(
        &self,
        on_state: impl Fn() + 'static,
        on_toast: impl Fn(&str) + 'static,
        on_confirm: impl Fn(PreLaunchWarning, Backend) + 'static,
    ) {
        let mut st = self.inner.borrow_mut();
        st.on_state = Some(Rc::new(on_state));
        st.on_toast = Some(Rc::new(on_toast));
        st.on_confirm = Some(Rc::new(on_confirm));
    }

    pub fn detach_callbacks(&self) {
        let mut st = self.inner.borrow_mut();
        st.on_state = None;
        st.on_toast = None;
        st.on_confirm = None;
        st.pending_confirm = false;
    }

    fn emit_state(&self) {
        let cb = self.inner.borrow().on_state.clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    fn emit_toast(&self, msg: &str) {
        let cb = self.inner.borrow().on_toast.clone();
        if let Some(cb) = cb {
            cb(msg);
        }
    }

    /// Runs prerequisite + Wi-Fi P2P checks on a background thread; if `launch_after` is true and
    /// `gnome-network-displays` is available, either warns or launches immediately.
    pub fn trigger_check(self: &Rc<Self>, launch_after: bool) {
        self.ensure_event_loop();
        let (phone_connected, pc_address) = {
            let mut st = self.inner.borrow_mut();
            if st.checking || st.active.is_some() {
                return;
            }
            st.checking = true;
            (st.phone_connected, st.pc_address.clone())
        };
        self.emit_state();

        let tx = self.tx.clone();
        std::thread::Builder::new()
            .name("smartconnect-cast-check".into())
            .spawn(move || {
                let report = gather_prereqs(phone_connected, pc_address);
                let _ = tx.send_blocking(CastEvent::PreflightDone { report, launch_after });
            })
            .expect("spawning cast preflight thread");
    }

    /// User clicked Cast to TV (or Stop if already active).
    pub fn toggle(self: &Rc<Self>) {
        if self.inner.borrow().active.is_some() {
            self.stop();
        } else {
            self.trigger_check(true);
        }
    }

    pub fn confirm_cancel(&self) {
        self.inner.borrow_mut().pending_confirm = false;
    }

    pub fn confirm_launch(self: &Rc<Self>, backend: Backend) {
        self.inner.borrow_mut().pending_confirm = false;
        self.spawn_backend(backend);
    }

    fn handle_event(self: &Rc<Self>, ev: CastEvent) {
        match ev {
            CastEvent::PreflightDone { report, launch_after } => {
                let (phone_connected, phone_name, on_confirm) = {
                    let mut st = self.inner.borrow_mut();
                    st.checking = false;
                    st.prereqs = Some(report.clone());
                    (st.phone_connected, st.phone_name.clone(), st.on_confirm.clone())
                };
                self.emit_state();

                if !launch_after {
                    return;
                }
                match &report.availability {
                    Availability::Missing { distro } => {
                        self.emit_toast(&format!(
                            "GNOME Network Displays is not installed ({})",
                            distro.label()
                        ));
                        return;
                    }
                    Availability::SandboxBlocked { .. } => {
                        self.emit_toast("Flatpak sandbox needs permission to launch GNOME Network Displays");
                        return;
                    }
                    Availability::Available(backend) => {
                        if let Some(warning) = report.pre_launch_warning(phone_connected, phone_name.as_deref()) {
                            if let Some(cb) = on_confirm {
                                self.inner.borrow_mut().pending_confirm = true;
                                cb(warning, backend.clone());
                                return;
                            }
                        }
                        self.spawn_backend(backend.clone());
                    }
                }
            }
            CastEvent::LogLine { run_id, line } => {
                let Some(sig) = parse_gnd_line(&line) else { return };
                let changed = {
                    let mut st = self.inner.borrow_mut();
                    let Some(active) = st.active.as_mut().filter(|a| a.run_id == run_id) else {
                        return;
                    };
                    match sig {
                        LogSignal::Started => {
                            active.saw_startup_log = true;
                            if matches!(st.state, CastState::Starting(_)) {
                                st.state = CastState::Starting(
                                    "Choose a TV or display in GNOME Network Displays".into(),
                                );
                                true
                            } else {
                                false
                            }
                        }
                        LogSignal::State(next) => {
                            if let CastState::Error(ref msg) = next {
                                active.last_error = Some(msg.clone());
                            }
                            if st.state != next {
                                st.state = next;
                                true
                            } else {
                                false
                            }
                        }
                        LogSignal::Warning(msg) => {
                            active.last_error = Some(msg);
                            false
                        }
                    }
                };
                if changed {
                    self.emit_state();
                }
            }
            CastEvent::Exited { run_id, status } => {
                let mut toast_msg: Option<&'static str> = None;
                {
                    let mut st = self.inner.borrow_mut();
                    let matches_active = st.active.as_ref().is_some_and(|a| a.run_id == run_id);
                    if !matches_active {
                        return;
                    }
                    let active = st.active.take().expect("checked above");
                    let stopped = active.stop_requested.load(Ordering::SeqCst);
                    if stopped {
                        st.state = CastState::Idle;
                    } else if status.is_some_and(|s| s.success()) {
                        let quick_handoff = !active.saw_startup_log && active.started_at.elapsed() < Duration::from_secs(2);
                        st.state = CastState::Idle;
                        if quick_handoff {
                            toast_msg = Some("GNOME Network Displays was already open");
                        }
                    } else {
                        let msg = active.last_error.unwrap_or_else(|| match status.and_then(|s| s.code()) {
                            Some(code) => format!("GNOME Network Displays exited with code {code}"),
                            None => "GNOME Network Displays stopped unexpectedly".into(),
                        });
                        st.state = CastState::Error(msg);
                    }
                }
                if let Some(msg) = toast_msg {
                    self.emit_toast(&msg);
                }
                self.emit_state();
            }
        }
    }

    pub fn spawn_backend(self: &Rc<Self>, backend: Backend) {
        self.ensure_event_loop();
        let run_id = {
            let mut st = self.inner.borrow_mut();
            if st.active.is_some() {
                return;
            }
            let id = st.next_run_id;
            st.next_run_id += 1;
            st.state = CastState::Starting("Opening GNOME Network Displays…".into());
            id
        };
        self.emit_state();

        let mut cmd = build_launch_command(&backend);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);

        // SAFETY: only async-signal-safe `signal(2)` and Linux `prctl(PR_SET_PDEATHSIG)` run
        // between `fork` and `exec`. Spawned from the GTK main thread so PDEATHSIG fires only if
        // `smartconnect-gui` itself dies (preventing orphaned children on crash/SIGKILL).
        unsafe {
            cmd.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                libc::signal(libc::SIGTERM, libc::SIG_DFL);
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }

        match cmd.spawn() {
            Ok(mut child) => {
                let raw_pid = libc::pid_t::try_from(child.id()).ok();
                let pid_slot = Arc::new(Mutex::new(raw_pid));
                let stop_requested = Arc::new(AtomicBool::new(false));
                let stdout = child.stdout.take();
                let stderr = child.stderr.take();

                {
                    let mut st = self.inner.borrow_mut();
                    st.active = Some(ActiveProcess {
                        run_id,
                        backend,
                        pid: pid_slot.clone(),
                        stop_requested,
                        started_at: Instant::now(),
                        saw_startup_log: false,
                        last_error: None,
                    });
                }

                if let Some(out) = stdout {
                    spawn_pipe_reader(out, run_id, self.tx.clone());
                }
                if let Some(err) = stderr {
                    spawn_pipe_reader(err, run_id, self.tx.clone());
                }

                let tx = self.tx.clone();
                std::thread::Builder::new()
                    .name("smartconnect-cast-reap".into())
                    .spawn(move || {
                        let status = child.wait().ok();
                        *pid_slot.lock().unwrap() = None;
                        let _ = tx.send_blocking(CastEvent::Exited { run_id, status });
                    })
                    .expect("spawning cast reaper thread");
            }
            Err(e) => {
                self.inner.borrow_mut().state = CastState::Error(format!("Could not start GNOME Network Displays: {e}"));
                self.emit_state();
            }
        }
    }

    /// Stops an active cast session cleanly without blocking the UI thread.
    pub fn stop(&self) {
        let (pid_slot, backend) = {
            let mut st = self.inner.borrow_mut();
            let Some(active) = st.active.as_ref() else { return };
            active.stop_requested.store(true, Ordering::SeqCst);
            let info = (active.pid.clone(), active.backend.clone());
            st.state = CastState::Starting("Stopping GNOME Network Displays…".into());
            info
        };
        self.emit_state();

        send_term_to_process(&pid_slot);
        std::thread::Builder::new()
            .name("smartconnect-cast-stop".into())
            .spawn(move || {
                kill_flatpak_target_if_needed(&backend);
                for _ in 0..40 {
                    if pid_slot.lock().unwrap().is_none() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                send_kill_to_process(&pid_slot);
            })
            .ok();
    }

    /// Synchronous shutdown hook called when `smartconnect-gui` exits; ensures zero orphans.
    pub fn shutdown(&self) {
        let (pid_slot, backend) = {
            let mut st = self.inner.borrow_mut();
            let Some(active) = st.active.take() else { return };
            active.stop_requested.store(true, Ordering::SeqCst);
            st.state = CastState::Idle;
            (active.pid, active.backend)
        };

        send_term_to_process(&pid_slot);
        kill_flatpak_target_if_needed(&backend);
        for _ in 0..40 {
            if pid_slot.lock().unwrap().is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        send_kill_to_process(&pid_slot);
    }
}

fn build_launch_command(backend: &Backend) -> Command {
    match backend {
        Backend::Native(bin) => {
            let mut c = Command::new(bin);
            c.env("G_MESSAGES_DEBUG", "Gnd");
            c
        }
        Backend::HostFlatpak => {
            let mut c = Command::new("flatpak");
            c.args([
                "run",
                "--die-with-parent",
                "--env=G_MESSAGES_DEBUG=Gnd",
                FLATPAK_APP_ID,
            ]);
            c
        }
        Backend::SandboxHostNative(bin) => {
            let mut c = Command::new("flatpak-spawn");
            c.args(["--host", "--watch-bus", "--env=G_MESSAGES_DEBUG=Gnd"])
                .arg(bin);
            c
        }
        Backend::SandboxHostFlatpak => {
            let mut c = Command::new("flatpak-spawn");
            c.args([
                "--host",
                "--watch-bus",
                "flatpak",
                "run",
                "--die-with-parent",
                "--env=G_MESSAGES_DEBUG=Gnd",
                FLATPAK_APP_ID,
            ]);
            c
        }
    }
}

fn spawn_pipe_reader<R: std::io::Read + Send + 'static>(pipe: R, run_id: u64, tx: async_channel::Sender<CastEvent>) {
    std::thread::Builder::new()
        .name("smartconnect-cast-io".into())
        .spawn(move || {
            let mut reader = BufReader::new(pipe);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tx
                            .send_blocking(CastEvent::LogLine {
                                run_id,
                                line: line.trim_end().to_owned(),
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
        })
        .ok();
}

fn send_term_to_process(pid_slot: &Arc<Mutex<Option<libc::pid_t>>>) {
    if let Some(pid) = *pid_slot.lock().unwrap() {
        // SAFETY: `pid` is still unreaped (cleared only after `child.wait()`), and leads its own pgid.
        unsafe {
            libc::kill(-pid, libc::SIGTERM);
            libc::kill(pid, libc::SIGTERM);
        }
    }
}

fn send_kill_to_process(pid_slot: &Arc<Mutex<Option<libc::pid_t>>>) {
    if let Some(pid) = *pid_slot.lock().unwrap() {
        // SAFETY: bounded force kill on an unreaped child we spawned.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
            libc::kill(pid, libc::SIGKILL);
        }
    }
}

fn kill_flatpak_target_if_needed(backend: &Backend) {
    if !backend.is_flatpak_target() {
        return;
    }
    let _ = run_cmd("flatpak", &["kill", FLATPAK_APP_ID], backend.uses_sandbox_spawn());
}

// ── Display Tab Section UI ──────────────────────────────────────────────────

pub struct CastSection {
    toasts: adw::ToastOverlay,
    svc: Rc<CastService>,
    status_wrap: gtk::Box,
    status_dot: gtk::Box,
    status_lbl: gtk::Label,
    detail: gtk::Label,
    check_btn: gtk::Button,
    action_btn: gtk::Button,
    install_divider: gtk::Box,
    install_box: gtk::Box,
    install_title: gtk::Label,
    install_sub: gtk::Label,
    install_cmd_lbl: gtk::Label,
    install_copy_btn: gtk::Button,
    install_flatpak_row: gtk::Box,
    install_flatpak_copy: gtk::Button,
    advisory_divider: gtk::Box,
    advisory_box: gtk::Box,
    advisory_lbl: gtk::Label,
    install_cmd_text: RefCell<String>,
    flatpak_cmd_text: RefCell<String>,
}

impl CastSection {
    pub fn build(toasts: &adw::ToastOverlay, svc: Rc<CastService>) -> (Rc<Self>, gtk::Widget) {
        let tile = crate::components::icon_tile(ModernIcon::new(IconKind::Cast, 20).widget());

        let title = gtk::Label::builder()
            .label("Cast to TV (Miracast)")
            .xalign(0.0)
            .css_classes(["sc-row-label"])
            .build();
        let (status_wrap, status_dot, status_lbl) = status_indicator(ConnectionState::Disconnected);
        status_lbl.set_label("Off");

        let title_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(crate::tokens::SPACE_2)
            .valign(gtk::Align::Center)
            .build();
        title_row.append(&title);
        title_row.append(&status_wrap);

        let detail = gtk::Label::builder()
            .label("Send this PC's screen wirelessly via GNOME Network Displays")
            .xalign(0.0)
            .wrap(true)
            .selectable(true)
            .css_classes(["sc-row-helper"])
            .build();

        let text_col = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        text_col.append(&title_row);
        text_col.append(&detail);

        let (check_btn, _) = icon_button(IconKind::Refresh, 16, "Check Miracast & Wi-Fi readiness");
        let action_btn = row_action_button("Cast to TV", true);

        let btn_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(crate::tokens::SPACE_2)
            .valign(gtk::Align::Center)
            .build();
        btn_box.append(&check_btn);
        btn_box.append(&action_btn);

        let hero_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(crate::tokens::SPACE_4)
            .css_classes(["sc-row"])
            .build();
        hero_row.append(&tile);
        hero_row.append(&text_col);
        hero_row.append(&btn_box);

        // Missing-tool / sandbox-blocked install row (hidden until a check finds it missing).
        let install_divider = hairline();
        install_divider.set_visible(false);

        let install_icon = gtk::Image::from_icon_name("dialog-warning-symbolic");
        install_icon.set_valign(gtk::Align::Start);
        let install_title = gtk::Label::builder()
            .label("GNOME Network Displays is not installed")
            .xalign(0.0)
            .wrap(true)
            .css_classes(["sc-row-label"])
            .build();
        let install_sub = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .css_classes(["sc-row-helper"])
            .build();

        let install_cmd_lbl = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .selectable(true)
            .hexpand(true)
            .css_classes(["monospace", "caption"])
            .build();
        let install_copy_btn = secondary_button("Copy");
        install_copy_btn.set_height_request(crate::tokens::HEIGHT_BTN_SM);
        let cmd_row1 = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(crate::tokens::SPACE_2)
            .valign(gtk::Align::Center)
            .build();
        cmd_row1.append(&install_cmd_lbl);
        cmd_row1.append(&install_copy_btn);

        let flatpak_lbl = gtk::Label::builder()
            .label(INSTALL_FLATPAK)
            .xalign(0.0)
            .wrap(true)
            .selectable(true)
            .hexpand(true)
            .css_classes(["monospace", "caption"])
            .build();
        let install_flatpak_copy = secondary_button("Copy Flatpak");
        install_flatpak_copy.set_height_request(crate::tokens::HEIGHT_BTN_SM);
        let install_flatpak_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(crate::tokens::SPACE_2)
            .valign(gtk::Align::Center)
            .build();
        install_flatpak_row.append(&flatpak_lbl);
        install_flatpak_row.append(&install_flatpak_copy);

        let install_col = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(crate::tokens::SPACE_2)
            .hexpand(true)
            .build();
        install_col.append(&install_title);
        install_col.append(&install_sub);
        install_col.append(&cmd_row1);
        install_col.append(&install_flatpak_row);

        let install_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(crate::tokens::SPACE_3)
            .css_classes(["sc-row"])
            .visible(false)
            .build();
        install_box.append(&install_icon);
        install_box.append(&install_col);

        // Advisory row for Wi-Fi P2P concurrency / PipeWire / GStreamer notes (hidden until checked).
        let advisory_divider = hairline();
        advisory_divider.set_visible(false);
        let advisory_icon = gtk::Image::from_icon_name("dialog-information-symbolic");
        advisory_icon.set_valign(gtk::Align::Start);
        let advisory_lbl = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .selectable(true)
            .hexpand(true)
            .css_classes(["sc-row-helper"])
            .build();
        let advisory_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(crate::tokens::SPACE_3)
            .css_classes(["sc-row"])
            .visible(false)
            .build();
        advisory_box.append(&advisory_icon);
        advisory_box.append(&advisory_lbl);

        let surf = surface();
        surf.append(&hero_row);
        surf.append(&install_divider);
        surf.append(&install_box);
        surf.append(&advisory_divider);
        surf.append(&advisory_box);

        let sec = section(
            "Cast to TV",
            Some("Wirelessly mirror this PC's screen to a Miracast TV or wireless display (works even when your phone is disconnected)"),
            &surf,
        );

        let this = Rc::new(Self {
            toasts: toasts.clone(),
            svc,
            status_wrap,
            status_dot,
            status_lbl,
            detail,
            check_btn,
            action_btn,
            install_divider,
            install_box,
            install_title,
            install_sub,
            install_cmd_lbl,
            install_copy_btn,
            install_flatpak_row,
            install_flatpak_copy,
            advisory_divider,
            advisory_box,
            advisory_lbl,
            install_cmd_text: RefCell::new(INSTALL_FLATPAK.into()),
            flatpak_cmd_text: RefCell::new(INSTALL_FLATPAK.into()),
        });

        this.connect();
        this.refresh();
        (this, sec.upcast())
    }

    fn connect(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.action_btn.connect_clicked(move |_| {
            if let Some(s) = weak.upgrade() {
                s.svc.toggle();
            }
        });
        let weak = Rc::downgrade(self);
        self.check_btn.connect_clicked(move |_| {
            if let Some(s) = weak.upgrade() {
                s.svc.trigger_check(false);
            }
        });
        let weak = Rc::downgrade(self);
        self.install_copy_btn.connect_clicked(move |b| {
            if let Some(s) = weak.upgrade() {
                let text = s.install_cmd_text.borrow().clone();
                b.clipboard().set_text(&text);
                s.toasts.add_toast(adw::Toast::new("Copied command to clipboard"));
            }
        });
        let weak = Rc::downgrade(self);
        self.install_flatpak_copy.connect_clicked(move |b| {
            if let Some(s) = weak.upgrade() {
                let text = s.flatpak_cmd_text.borrow().clone();
                b.clipboard().set_text(&text);
                s.toasts.add_toast(adw::Toast::new("Copied Flatpak command to clipboard"));
            }
        });

        let weak_state = Rc::downgrade(self);
        let weak_toast = Rc::downgrade(self);
        let weak_confirm = Rc::downgrade(self);
        self.svc.attach_callbacks(
            move || {
                if let Some(s) = weak_state.upgrade() {
                    s.refresh();
                }
            },
            move |msg| {
                if let Some(s) = weak_toast.upgrade() {
                    s.toasts.add_toast(adw::Toast::new(msg));
                }
            },
            move |warning, backend| {
                if let Some(s) = weak_confirm.upgrade() {
                    s.present_warning_dialog(warning, backend);
                }
            },
        );
    }

    pub fn detach(&self) {
        self.svc.detach_callbacks();
    }

    fn present_warning_dialog(self: &Rc<Self>, warning: PreLaunchWarning, backend: Backend) {
        let prim = DialogPrimitive::new(DialogSize::Sm, &warning.title, None);
        let body = gtk::Label::builder()
            .label(&warning.body)
            .xalign(0.0)
            .wrap(true)
            .css_classes(["sc-row-helper"])
            .build();
        prim.body_box.append(&body);

        let cancel_btn = secondary_button("Cancel");
        let confirm_btn = if warning.destructive {
            destructive_button(&warning.confirm_label)
        } else {
            primary_button(&warning.confirm_label)
        };
        prim.footer_actions.append(&cancel_btn);
        prim.footer_actions.append(&confirm_btn);

        let handled = Rc::new(std::cell::Cell::new(false));
        let dlg_weak = prim.dialog.downgrade();
        let svc_c = self.svc.clone();
        let handled_c = handled.clone();
        cancel_btn.connect_clicked(move |_| {
            handled_c.set(true);
            svc_c.confirm_cancel();
            if let Some(d) = dlg_weak.upgrade() {
                d.close();
            }
        });

        let dlg_weak2 = prim.dialog.downgrade();
        let svc_ok = self.svc.clone();
        let handled_ok = handled.clone();
        confirm_btn.connect_clicked(move |_| {
            handled_ok.set(true);
            svc_ok.confirm_launch(backend.clone());
            if let Some(d) = dlg_weak2.upgrade() {
                d.close();
            }
        });

        let svc_close = self.svc.clone();
        prim.dialog.connect_closed(move |_| {
            if !handled.get() {
                svc_close.confirm_cancel();
            }
        });

        prim.dialog.present(Some(&self.toasts));
    }

    pub fn refresh(&self) {
        let checking = self.svc.checking();
        let state = self.svc.state();
        let prereqs = self.svc.prereqs();

        let (conn_state, pill_text, detail_text, is_error) = if checking {
            (
                ConnectionState::Connecting,
                "Checking…",
                "Checking GNOME Network Displays and Wi-Fi P2P readiness…".to_owned(),
                false,
            )
        } else {
            match &state {
                CastState::Idle => {
                    let default_desc = match prereqs.as_ref().map(|p| &p.availability) {
                        Some(Availability::Available(b)) => format!("Ready ({})", b.label()),
                        Some(Availability::Missing { distro }) => {
                            format!("GNOME Network Displays is missing on {}", distro.label())
                        }
                        Some(Availability::SandboxBlocked { .. }) => {
                            "Flatpak host launch permission is disabled".to_owned()
                        }
                        None => "Send this PC's screen wirelessly via GNOME Network Displays".to_owned(),
                    };
                    (ConnectionState::Disconnected, "Off", default_desc, false)
                }
                CastState::Starting(msg) => (ConnectionState::Connecting, "Starting", msg.clone(), false),
                CastState::Casting => (
                    ConnectionState::Connected,
                    "Casting",
                    format!(
                        "Casting PC screen via {}",
                        self.svc.active_backend_label().unwrap_or("GNOME Network Displays")
                    ),
                    false,
                ),
                CastState::Error(msg) => (ConnectionState::Error, "Error", msg.clone(), true),
            }
        };

        set_status_dot_state(&self.status_dot, conn_state);
        self.status_lbl.set_label(pill_text);
        self.status_wrap.set_visible(true);
        self.detail.set_label(&detail_text);
        if is_error {
            self.detail.add_css_class("sc-danger-text");
        } else {
            self.detail.remove_css_class("sc-danger-text");
        }

        let running = self.svc.is_running();
        self.check_btn.set_sensitive(!checking && !running);
        self.action_btn.set_sensitive(!checking);
        self.action_btn.remove_css_class("sc-btn-primary");
        self.action_btn.remove_css_class("sc-btn-danger");
        if running {
            self.action_btn.set_label("Stop");
            self.action_btn.add_css_class("sc-btn-danger");
        } else if checking {
            self.action_btn.set_label("Checking…");
            self.action_btn.add_css_class("sc-btn-primary");
        } else {
            self.action_btn.set_label("Cast to TV");
            self.action_btn.add_css_class("sc-btn-primary");
        }

        // Update missing-tool / sandbox-blocked install row.
        match prereqs.as_ref().map(|p| &p.availability) {
            Some(Availability::Missing { distro }) => {
                let cmd = distro.install_command();
                self.install_title.set_label(&format!(
                    "GNOME Network Displays is not installed ({})",
                    distro.label()
                ));
                self.install_sub.set_label(
                    "Install it with your package manager (or Flathub Flatpak) below, then click Check again.",
                );
                self.install_cmd_lbl.set_label(cmd);
                *self.install_cmd_text.borrow_mut() = cmd.to_owned();
                self.install_flatpak_row.set_visible(*distro != Distro::Other);
                self.install_divider.set_visible(true);
                self.install_box.set_visible(true);
            }
            Some(Availability::SandboxBlocked { distro }) => {
                self.install_title.set_label("Allow Smart Connect Flatpak to launch GNOME Network Displays");
                self.install_sub.set_label(&format!(
                    "Smart Connect is running in a Flatpak sandbox without `{SELF_FLATPAK_ID}` host-spawn permission. \
                     Grant permission once with the override below (and install GNOME Network Displays if missing):"
                ));
                self.install_cmd_lbl.set_label(FLATPAK_OVERRIDE_CMD);
                *self.install_cmd_text.borrow_mut() = FLATPAK_OVERRIDE_CMD.to_owned();
                self.install_flatpak_row.set_visible(true);
                let _ = distro;
                self.install_divider.set_visible(true);
                self.install_box.set_visible(true);
            }
            _ => {
                self.install_divider.set_visible(false);
                self.install_box.set_visible(false);
            }
        }

        // Update Wi-Fi P2P / prerequisite advisory row.
        let mut advisories = Vec::new();
        if let Some(rep) = prereqs.as_ref() {
            match &rep.p2p {
                P2pRisk::WillDropWifi { detail } => advisories.push(format!("Wi-Fi warning: {detail}")),
                P2pRisk::SingleChannelRisk { detail } => advisories.push(format!("Wi-Fi notice: {detail}")),
                P2pRisk::Unsupported { detail } => advisories.push(format!("Miracast unsupported: {detail}")),
                P2pRisk::Unknown { detail } => advisories.push(detail.clone()),
                P2pRisk::ConcurrentSafe { summary } => advisories.push(summary.clone()),
            }
            for note in &rep.notes {
                if !advisories.contains(note) {
                    advisories.push(note.clone());
                }
            }
        }
        let show_adv = !advisories.is_empty();
        if show_adv {
            self.advisory_lbl.set_label(&advisories.join("\n"));
        }
        self.advisory_divider.set_visible(show_adv);
        self.advisory_box.set_visible(show_adv);
    }
}

// ── Unit Tests ──────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_release_detects_distros_and_commands() {
        let fedora = "NAME=\"Fedora Linux\"\nID=fedora\nVERSION_ID=44\n";
        assert_eq!(parse_os_release(fedora), Distro::Fedora);
        assert_eq!(Distro::Fedora.install_command(), INSTALL_FEDORA);

        let arch = "NAME=\"EndeavourOS\"\nID=endeavouros\nID_LIKE=arch\n";
        assert_eq!(parse_os_release(arch), Distro::Arch);
        assert_eq!(Distro::Arch.install_command(), INSTALL_ARCH);

        let ubuntu = "NAME=\"Ubuntu\"\nID=ubuntu\nID_LIKE=\"debian\"\n";
        assert_eq!(parse_os_release(ubuntu), Distro::DebianUbuntu);
        assert_eq!(Distro::DebianUbuntu.install_command(), INSTALL_DEBIAN);

        let unknown = "NAME=\"NixOS\"\nID=nixos\n";
        assert_eq!(parse_os_release(unknown), Distro::Other);
        assert_eq!(Distro::Other.install_command(), INSTALL_FLATPAK);
    }

    #[test]
    fn iw_list_parses_no_p2p_host_output() {
        let sample = "\
Wiphy phy0
\twiphy index: 0
\tSupported interface modes:
\t\t * managed
\t\t * AP
\t\t * AP/VLAN
\t\t * monitor
\tvalid interface combinations:
\t\t * #{ managed } <= 2, #{ AP } <= 1,
\t\t   total <= 2, #channels <= 1
Wiphy phy1
\twiphy index: 1
\tSupported interface modes:
\t\t * IBSS
\t\t * managed
\t\t * AP
\tinterface combinations are not supported
";
        let phys = parse_iw_list(sample);
        assert_eq!(phys.len(), 2);
        assert_eq!(phys[0].index, Some(0));
        assert!(!phys[0].has_p2p());
        assert_eq!(phys[0].concurrency(), PhyConcurrency::NoP2p);
        assert_eq!(phys[1].index, Some(1));
        assert!(!phys[1].has_p2p());
        assert!(matches!(
            evaluate_p2p_risk(&phys, true, Some(false), None, &[]),
            P2pRisk::Unsupported { .. }
        ));
    }

    #[test]
    fn iw_list_classifies_exclusive_single_channel_and_multi_channel_p2p() {
        let exclusive = "\
Wiphy phy0
\twiphy index: 0
\tSupported interface modes:
\t\t * managed
\t\t * P2P-client
\t\t * P2P-GO
\t\t * P2P-device
\tvalid interface combinations:
\t\t * #{ managed, P2P-client, P2P-GO } <= 1, #{ P2P-device } <= 1,
\t\t   total <= 2, #channels <= 1
";
        let p_excl = parse_iw_list(exclusive);
        assert_eq!(p_excl[0].concurrency(), PhyConcurrency::Exclusive);
        let phone_wifi = WifiLinkInfo { iface: "wlan0".into(), phy_index: Some(0), is_wireless: true };
        assert!(matches!(
            evaluate_p2p_risk(&p_excl, true, Some(true), Some(&phone_wifi), &[phone_wifi.clone()]),
            P2pRisk::WillDropWifi { .. }
        ));

        let single_ch = "\
Wiphy phy0
\twiphy index: 0
\tSupported interface modes:
\t\t * managed
\t\t * P2P-client
\t\t * P2P-GO
\tvalid interface combinations:
\t\t * #{ managed } <= 1, #{ P2P-client, P2P-GO } <= 1, total <= 2, #channels <= 1
";
        let p_sc = parse_iw_list(single_ch);
        assert_eq!(p_sc[0].concurrency(), PhyConcurrency::SingleChannel);
        assert!(matches!(
            evaluate_p2p_risk(&p_sc, true, Some(true), Some(&phone_wifi), &[phone_wifi.clone()]),
            P2pRisk::SingleChannelRisk { .. }
        ));

        let multi_ch = "\
Wiphy phy0
\twiphy index: 0
\tSupported interface modes:
\t\t * managed
\t\t * P2P-client
\t\t * P2P-GO
\tvalid interface combinations:
\t\t * #{ managed } <= 1, #{ AP, P2P-client, P2P-GO } <= 1, total <= 2, #channels <= 2
";
        let p_mc = parse_iw_list(multi_ch);
        assert_eq!(p_mc[0].concurrency(), PhyConcurrency::MultiChannel);
        assert!(matches!(
            evaluate_p2p_risk(&p_mc, true, Some(true), Some(&phone_wifi.clone()), &[phone_wifi]),
            P2pRisk::ConcurrentSafe { .. }
        ));
    }

    #[test]
    fn wired_phone_link_or_second_radio_is_safe_even_with_exclusive_p2p() {
        let phys = parse_iw_list(
            "\
Wiphy phy0
\twiphy index: 0
\tSupported interface modes:
\t\t * managed
\t\t * P2P-client
\tvalid interface combinations:
\t\t * #{ managed } <= 1
",
        );
        let wired = WifiLinkInfo { iface: "eno1".into(), phy_index: None, is_wireless: false };
        assert!(matches!(
            evaluate_p2p_risk(&phys, true, Some(true), Some(&wired), &[]),
            P2pRisk::ConcurrentSafe { .. }
        ));

        let phys_dual = parse_iw_list(
            "\
Wiphy phy0
\twiphy index: 0
\tSupported interface modes:
\t\t * managed
Wiphy phy1
\twiphy index: 1
\tSupported interface modes:
\t\t * managed
\t\t * P2P-client
",
        );
        let phone_on_0 = WifiLinkInfo { iface: "wlp0".into(), phy_index: Some(0), is_wireless: true };
        assert!(matches!(
            evaluate_p2p_risk(&phys_dual, true, Some(true), Some(&phone_on_0), &[phone_on_0.clone()]),
            P2pRisk::ConcurrentSafe { .. }
        ));
    }

    #[test]
    fn parses_nmcli_escaped_colons() {
        let out = "wlp4s0f3u1:wifi:connected:My\\:SSID\n50\\:2F\\:BB:bt:disconnected:\n";
        let devs = parse_nmcli_devices(out);
        assert_eq!(devs.len(), 2);
        assert_eq!(devs[0].device, "wlp4s0f3u1");
        assert_eq!(devs[0].connection, "My:SSID");
        assert_eq!(devs[1].device, "50:2F:BB");
    }

    #[test]
    fn parses_gnd_debug_lines() {
        assert_eq!(
            parse_gnd_line("(gnome-network-displays:123): Gnd-DEBUG: GNOME Network Displays v0.99.0 started"),
            Some(LogSignal::Started)
        );
        assert_eq!(
            parse_gnd_line("Gnd-DEBUG: Got state change notification from streaming sink to state ND_SINK_STATE_WAIT_P2P"),
            Some(LogSignal::State(CastState::Starting("Connecting to receiver via Wi-Fi P2P…".into())))
        );
        assert_eq!(
            parse_gnd_line("Gnd-DEBUG: Got state change notification from streaming sink to state ND_SINK_STATE_STREAMING"),
            Some(LogSignal::State(CastState::Casting))
        );
        assert!(matches!(
            parse_gnd_line("Gnd-DEBUG: Got state change notification from streaming sink to state ND_SINK_STATE_ERROR"),
            Some(LogSignal::State(CastState::Error(_)))
        ));
    }

    #[test]
    fn stub_process_spawn_transitions_and_stops_without_orphans() {
        let dir = env::temp_dir().join(format!("smartconnect-cast-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stub = dir.join("fake-gnd");
        std::fs::write(
            &stub,
            "#!/bin/sh\n\
             echo 'Gnd-DEBUG: GNOME Network Displays v0.99.0 started'\n\
             echo 'Gnd-DEBUG: Got state change notification from streaming sink to state ND_SINK_STATE_STREAMING'\n\
             while :; do sleep 0.05; done\n",
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();

        let svc = CastService::new();
        let rx = svc.rx.borrow_mut().take().unwrap();
        // Manually spawn backend without GLib MainLoop, then drain channel synchronously in test.
        let mut cmd = build_launch_command(&Backend::Native(stub));
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
        let mut child = cmd.spawn().unwrap();
        let pid = child.id() as libc::pid_t;
        let pid_slot = Arc::new(Mutex::new(Some(pid)));
        let stop_req = Arc::new(AtomicBool::new(false));
        let stdout = child.stdout.take().unwrap();
        let tx = svc.tx.clone();
        spawn_pipe_reader(stdout, 1, tx.clone());
        let slot_reap = pid_slot.clone();
        let tx_reap = tx.clone();
        std::thread::spawn(move || {
            let status = child.wait().ok();
            *slot_reap.lock().unwrap() = None;
            let _ = tx_reap.send_blocking(CastEvent::Exited { run_id: 1, status });
        });
        svc.inner.borrow_mut().active = Some(ActiveProcess {
            run_id: 1,
            backend: Backend::Native(PathBuf::from("fake-gnd")),
            pid: pid_slot.clone(),
            stop_requested: stop_req,
            started_at: Instant::now(),
            saw_startup_log: false,
            last_error: None,
        });

        let mut saw_casting = false;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !saw_casting {
            if let Ok(ev) = rx.try_recv() {
                if let CastEvent::LogLine { line, .. } = &ev {
                    if matches!(parse_gnd_line(line), Some(LogSignal::State(CastState::Casting))) {
                        saw_casting = true;
                    }
                }
                svc.handle_event(ev);
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        assert!(saw_casting, "stub should report ND_SINK_STATE_STREAMING");
        assert_eq!(svc.state(), CastState::Casting);

        svc.shutdown();
        assert_eq!(svc.state(), CastState::Idle);
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        assert!(!alive, "child process must be reaped after shutdown()");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pre_launch_warning_covers_all_risks() {
        let base = |p2p: P2pRisk| PrereqReport {
            availability: Availability::Available(Backend::HostFlatpak),
            p2p,
            nm_running: Some(true),
            nm_has_p2p_device: Some(true),
            wayland: true,
            pipewire_ok: true,
            portal_ok: Some(true),
            missing_gst: Vec::new(),
            notes: Vec::new(),
        };

        let drop_rep = base(P2pRisk::WillDropWifi { detail: "single radio".into() });
        let w = drop_rep.pre_launch_warning(true, Some("Moto Edge")).unwrap();
        assert!(w.destructive);
        assert!(w.body.contains("Moto Edge"));

        let sc_rep = base(P2pRisk::SingleChannelRisk { detail: "one channel".into() });
        let w_sc = sc_rep.pre_launch_warning(true, Some("Moto Edge")).unwrap();
        assert!(!w_sc.destructive);
        assert!(w_sc.body.contains("Moto Edge"));
        assert!(sc_rep.pre_launch_warning(false, None).is_none());

        let unsup = base(P2pRisk::Unsupported { detail: "no p2p".into() });
        assert!(unsup.pre_launch_warning(false, None).is_some());

        let safe = base(P2pRisk::ConcurrentSafe { summary: "ok".into() });
        assert!(safe.pre_launch_warning(true, Some("Moto Edge")).is_none());

        let mut no_nm = base(P2pRisk::ConcurrentSafe { summary: "ok".into() });
        no_nm.nm_running = Some(false);
        assert!(no_nm.pre_launch_warning(false, None).is_some());

        let mut no_gst = base(P2pRisk::ConcurrentSafe { summary: "ok".into() });
        no_gst.missing_gst = vec!["pipewiresrc".into()];
        assert!(no_gst.pre_launch_warning(false, None).is_some());
    }
}
