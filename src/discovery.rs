use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;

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
            Err(_) => {
                // Fallback to ephemeral port so outbound discovery still works even if port is busy.
                match UdpSocket::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))).await {
                    Ok(s) => s,
                    Err(_) => return,
                }
            }
        };
        let _ = socket.set_broadcast(true);
        let socket = Arc::new(socket);

        // Broadcast sender loop
        let tx_sock = socket.clone();
        let tx_id = instance_id.clone();
        let tx_host = hostname.clone();
        let tx_os = os.clone();
        let tx_port = listen_port.clone();
        tokio::spawn(async move {
            let bcast_addr = SocketAddr::from((Ipv4Addr::BROADCAST, discovery_port));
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
                if let Ok(payload) = bincode::serialize(&beacon) {
                    let _ = tx_sock.send_to(&payload, bcast_addr).await;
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
                map.retain(|_, p| now.duration_since(p.last_seen) < Duration::from_secs(10));
            }
        });

        // Receiver loop
        let mut buf = [0u8; 1024];
        loop {
            match socket.recv_from(&mut buf).await {
                Ok((n, src)) => {
                    if let Ok(beacon) = bincode::deserialize::<DiscoveryBeacon>(&buf[..n]) {
                        if beacon.magic != "LFLW" || beacon.instance_id == instance_id {
                            continue;
                        }
                        let mut map = discovered.lock().unwrap();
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
                    }
                }
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
        }
    });
}
