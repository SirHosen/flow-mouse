use crate::config::detect_local_ipv4;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;

const MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(239, 255, 76, 70);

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

pub fn spawn_discovery(
    instance_id: String,
    hostname: String,
    os: String,
    listen_port: Arc<Mutex<u16>>,
    discovery_port: u16,
    discovered: Arc<Mutex<HashMap<String, DiscoveredPeer>>>,
) {
    tokio::spawn(async move {
        let bind_addr = SocketAddr::from((Ipv4Addr::UNSPECIFIED, discovery_port));
        let socket = match UdpSocket::bind(bind_addr).await {
            Ok(s) => s,
            Err(_) => match UdpSocket::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))).await {
                Ok(s) => s,
                Err(_) => return,
            },
        };
        let _ = socket.set_broadcast(true);
        let _ = socket.set_multicast_loop_v4(false);
        let _ = socket.set_multicast_ttl_v4(2);

        // Join local-scope multicast on both detected LAN interface and default interface.
        if let Some(local_ip) = detect_local_ipv4() {
            let _ = socket.join_multicast_v4(MULTICAST_ADDR, local_ip);
        }
        let _ = socket.join_multicast_v4(MULTICAST_ADDR, Ipv4Addr::UNSPECIFIED);

        let socket = Arc::new(socket);

        // Broadcast + multicast sender loop (binds outbound to the active LAN IPv4 interface
        // when possible so Windows/Linux with Docker/WSL/Tailscale still emit on Wi-Fi/LAN).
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

                // Send via main socket (multicast + global broadcast)
                let _ = tx_sock.send_to(&payload, mcast_dest).await;
                let _ = tx_sock.send_to(&payload, global_bcast).await;

                // Also send via an interface-pinned socket on the real LAN IPv4 so
                // multi-homed machines (Docker/Tailscale/WSL2) always transmit on Wi-Fi/LAN!
                if let Some(local_ip) = detect_local_ipv4() {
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

        // Stale peer pruner
        let prune_map = discovered.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(3));
            loop {
                interval.tick().await;
                let now = Instant::now();
                let mut map = prune_map.lock().unwrap();
                map.retain(|_, p| now.duration_since(p.last_seen) < Duration::from_secs(12));
            }
        });

        // Receiver loop — replies immediately to newly discovered peers for sub-second discovery!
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
                            let existed = map.contains_key(&beacon.instance_id);
                            map.insert(
                                beacon.instance_id.clone(),
                                DiscoveredPeer {
                                    instance_id: beacon.instance_id,
                                    hostname: beacon.hostname,
                                    ip: src.ip(),
                                    port: beacon.port,
                                    os: beacon.os,
                                    last_seen: Instant::now(),
                                },
                            );
                            !existed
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
                                let target = SocketAddr::new(src.ip(), discovery_port);
                                let _ = socket.send_to(&payload, target).await;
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
