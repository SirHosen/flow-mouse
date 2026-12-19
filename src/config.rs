use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
#[cfg(not(target_os = "linux"))]
use std::net::ToSocketAddrs;
use std::path::PathBuf;

pub const DEFAULT_PORT: u16 = 24800;
pub const DEFAULT_DISCOVERY_PORT: u16 = 24801;
pub const DEFAULT_SECRET: &str = "lanflow";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    pub const ALL: [Edge; 4] = [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom];

    pub fn opposite(self) -> Self {
        match self {
            Edge::Left => Edge::Right,
            Edge::Right => Edge::Left,
            Edge::Top => Edge::Bottom,
            Edge::Bottom => Edge::Top,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Edge::Left => "Left",
            Edge::Right => "Right",
            Edge::Top => "Top",
            Edge::Bottom => "Bottom",
        }
    }
}

impl fmt::Display for Edge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerConfig {
    pub id: u32,
    pub name: String,
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    pub edge: Edge,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_discovery_port")]
    pub discovery_port: u16,
    #[serde(default = "default_secret")]
    pub secret: String,
    #[serde(default = "default_true")]
    pub clipboard_sync: bool,
    #[serde(default = "default_clipboard_max_mb")]
    pub clipboard_max_mb: usize,
    #[serde(default = "default_sensitivity")]
    pub mouse_sensitivity: f64,
    #[serde(default)]
    pub split_keyboard: bool,
    #[serde(default)]
    pub peers: Vec<PeerConfig>,
}

fn default_port() -> u16 {
    DEFAULT_PORT
}

fn default_discovery_port() -> u16 {
    DEFAULT_DISCOVERY_PORT
}

fn default_secret() -> String {
    DEFAULT_SECRET.to_string()
}

fn default_true() -> bool {
    true
}

fn default_clipboard_max_mb() -> usize {
    12
}

fn default_sensitivity() -> f64 {
    1.0
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            discovery_port: DEFAULT_DISCOVERY_PORT,
            secret: DEFAULT_SECRET.to_string(),
            clipboard_sync: true,
            clipboard_max_mb: 12,
            mouse_sensitivity: 1.0,
            split_keyboard: false,
            peers: Vec::new(),
        }
    }
}

impl AppConfig {
    pub fn default_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("lan-flow")
            .join("config.toml")
    }

    pub fn load_from(path: &PathBuf) -> Self {
        match std::fs::read_to_string(path) {
            Ok(content) => toml::from_str(&content).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save_to(&self, path: &PathBuf) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let body = toml::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(path, body)
    }

    pub fn next_peer_id(&self) -> u32 {
        self.peers.iter().map(|p| p.id).max().unwrap_or(0) + 1
    }
}

pub fn local_hostname() -> String {
    hostname::get()
        .ok()
        .and_then(|s| s.into_string().ok())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown-host".to_string())
}

pub fn local_os_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "Windows"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else {
        std::env::consts::OS
    }
}

/// Priority score for picking the real Wi-Fi/Ethernet LAN IPv4 address over virtual adapters.
fn ipv4_priority(ip: Ipv4Addr) -> u8 {
    let o = ip.octets();
    if o[0] == 192 && o[1] == 168 {
        0 // Typical home/office Wi-Fi & Ethernet LAN
    } else if o[0] == 10 {
        1 // Corporate / home 10.x LAN
    } else if o[0] == 172 && (16..=31).contains(&o[1]) {
        // Docker/WSL/Hyper-V commonly use 172.17..=31.x.1; keep lower priority
        if o[3] == 1 {
            4
        } else {
            2
        }
    } else if o[0] == 100 && (64..=127).contains(&o[1]) {
        5 // Tailscale / CGNAT
    } else {
        3
    }
}

fn is_usable_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() && !ip.is_multicast()
}

#[cfg(target_os = "linux")]
fn os_list_ipv4s() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    unsafe {
        let mut ifaddrs: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut ifaddrs) != 0 || ifaddrs.is_null() {
            return out;
        }
        let mut cur = ifaddrs;
        while !cur.is_null() {
            let ifa = &*cur;
            let flags = ifa.ifa_flags as i32;
            let is_up = (flags & libc::IFF_UP) != 0;
            let is_loop = (flags & libc::IFF_LOOPBACK) != 0;
            if is_up && !is_loop && !ifa.ifa_addr.is_null() {
                let sa = &*ifa.ifa_addr;
                if sa.sa_family as i32 == libc::AF_INET {
                    let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                    if is_usable_ipv4(ip) {
                        out.push(ip);
                    }
                }
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(ifaddrs);
    }
    out
}

#[cfg(not(target_os = "linux"))]
fn os_list_ipv4s() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    let host = local_hostname();
    if let Ok(iter) = (host.as_str(), 0u16).to_socket_addrs() {
        for addr in iter {
            if let IpAddr::V4(ip) = addr.ip() {
                if is_usable_ipv4(ip) {
                    out.push(ip);
                }
            }
        }
    }
    out
}

/// Enumerate all active non-loopback local IPv4 addresses, ordered with real LAN adapters first.
pub fn list_local_ipv4s() -> Vec<Ipv4Addr> {
    let mut ips = os_list_ipv4s();

    // Also include the default outbound route IPv4 (handles setups where hostname doesn't map).
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        for target in ["192.168.1.1:80", "10.0.0.1:80", "1.1.1.1:80"] {
            if sock.connect(target).is_ok() {
                if let Ok(addr) = sock.local_addr() {
                    if let IpAddr::V4(ip) = addr.ip() {
                        if is_usable_ipv4(ip) {
                            ips.push(ip);
                        }
                    }
                }
            }
        }
    }

    ips.sort_by_key(|ip| (ipv4_priority(*ip), *ip));
    ips.dedup();
    ips
}

/// Return the best primary LAN IPv4 address (preferring 192.168.x.x / 10.x.x.x over virtual bridges).
pub fn detect_local_ipv4() -> Option<Ipv4Addr> {
    list_local_ipv4s().into_iter().next()
}

/// Return candidate LAN IPv4 addresses suitable for `/24` unicast subnet scanning.
/// Skips Tailscale/CGNAT (`100.64.0.0/10`) and skips `.1` virtual Docker/WSL bridges when a
/// real `192.168.x.x` or `10.x.x.x` subnet is present.
pub fn lan_scan_ipv4s() -> Vec<Ipv4Addr> {
    let all = list_local_ipv4s();
    let real: Vec<Ipv4Addr> = all
        .iter()
        .copied()
        .filter(|ip| ipv4_priority(*ip) <= 1)
        .collect();
    if !real.is_empty() {
        return real;
    }
    all.into_iter()
        .filter(|ip| ipv4_priority(*ip) <= 3)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_real_lan_over_docker_and_tailscale() {
        assert!(ipv4_priority(Ipv4Addr::new(192, 168, 100, 21)) < ipv4_priority(Ipv4Addr::new(172, 18, 0, 1)));
        assert!(ipv4_priority(Ipv4Addr::new(192, 168, 100, 21)) < ipv4_priority(Ipv4Addr::new(100, 104, 182, 35)));
        assert!(ipv4_priority(Ipv4Addr::new(10, 0, 0, 5)) < ipv4_priority(Ipv4Addr::new(172, 17, 0, 1)));
        assert!(!is_usable_ipv4(Ipv4Addr::new(127, 0, 0, 1)));
        assert!(!is_usable_ipv4(Ipv4Addr::new(169, 254, 10, 2)));
    }
}
