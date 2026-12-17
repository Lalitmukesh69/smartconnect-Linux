//! Wired USB network detection for Linux (`cdc_ncm`, `cdc_ether`, `rndis_host`).
//!
//! Keeps all Linux sysfs (`/sys/class/net/<iface>`) and procfs (`/proc/net/{route,arp}`)
//! inspection isolated here so the rest of the daemon stays transport- and OS-agnostic.

use std::collections::HashSet;
use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;

use tracing::debug;

/// Motorola Mobility USB Vendor ID (`0x22b8`) and Android Open Accessory (`0x18d1`).
pub const VID_MOTOROLA: u16 = 0x22b8;
pub const VID_GOOGLE: u16 = 0x18d1;

/// Subnet used by stock `com.motorola.mobiledesktop` `setNcmFunction` on USB NCM.
pub const MOTO_USB_PHONE_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 201, 161);
pub const MOTO_USB_PC_IP: Ipv4Addr = Ipv4Addr::new(192, 168, 201, 162);

const USB_NET_DRIVERS: &[&str] = &["cdc_ncm", "cdc_ether", "rndis_host", "cdc_mbim", "ipheth", "cdc_subset", "ax88179_178a", "r8152", "asix", "plusb"];
const MAX_SYSFS_DEPTH: usize = 6;

/// One active USB-attached network interface on this Linux host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbLink {
    pub iface: String,
    pub local_ip: Ipv4Addr,
    pub prefix_len: u8,
    pub gateway_ip: Option<Ipv4Addr>,
    pub neighbor_ip: Option<Ipv4Addr>,
    pub driver: Option<String>,
    pub vendor_id: Option<u16>,
    pub speed_mbps: Option<u32>,
    pub carrier: bool,
}

impl UsbLink {
    /// Whether `ip` falls within this USB link's configured subnet or equals a learned peer IP.
    pub fn contains_ip(&self, ip: IpAddr) -> bool {
        let IpAddr::V4(v4) = ip else { return false };
        if v4 == self.local_ip || self.gateway_ip == Some(v4) || self.neighbor_ip == Some(v4) {
            return true;
        }
        if self.prefix_len == 0 {
            return false;
        }
        let mask = u32::MAX.checked_shl(32 - u32::from(self.prefix_len.min(32))).unwrap_or(0);
        (u32::from(v4) & mask) == (u32::from(self.local_ip) & mask)
    }

    /// True if this looks like Motorola's dedicated NCM link or a Motorola USB vendor device.
    pub fn is_motorola_smartconnect(&self) -> bool {
        self.local_ip == MOTO_USB_PC_IP || self.vendor_id == Some(VID_MOTOROLA)
    }

    /// Ordered candidate phone IPs reachable over this USB link (`192.168.201.161`, gateway, ARP).
    pub fn candidate_phone_ips(&self) -> Vec<Ipv4Addr> {
        let mut out = Vec::new();
        let mut push_unique = |ip: Ipv4Addr| {
            if !ip.is_unspecified() && ip != self.local_ip && !out.contains(&ip) {
                out.push(ip);
            }
        };
        if self.local_ip == MOTO_USB_PC_IP {
            push_unique(MOTO_USB_PHONE_IP);
        }
        if let Some(gw) = self.gateway_ip {
            push_unique(gw);
        }
        if let Some(nb) = self.neighbor_ip {
            push_unique(nb);
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteEntry {
    pub iface: String,
    pub destination: Ipv4Addr,
    pub gateway: Ipv4Addr,
    pub flags: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArpEntry {
    pub ip: Ipv4Addr,
    pub flags: u32,
    pub hw_addr: String,
    pub iface: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsbSysInfo {
    pub driver: Option<String>,
    pub vendor_id: Option<u16>,
    pub speed_mbps: Option<u32>,
    pub carrier: bool,
}

/// Counts prefix bits in an IPv4 netmask.
pub fn ipv4_prefix_len(mask: Ipv4Addr) -> u8 {
    let bits = u32::from(mask);
    bits.leading_ones() as u8
}

const NM_DEVICES_DIR: &str = "/run/NetworkManager/devices";

/// Detects live USB-tethered/NCM IPv4 links using `if_addrs`, `/sys/class/net`, `/proc/net/{route,arp}`.
pub fn detect_usb_links() -> Vec<UsbLink> {
    let Ok(ifaces) = if_addrs::get_if_addrs() else {
        return Vec::new();
    };
    let routes = fs::read_to_string("/proc/net/route").map(|s| parse_proc_net_route(&s)).unwrap_or_default();
    let arps = fs::read_to_string("/proc/net/arp").map(|s| parse_proc_net_arp(&s)).unwrap_or_default();
    let iface_addrs: Vec<(String, Ipv4Addr, u8)> = ifaces
        .into_iter()
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(v4) if v4.ip.is_private() && !v4.ip.is_loopback() && !v4.ip.is_link_local() => {
                Some((i.name, v4.ip, ipv4_prefix_len(v4.netmask)))
            }
            _ => None,
        })
        .collect();
    build_usb_links_with_nm(&iface_addrs, Path::new("/sys/class/net"), Path::new(NM_DEVICES_DIR), &routes, &arps)
}

/// Pure testable assembly of [`UsbLink`] records from interfaces, sysfs, route table, and ARP cache.
pub fn build_usb_links(
    ifaces: &[(String, Ipv4Addr, u8)],
    sys_net_root: &Path,
    routes: &[RouteEntry],
    arps: &[ArpEntry],
) -> Vec<UsbLink> {
    let missing_nm = Path::new("/nonexistent");
    build_usb_links_with_nm(ifaces, sys_net_root, missing_nm, routes, arps)
}

/// Like [`build_usb_links`], also consulting NetworkManager's per-ifindex state files so the phone's
/// DHCP server IP is known before any ARP exchange takes place on the host.
pub fn build_usb_links_with_nm(
    ifaces: &[(String, Ipv4Addr, u8)],
    sys_net_root: &Path,
    nm_devices_root: &Path,
    routes: &[RouteEntry],
    arps: &[ArpEntry],
) -> Vec<UsbLink> {
    let mut links = Vec::new();
    let mut seen = HashSet::new();
    for &(ref iface, local_ip, prefix_len) in ifaces {
        if !seen.insert((iface.clone(), local_ip)) {
            continue;
        }
        let iface_dir = sys_net_root.join(iface);
        let Some(info) = classify_usb_iface_in(&iface_dir) else {
            continue;
        };
        let gateway_ip = gateway_for_iface(iface, routes);
        let neighbor_ip = arps
            .iter()
            .find(|a| a.iface == *iface && a.ip != local_ip && is_usable_arp(a))
            .map(|a| a.ip)
            .or_else(|| nm_dhcp_server_for_iface(&iface_dir, nm_devices_root, local_ip));
        links.push(UsbLink {
            iface: iface.clone(),
            local_ip,
            prefix_len,
            gateway_ip,
            neighbor_ip,
            driver: info.driver,
            vendor_id: info.vendor_id,
            speed_mbps: info.speed_mbps,
            carrier: info.carrier,
        });
    }
    links.sort_by(|a, b| rank_key(a).cmp(&rank_key(b)));
    debug!(count = links.len(), "usb: scanned host USB NICs");
    links
}

fn rank_key(link: &UsbLink) -> (bool, bool, bool, std::cmp::Reverse<u32>, &str) {
    (
        !link.carrier,
        link.local_ip != MOTO_USB_PC_IP,
        link.vendor_id != Some(VID_MOTOROLA),
        std::cmp::Reverse(link.speed_mbps.unwrap_or(0)),
        link.iface.as_str(),
    )
}

pub fn best_link(links: &[UsbLink]) -> Option<&UsbLink> {
    links.iter().min_by(|a, b| rank_key(a).cmp(&rank_key(b)))
}

pub fn find_link_for_ip(ip: IpAddr, links: &[UsbLink]) -> Option<&UsbLink> {
    let IpAddr::V4(v4) = ip else { return None };
    links.iter().find(|l| l.local_ip == v4 || l.gateway_ip == Some(v4) || l.neighbor_ip == Some(v4) || l.contains_ip(ip))
}

pub fn is_usb_ip(ip: IpAddr, links: &[UsbLink]) -> bool {
    find_link_for_ip(ip, links).is_some()
}

/// Checks whether `<sys_net_root>/<iface>` is a wired USB network interface (excluding USB Wi-Fi).
pub fn is_usb_net_iface_in(iface_dir: &Path) -> bool {
    classify_usb_iface_in(iface_dir).is_some()
}

/// Extracts driver, USB vendor ID, link speed, and carrier from a sysfs net directory.
pub fn classify_usb_iface_in(iface_dir: &Path) -> Option<UsbSysInfo> {
    if !iface_dir.exists() || iface_dir.join("wireless").exists() || iface_dir.join("phy80211").exists() {
        return None;
    }
    let dev_dir = iface_dir.join("device");
    if !dev_dir.exists() {
        return None;
    }
    let driver = read_driver(&dev_dir);
    let canon_dev = fs::canonicalize(&dev_dir).unwrap_or(dev_dir);
    let (is_usb, vendor_id, usb_speed) = inspect_usb_ancestors(&canon_dev);
    let driver_looks_usb = driver.as_deref().is_some_and(|d| USB_NET_DRIVERS.contains(&d));
    if !is_usb && !driver_looks_usb {
        return None;
    }
    let speed_mbps = usb_speed.or_else(|| read_positive_u32(&iface_dir.join("speed")));
    let carrier = read_carrier(iface_dir);
    Some(UsbSysInfo { driver, vendor_id, speed_mbps, carrier })
}

fn read_driver(dev_dir: &Path) -> Option<String> {
    if let Ok(target) = fs::read_link(dev_dir.join("driver")) {
        if let Some(name) = target.file_name().and_then(|s| s.to_str()) {
            return Some(name.to_owned());
        }
    }
    let uevent = fs::read_to_string(dev_dir.join("uevent")).ok()?;
    uevent.lines().find_map(|l| l.strip_prefix("DRIVER=")).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn inspect_usb_ancestors(start: &Path) -> (bool, Option<u16>, Option<u32>) {
    let mut is_usb = false;
    let mut vendor_id = None;
    let mut usb_speed = None;
    let mut cur = Some(start);
    for _ in 0..MAX_SYSFS_DEPTH {
        let Some(dir) = cur else { break };
        if let Ok(subsys) = fs::read_link(dir.join("subsystem")) {
            if subsys.file_name().and_then(|s| s.to_str()) == Some("usb") {
                is_usb = true;
            }
        }
        if let Ok(uevent) = fs::read_to_string(dir.join("uevent")) {
            if uevent.lines().any(|l| {
                matches!(l.trim(), "SUBSYSTEM=usb" | "DEVTYPE=usb_device" | "DEVTYPE=usb_interface")
            }) {
                is_usb = true;
            }
        }
        if vendor_id.is_none() {
            if let Ok(hex) = fs::read_to_string(dir.join("idVendor")) {
                if let Ok(vid) = u16::from_str_radix(hex.trim(), 16) {
                    vendor_id = Some(vid);
                    is_usb = true;
                    if usb_speed.is_none() {
                        usb_speed = read_positive_u32(&dir.join("speed"));
                    }
                }
            }
        }
        cur = dir.parent();
    }
    (is_usb, vendor_id, usb_speed)
}

fn read_positive_u32(path: &Path) -> Option<u32> {
    let raw = fs::read_to_string(path).ok()?;
    let n: i64 = raw.trim().parse().ok()?;
    (n > 0).then_some(n as u32)
}

fn read_carrier(iface_dir: &Path) -> bool {
    if let Ok(c) = fs::read_to_string(iface_dir.join("carrier")) {
        return c.trim() == "1";
    }
    fs::read_to_string(iface_dir.join("operstate"))
        .map(|s| matches!(s.trim(), "up" | "unknown"))
        .unwrap_or(false)
}

fn gateway_for_iface(iface: &str, routes: &[RouteEntry]) -> Option<Ipv4Addr> {
    const RTF_UP: u32 = 0x1;
    const RTF_GATEWAY: u32 = 0x2;
    let is_gw = |r: &&RouteEntry| {
        r.iface == iface && (r.flags & (RTF_UP | RTF_GATEWAY)) == (RTF_UP | RTF_GATEWAY) && !r.gateway.is_unspecified()
    };
    routes
        .iter()
        .find(|r| is_gw(r) && r.destination.is_unspecified())
        .or_else(|| routes.iter().find(|r| is_gw(r)))
        .map(|r| r.gateway)
}

fn is_usable_arp(a: &ArpEntry) -> bool {
    const ATF_COM: u32 = 0x2;
    (a.flags & ATF_COM) != 0 && !a.ip.is_unspecified() && a.hw_addr != "00:00:00:00:00:00"
}

/// Reads the DHCPv4 server identifier / next-server for `iface_dir` from NetworkManager's runtime
/// `/run/NetworkManager/devices/<ifindex>` state file so the phone's USB IP is available before ARP.
fn nm_dhcp_server_for_iface(iface_dir: &Path, nm_devices_root: &Path, local_ip: Ipv4Addr) -> Option<Ipv4Addr> {
    let ifindex = fs::read_to_string(iface_dir.join("ifindex")).ok()?;
    let ifindex: u32 = ifindex.trim().parse().ok()?;
    let state = fs::read_to_string(nm_devices_root.join(ifindex.to_string())).ok()?;
    parse_nm_dhcp_server(&state, local_ip)
}

fn parse_nm_dhcp_server(contents: &str, local_ip: Ipv4Addr) -> Option<Ipv4Addr> {
    for prefix in ["dhcp4.dhcp_server_identifier=", "dhcp4.next_server=", "next-server="] {
        for line in contents.lines() {
            if let Some(val) = line.trim().strip_prefix(prefix) {
                if let Ok(ip) = val.trim().parse::<Ipv4Addr>() {
                    if !ip.is_unspecified() && ip != local_ip {
                        return Some(ip);
                    }
                }
            }
        }
    }
    None
}

/// Parses Linux `/proc/net/route`.
pub fn parse_proc_net_route(contents: &str) -> Vec<RouteEntry> {
    let mut out = Vec::new();
    for line in contents.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        let (Some(dst), Some(gw), Ok(flags)) = (
            parse_proc_hex_ip(cols[1]),
            parse_proc_hex_ip(cols[2]),
            u32::from_str_radix(cols[3], 16),
        ) else {
            continue;
        };
        out.push(RouteEntry { iface: cols[0].to_owned(), destination: dst, gateway: gw, flags });
    }
    out
}

/// Parses Linux `/proc/net/arp`.
pub fn parse_proc_net_arp(contents: &str) -> Vec<ArpEntry> {
    let mut out = Vec::new();
    for line in contents.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 6 {
            continue;
        }
        let Ok(ip) = cols[0].parse::<Ipv4Addr>() else { continue };
        let Ok(flags) = u32::from_str_radix(cols[2].trim_start_matches("0x"), 16) else { continue };
        out.push(ArpEntry { ip, flags, hw_addr: cols[3].to_owned(), iface: cols[5].to_owned() });
    }
    out
}

fn parse_proc_hex_ip(hex: &str) -> Option<Ipv4Addr> {
    let raw = u32::from_str_radix(hex.trim(), 16).ok()?;
    Some(Ipv4Addr::from(raw.to_ne_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let p = std::env::temp_dir().join(format!("sc-usb-test-{tag}-{}-{n}", std::process::id()));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn classifies_usb_nic_and_rejects_usb_wifi() {
        let tmp = TempDir::new("sysfs");
        let sys_net = tmp.0.join("sys_class_net");
        let usb_dev = tmp.0.join("devices/usb1/1-2");
        let usb_if = usb_dev.join("1-2:1.0");
        fs::create_dir_all(&usb_if).unwrap();
        fs::write(usb_dev.join("idVendor"), "22b8\n").unwrap();
        fs::write(usb_dev.join("speed"), "480\n").unwrap();
        fs::write(usb_if.join("uevent"), "DEVTYPE=usb_interface\nDRIVER=cdc_ncm\n").unwrap();

        let ncm_net = sys_net.join("enp4s0f3u2");
        fs::create_dir_all(&ncm_net).unwrap();
        std::os::unix::fs::symlink(&usb_if, ncm_net.join("device")).unwrap();
        fs::write(ncm_net.join("carrier"), "1\n").unwrap();

        // Usb Wi-Fi dongle has a `wireless` directory and must not match.
        let wifi_net = sys_net.join("wlx001122");
        fs::create_dir_all(wifi_net.join("wireless")).unwrap();
        std::os::unix::fs::symlink(&usb_if, wifi_net.join("device")).unwrap();

        // PCI ethernet without USB ancestors must not match.
        let eth_dev = tmp.0.join("devices/pci0/0000:02:00.0");
        fs::create_dir_all(&eth_dev).unwrap();
        fs::write(eth_dev.join("uevent"), "DRIVER=r8169\n").unwrap();
        let eth_net = sys_net.join("eth0");
        fs::create_dir_all(&eth_net).unwrap();
        std::os::unix::fs::symlink(&eth_dev, eth_net.join("device")).unwrap();

        let routes = parse_proc_net_route(
            "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\n\
             enp4s0f3u2\t00000000\tD206EF0A\t0003\t0\t0\t100\t00000000\n",
        );
        let arps = parse_proc_net_arp(
            "IP address       HW type     Flags       HW address            Mask     Device\n\
             10.239.6.210     0x1         0x2         aa:bb:cc:dd:ee:ff     *        enp4s0f3u2\n",
        );
        let ifaces = vec![
            ("enp4s0f3u2".into(), Ipv4Addr::new(10, 239, 6, 59), 24),
            ("wlx001122".into(), Ipv4Addr::new(192, 168, 1, 50), 24),
            ("eth0".into(), Ipv4Addr::new(192, 168, 1, 20), 24),
        ];
        let links = build_usb_links(&ifaces, &sys_net, &routes, &arps);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].iface, "enp4s0f3u2");
        assert_eq!(links[0].driver.as_deref(), Some("cdc_ncm"));
        assert_eq!(links[0].vendor_id, Some(VID_MOTOROLA));
        assert_eq!(links[0].speed_mbps, Some(480));
        assert_eq!(links[0].gateway_ip, Some(Ipv4Addr::new(10, 239, 6, 210)));
        assert_eq!(links[0].neighbor_ip, Some(Ipv4Addr::new(10, 239, 6, 210)));
        assert!(links[0].carrier);
        assert!(is_usb_ip(IpAddr::V4(Ipv4Addr::new(10, 239, 6, 210)), &links));
        assert!(!is_usb_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)), &links));
    }

    #[test]
    fn moto_ncm_subnet_puts_phone_161_first_in_candidates() {
        let link = UsbLink {
            iface: "usb0".into(),
            local_ip: MOTO_USB_PC_IP,
            prefix_len: 24,
            gateway_ip: None,
            neighbor_ip: Some(Ipv4Addr::new(192, 168, 201, 161)),
            driver: Some("cdc_ncm".into()),
            vendor_id: Some(VID_MOTOROLA),
            speed_mbps: Some(5000),
            carrier: true,
        };
        assert_eq!(link.candidate_phone_ips(), vec![MOTO_USB_PHONE_IP]);
        assert!(link.contains_ip(IpAddr::V4(MOTO_USB_PHONE_IP)));
        assert!(link.is_motorola_smartconnect());
    }

    #[test]
    fn reads_nm_dhcp_server_identifier_when_arp_absent() {
        let tmp = TempDir::new("nm");
        let sys_net = tmp.0.join("sys_class_net");
        let nm_dir = tmp.0.join("nm_devices");
        let usb_dev = tmp.0.join("devices/usb1/1-2");
        let usb_if = usb_dev.join("1-2:1.0");
        fs::create_dir_all(&usb_if).unwrap();
        fs::create_dir_all(&nm_dir).unwrap();
        fs::write(usb_dev.join("idVendor"), "22b8\n").unwrap();
        fs::write(usb_dev.join("speed"), "480\n").unwrap();
        fs::write(usb_if.join("uevent"), "DEVTYPE=usb_interface\nDRIVER=rndis_host\n").unwrap();

        let iface_dir = sys_net.join("enp4s0f3u2");
        fs::create_dir_all(&iface_dir).unwrap();
        std::os::unix::fs::symlink(&usb_if, iface_dir.join("device")).unwrap();
        fs::write(iface_dir.join("operstate"), "unknown\n").unwrap();
        fs::write(iface_dir.join("carrier"), "1\n").unwrap();
        fs::write(iface_dir.join("ifindex"), "7\n").unwrap();
        fs::write(
            nm_dir.join("7"),
            "[device]\nnext-server=192.168.201.38\n[dhcp4]\ndhcp4.dhcp_server_identifier=192.168.201.38\n",
        )
        .unwrap();

        let ifaces = vec![("enp4s0f3u2".into(), Ipv4Addr::new(192, 168, 201, 219), 24)];
        let links = build_usb_links_with_nm(&ifaces, &sys_net, &nm_dir, &[], &[]);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].neighbor_ip, Some(Ipv4Addr::new(192, 168, 201, 38)));
        assert_eq!(links[0].candidate_phone_ips(), vec![Ipv4Addr::new(192, 168, 201, 38)]);
    }
}
