use crate::config::{lan_scan_ipv4s, list_local_ipv4s};
use crate::protocol::client_probe;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::{mpsc, Semaphore};

const MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(239, 255, 76, 70);
const PEER_TTL: Duration = Duration::from_secs(20);
const TCP_SCAN_TIMEOUT: Duration = Duration::from_millis(450);
const PROBE_TIMEOUT: Duration = Duration::from_millis(800);
const TCP_SCAN_CONCURRENCY: usize = 64;

#[derive(Debug, Clone)]
pub struct DiscoveredPeer {
    #[allow(dead_code)]
    pub instance_id: String,
    pub hostname: String,
    pub ip: IpAddr,
    pub port: u16,
    pub os: String,
    pub last_seen: Instant,
}

#[derive(Debug, Clone)]
pub struct DiscoveryStatus {
    pub scanning: bool,
    pub subnets: Vec<String>,
    pub last_scan_done: Option<Instant>,
    pub last_scan_found: usize,
    pub bind_warning: Option<String>,
}

impl Default for DiscoveryStatus {
    fn default() -> Self {
        Self {
            scanning: false,
            subnets: Vec::new(),
            last_scan_done: None,
            last_scan_found: 0,
            bind_warning: None,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct DiscoveryBeacon {
    magic: String,
    instance_id: String,
    hostname: String,
    os: String,
    port: u16,
}

fn subnet_broadcast(ip: Ipv4Addr) -> Ipv4Addr {
    let o = ip.octets();
    Ipv4Addr::new(o[0], o[1], o[2], 255)
}

fn subnet_label(ip: Ipv4Addr) -> String {
    let o = ip.octets();
    format!("{}.{}.{}.0/24", o[0], o[1], o[2])
}

/// Insert/refresh a real discovered peer (removing any temporary TCP fallback entry for the same IP).
fn upsert_real_peer(
    map: &mut HashMap<String, DiscoveredPeer>,
    instance_id: String,
    hostname: String,
    ip: IpAddr,
    port: u16,
    os: String,
) -> bool {
    let fallback_key = format!("tcp-{ip}");
    map.remove(&fallback_key);
    let existed = map.contains_key(&instance_id);
    map.insert(
        instance_id.clone(),
        DiscoveredPeer {
            instance_id,
            hostname,
            ip,
            port,
            os,
            last_seen: Instant::now(),
        },
    );
    !existed
}

/// Insert a fallback entry when TCP `listen_port` is open on a host running an older build
/// that doesn't answer `LFPB` probes yet (skipped if a real beacon already exists for that IP).
fn upsert_tcp_fallback(map: &mut HashMap<String, DiscoveredPeer>, ip: IpAddr, port: u16) {
    if map.values().any(|p| p.ip == ip && !p.instance_id.starts_with("tcp-")) {
        return;
    }
    let key = format!("tcp-{ip}");
    map.insert(
        key.clone(),
        DiscoveredPeer {
            instance_id: key,
            hostname: format!("LAN Flow ({ip})"),
            ip,
            port,
            os: "LAN".to_string(),
            last_seen: Instant::now(),
        },
    );
}

pub fn spawn_discovery(
    instance_id: String,
    hostname: String,
    os: String,
    listen_port: Arc<Mutex<u16>>,
    discovery_port: u16,
    discovered: Arc<Mutex<HashMap<String, DiscoveredPeer>>>,
    status: Arc<Mutex<DiscoveryStatus>>,
    mut scan_now_rx: mpsc::UnboundedReceiver<()>,
) {
    tokio::spawn(async move {
        let bind_addr = SocketAddr::from((Ipv4Addr::UNSPECIFIED, discovery_port));
        let (socket, bind_warning) = match UdpSocket::bind(bind_addr).await {
            Ok(s) => (s, None),
            Err(e) => {
                let warn = format!(
                    "UDP discovery port {discovery_port} busy ({e}) — using active TCP scan"
                );
                match UdpSocket::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))).await {
                    Ok(s) => (s, Some(warn)),
                    Err(_) => {
                        status.lock().unwrap().bind_warning = Some(warn);
                        return;
                    }
                }
            }
        };
        let _ = socket.set_broadcast(true);
        let _ = socket.set_multicast_loop_v4(false);
        let _ = socket.set_multicast_ttl_v4(2);

        // Join multicast group on every local IPv4 adapter + wildcard.
        for ip in list_local_ipv4s() {
            let _ = socket.join_multicast_v4(MULTICAST_ADDR, ip);
        }
        let _ = socket.join_multicast_v4(MULTICAST_ADDR, Ipv4Addr::UNSPECIFIED);

        {
            let mut st = status.lock().unwrap();
            st.bind_warning = bind_warning;
            let mut subs: Vec<String> = lan_scan_ipv4s().into_iter().map(subnet_label).collect();
            subs.dedup();
            st.subnets = subs;
        }

        let socket = Arc::new(socket);

        // 1. Periodic UDP broadcast + multicast beacon on EVERY local LAN IPv4 adapter.
        let tx_sock = socket.clone();
        let tx_id = instance_id.clone();
        let tx_host = hostname.clone();
        let tx_os = os.clone();
        let tx_port = listen_port.clone();
        tokio::spawn(async move {
            let global_bcast = SocketAddr::from((Ipv4Addr::BROADCAST, discovery_port));
            let mcast_dest = SocketAddr::from((MULTICAST_ADDR, discovery_port));
            let mut interval = tokio::time::interval(Duration::from_secs(2));
            loop {
                interval.tick().await;
                let port = *tx_port.lock().unwrap();
                let beacon = DiscoveryBeacon {
                    magic: "LFLW".to_string(),
                    instance_id: tx_id.clone(),
                    hostname: tx_host.clone(),
                    os: tx_os.clone(),
                    port,
                };
                let Ok(payload) = bincode::serialize(&beacon) else {
                    continue;
                };

                let _ = tx_sock.send_to(&payload, mcast_dest).await;
                let _ = tx_sock.send_to(&payload, global_bcast).await;

                for local_ip in lan_scan_ipv4s() {
                    let sub_bcast = SocketAddr::from((subnet_broadcast(local_ip), discovery_port));
                    let _ = tx_sock.send_to(&payload, sub_bcast).await;
                    if let Ok(lan_sock) = UdpSocket::bind(SocketAddr::from((local_ip, 0))).await {
                        let _ = lan_sock.set_broadcast(true);
                        let _ = lan_sock.send_to(&payload, sub_bcast).await;
                        let _ = lan_sock.send_to(&payload, global_bcast).await;
                        let _ = lan_sock.send_to(&payload, mcast_dest).await;
                    }
                }
            }
        });

        // 2. Stale peer pruner
        let prune_map = discovered.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(4));
            loop {
                interval.tick().await;
                let now = Instant::now();
                let mut map = prune_map.lock().unwrap();
                map.retain(|_, p| now.duration_since(p.last_seen) < PEER_TTL);
            }
        });

        // 3. Active unicast `/24` subnet scanner (TCP `listen_port` probe + unicast UDP beacon).
        //    Runs immediately at startup, every 12s while searching, and on-demand via Scan button.
        let scan_sock = socket.clone();
        let scan_id = instance_id.clone();
        let scan_host = hostname.clone();
        let scan_os = os.clone();
        let scan_port = listen_port.clone();
        let scan_map = discovered.clone();
        let scan_status = status.clone();
        tokio::spawn(async move {
            let mut auto_tick = tokio::time::interval(Duration::from_secs(12));
            loop {
                tokio::select! {
                    _ = auto_tick.tick() => {}
                    res = scan_now_rx.recv() => {
                        if res.is_none() {
                            break;
                        }
                    }
                }

                let local_all: HashSet<Ipv4Addr> = list_local_ipv4s().into_iter().collect();
                let scan_ips = lan_scan_ipv4s();
                let mut prefixes: Vec<[u8; 3]> = scan_ips
                    .iter()
                    .map(|ip| {
                        let o = ip.octets();
                        [o[0], o[1], o[2]]
                    })
                    .collect();
                prefixes.sort();
                prefixes.dedup();

                let subnet_labels: Vec<String> = prefixes
                    .iter()
                    .map(|p| format!("{}.{}.{}.0/24", p[0], p[1], p[2]))
                    .collect();

                {
                    let mut st = scan_status.lock().unwrap();
                    st.scanning = true;
                    st.subnets = subnet_labels;
                }

                let port = *scan_port.lock().unwrap();
                let beacon_payload = bincode::serialize(&DiscoveryBeacon {
                    magic: "LFLW".to_string(),
                    instance_id: scan_id.clone(),
                    hostname: scan_host.clone(),
                    os: scan_os.clone(),
                    port,
                })
                .ok();

                let sem = Arc::new(Semaphore::new(TCP_SCAN_CONCURRENCY));
                let mut tasks = Vec::new();

                for p in prefixes {
                    for host in 1u8..=254u8 {
                        let target_ip = Ipv4Addr::new(p[0], p[1], p[2], host);
                        if local_all.contains(&target_ip) {
                            continue;
                        }

                        // Send unicast UDP beacon too so routers blocking broadcast still pass it.
                        if let Some(ref payload) = beacon_payload {
                            let udp_target = SocketAddr::from((target_ip, discovery_port));
                            let _ = scan_sock.send_to(payload, udp_target).await;
                        }

                        let permit = match sem.clone().acquire_owned().await {
                            Ok(permit) => permit,
                            Err(_) => break,
                        };
                        let map_c = scan_map.clone();
                        let self_id = scan_id.clone();
                        tasks.push(tokio::spawn(async move {
                            let _permit = permit;
                            let addr = SocketAddr::from((target_ip, port));
                            let Ok(Ok(stream)) =
                                tokio::time::timeout(TCP_SCAN_TIMEOUT, TcpStream::connect(addr))
                                    .await
                            else {
                                return;
                            };
                            let _ = stream.set_nodelay(true);
                            match tokio::time::timeout(PROBE_TIMEOUT, client_probe(stream)).await {
                                Ok(Ok(info)) => {
                                    if info.instance_id == self_id {
                                        return;
                                    }
                                    let mut map = map_c.lock().unwrap();
                                    upsert_real_peer(
                                        &mut map,
                                        info.instance_id,
                                        info.hostname,
                                        IpAddr::V4(target_ip),
                                        info.listen_port,
                                        info.os,
                                    );
                                }
                                _ => {
                                    // TCP port is open (likely older LAN Flow build without LFPB probe).
                                    let mut map = map_c.lock().unwrap();
                                    upsert_tcp_fallback(&mut map, IpAddr::V4(target_ip), port);
                                }
                            }
                        }));
                    }
                }

                for t in tasks {
                    let _ = t.await;
                }

                let found = scan_map.lock().unwrap().len();
                let mut st = scan_status.lock().unwrap();
                st.scanning = false;
                st.last_scan_done = Some(Instant::now());
                st.last_scan_found = found;
            }
        });

        // 4. UDP Receiver loop — replies immediately to both `src` and `(src.ip(), discovery_port)`.
        let mut buf = [0u8; 1024];
        loop {
            match socket.recv_from(&mut buf).await {
                Ok((n, src)) => {
                    if let Ok(beacon) = bincode::deserialize::<DiscoveryBeacon>(&buf[..n]) {
                        if beacon.magic != "LFLW" || beacon.instance_id == instance_id {
                            continue;
                        }
                        let is_new = {
                            let mut map = discovered.lock().unwrap();
                            upsert_real_peer(
                                &mut map,
                                beacon.instance_id,
                                beacon.hostname,
                                src.ip(),
                                beacon.port,
                                beacon.os,
                            )
                        };
                        if is_new {
                            let reply = DiscoveryBeacon {
                                magic: "LFLW".to_string(),
                                instance_id: instance_id.clone(),
                                hostname: hostname.clone(),
                                os: os.clone(),
                                port: *listen_port.lock().unwrap(),
                            };
                            if let Ok(payload) = bincode::serialize(&reply) {
                                let _ = socket.send_to(&payload, src).await;
                                if src.port() != discovery_port {
                                    let std_target = SocketAddr::new(src.ip(), discovery_port);
                                    let _ = socket.send_to(&payload, std_target).await;
                                }
                            }
                        }
                    }
                }
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_peer_replaces_tcp_fallback_without_duplicates() {
        let mut map = HashMap::new();
        let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 100, 64));

        upsert_tcp_fallback(&mut map, ip, 24800);
        assert_eq!(map.len(), 1);
        assert!(map.contains_key("tcp-192.168.100.64"));

        let is_new = upsert_real_peer(
            &mut map,
            "win-abc".into(),
            "DESKTOP-WIN".into(),
            ip,
            24800,
            "Windows".into(),
        );
        assert!(is_new);
        assert_eq!(map.len(), 1);
        assert!(!map.contains_key("tcp-192.168.100.64"));
        assert_eq!(map["win-abc"].hostname, "DESKTOP-WIN");

        // Fallback must never overwrite an existing real peer.
        upsert_tcp_fallback(&mut map, ip, 24800);
        assert_eq!(map.len(), 1);
        assert!(map.contains_key("win-abc"));
    }
}
