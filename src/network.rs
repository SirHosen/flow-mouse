use crate::config::PeerConfig;
use crate::protocol::{
    client_handshake, server_handshake, server_reply_probe, EncryptedReader, EncryptedWriter,
    PeerInfo, StreamKind, WireMessage, PROBE_MAGIC,
};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct ConnectedPeerInfo {
    pub instance_id: String,
    pub hostname: String,
    pub os: String,
    pub remote_ip: IpAddr,
    #[allow(dead_code)]
    pub listen_port: u16,
    pub rtt_ms: Option<f32>,
    pub has_clipboard_stream: bool,
}

#[derive(Debug)]
pub enum NetEvent {
    PeerConnected(ConnectedPeerInfo),
    PeerDisconnected {
        instance_id: String,
        hostname: String,
        reason: String,
    },
    PeerRttUpdated,
    PeerDialStatus {
        peer_id: u32,
        error: Option<String>,
    },
    ListenStatus(Option<String>),
    Message {
        instance_id: String,
        msg: WireMessage,
    },
    Log(String),
}

struct PeerSession {
    info: ConnectedPeerInfo,
    input_tx: mpsc::UnboundedSender<WireMessage>,
    clip_tx: Option<mpsc::UnboundedSender<WireMessage>>,
}

#[derive(Clone)]
pub struct NetworkManager {
    local_info: Arc<Mutex<PeerInfo>>,
    secret: Arc<Mutex<String>>,
    sessions: Arc<Mutex<HashMap<String, PeerSession>>>,
    peers_cfg: Arc<Mutex<Vec<PeerConfig>>>,
    event_tx: mpsc::UnboundedSender<NetEvent>,
    rebind_tx: mpsc::UnboundedSender<u16>,
    dial_now_tx: mpsc::UnboundedSender<()>,
}

impl NetworkManager {
    pub fn spawn(
        local_info: PeerInfo,
        secret: String,
        initial_peers: Vec<PeerConfig>,
    ) -> (Self, mpsc::UnboundedReceiver<NetEvent>) {
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (rebind_tx, rebind_rx) = mpsc::unbounded_channel();
        let (dial_now_tx, dial_now_rx) = mpsc::unbounded_channel();

        let mgr = Self {
            local_info: Arc::new(Mutex::new(local_info.clone())),
            secret: Arc::new(Mutex::new(secret)),
            sessions: Arc::new(Mutex::new(HashMap::new())),
            peers_cfg: Arc::new(Mutex::new(initial_peers)),
            event_tx,
            rebind_tx,
            dial_now_tx,
        };

        mgr.spawn_listener(local_info.listen_port, rebind_rx);
        mgr.spawn_dialer(dial_now_rx);

        (mgr, event_rx)
    }

    pub fn dial_now(&self) {
        let _ = self.dial_now_tx.send(());
    }

    pub fn update_settings(&self, port: u16, secret: String) {
        let old_port = {
            let mut info = self.local_info.lock().unwrap();
            let old = info.listen_port;
            info.listen_port = port;
            old
        };
        *self.secret.lock().unwrap() = secret;
        if old_port != port {
            let _ = self.rebind_tx.send(port);
        }
    }

    pub fn update_peers(&self, peers: Vec<PeerConfig>) {
        *self.peers_cfg.lock().unwrap() = peers;
    }

    pub fn send_input(&self, instance_id: &str, msg: WireMessage) -> bool {
        let sessions = self.sessions.lock().unwrap();
        if let Some(s) = sessions.get(instance_id) {
            s.input_tx.send(msg).is_ok()
        } else {
            false
        }
    }

    pub fn broadcast_clipboard(&self, msg: WireMessage) -> usize {
        let sessions = self.sessions.lock().unwrap();
        let mut count = 0;
        for s in sessions.values() {
            let ok = if let Some(ctx) = &s.clip_tx {
                ctx.send(msg.clone()).is_ok()
            } else {
                s.input_tx.send(msg.clone()).is_ok()
            };
            if ok {
                count += 1;
            }
        }
        count
    }

    pub fn connected_peers(&self) -> Vec<ConnectedPeerInfo> {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .map(|s| s.info.clone())
            .collect()
    }

    fn is_connected_to_host(&self, peer: &PeerConfig, resolved_ips: &[IpAddr]) -> bool {
        let sessions = self.sessions.lock().unwrap();
        sessions.values().any(|s| {
            resolved_ips.contains(&s.info.remote_ip)
                || s.info.hostname.eq_ignore_ascii_case(&peer.host)
                || s.info
                    .hostname
                    .eq_ignore_ascii_case(peer.host.trim_end_matches(".local"))
        })
    }

    fn spawn_listener(&self, initial_port: u16, mut rebind_rx: mpsc::UnboundedReceiver<u16>) {
        let mgr = self.clone();
        tokio::spawn(async move {
            let mut port = initial_port;
            loop {
                let bind_addr = SocketAddr::from(([0, 0, 0, 0], port));
                let listener = match TcpListener::bind(bind_addr).await {
                    Ok(l) => {
                        let _ = mgr.event_tx.send(NetEvent::ListenStatus(None));
                        let _ = mgr
                            .event_tx
                            .send(NetEvent::Log(format!("Listening on TCP :{port}")));
                        l
                    }
                    Err(e) => {
                        let msg = format!(
                            "Port {port} already in use ({e}) — close any duplicate LAN Flow window"
                        );
                        let _ = mgr.event_tx.send(NetEvent::ListenStatus(Some(msg.clone())));
                        let _ = mgr.event_tx.send(NetEvent::Log(format!(
                            "Failed to bind TCP :{port}: {e}"
                        )));
                        tokio::select! {
                            Some(new_port) = rebind_rx.recv() => { port = new_port; continue; }
                            _ = tokio::time::sleep(Duration::from_secs(3)) => { continue; }
                        }
                    }
                };

                loop {
                    tokio::select! {
                        Some(new_port) = rebind_rx.recv() => {
                            port = new_port;
                            break;
                        }
                        res = listener.accept() => {
                            match res {
                                Ok((stream, addr)) => {
                                    let mgr_c = mgr.clone();
                                    tokio::spawn(async move {
                                        mgr_c.handle_inbound(stream, addr).await;
                                    });
                                }
                                Err(e) => {
                                    let _ = mgr.event_tx.send(NetEvent::Log(format!("Accept error: {e}")));
                                    tokio::time::sleep(Duration::from_millis(100)).await;
                                }
                            }
                        }
                    }
                }
            }
        });
    }

    async fn handle_inbound(&self, stream: TcpStream, addr: SocketAddr) {
        let _ = stream.set_nodelay(true);
        let secret = self.secret.lock().unwrap().clone();
        let local_info = self.local_info.lock().unwrap().clone();

        // Peek magic first so lightweight `LFPB` LAN discovery probes get answered
        // immediately without authentication or error log noise.
        let mut magic = [0u8; 4];
        match tokio::time::timeout(Duration::from_secs(2), stream.peek(&mut magic)).await {
            Ok(Ok(4)) if &magic == PROBE_MAGIC => {
                let mut stream = stream;
                let mut discard = [0u8; 4];
                if tokio::io::AsyncReadExt::read_exact(&mut stream, &mut discard)
                    .await
                    .is_ok()
                {
                    let _ = server_reply_probe(stream, &local_info).await;
                }
                return;
            }
            Ok(Ok(_)) => {}
            _ => return,
        }

        let hs = tokio::time::timeout(
            Duration::from_secs(5),
            server_handshake(stream, &secret, local_info.clone()),
        )
        .await;

        let (kind, peer_info, reader, writer) = match hs {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => {
                let _ = self.event_tx.send(NetEvent::Log(format!(
                    "Inbound handshake failed from {}: {e}",
                    addr.ip()
                )));
                return;
            }
            Err(_) => {
                let _ = self.event_tx.send(NetEvent::Log(format!(
                    "Inbound handshake timed out from {}",
                    addr.ip()
                )));
                return;
            }
        };

        if peer_info.instance_id == local_info.instance_id {
            return;
        }

        match kind {
            StreamKind::Input => {
                self.register_input_session(peer_info, addr.ip(), reader, writer)
                    .await;
            }
            StreamKind::Clipboard => {
                self.register_clipboard_session(peer_info, reader, writer)
                    .await;
            }
        }
    }

    fn spawn_dialer(&self, mut dial_now_rx: mpsc::UnboundedReceiver<()>) {
        let mgr = self.clone();
        tokio::spawn(async move {
            let mut last_error_by_peer: HashMap<u32, String> = HashMap::new();
            let in_flight: Arc<Mutex<HashMap<u32, bool>>> = Arc::new(Mutex::new(HashMap::new()));
            let mut interval = tokio::time::interval(Duration::from_secs(2));

            loop {
                tokio::select! {
                    _ = interval.tick() => {}
                    Some(()) = dial_now_rx.recv() => {}
                }
                let peers = mgr.peers_cfg.lock().unwrap().clone();
                for peer in peers {
                    if !peer.enabled || peer.host.trim().is_empty() {
                        continue;
                    }
                    if *in_flight.lock().unwrap().get(&peer.id).unwrap_or(&false) {
                        continue;
                    }

                    let resolved = resolve_host_smart(&peer.host, peer.port).await;
                    if resolved.is_empty() {
                        let msg = format!("Hostname '{}' not found — try IP directly", peer.host);
                        if last_error_by_peer.get(&peer.id) != Some(&msg) {
                            last_error_by_peer.insert(peer.id, msg.clone());
                            let _ = mgr.event_tx.send(NetEvent::PeerDialStatus {
                                peer_id: peer.id,
                                error: Some(msg.clone()),
                            });
                            let _ = mgr.event_tx.send(NetEvent::Log(msg));
                        }
                        continue;
                    }

                    let ips: Vec<IpAddr> = resolved.iter().map(|s| s.ip()).collect();
                    if mgr.is_connected_to_host(&peer, &ips) {
                        if last_error_by_peer.remove(&peer.id).is_some() {
                            let _ = mgr.event_tx.send(NetEvent::PeerDialStatus {
                                peer_id: peer.id,
                                error: None,
                            });
                        }
                        continue;
                    }

                    in_flight.lock().unwrap().insert(peer.id, true);
                    let mgr_c = mgr.clone();
                    let in_flight_c = in_flight.clone();
                    let peer_id = peer.id;
                    let peer_name = peer.name.clone();
                    let peer_port = peer.port;
                    tokio::spawn(async move {
                        let mut connected = false;
                        let mut last_err: Option<String> = None;
                        for sock_addr in resolved {
                            match tokio::time::timeout(
                                Duration::from_secs(3),
                                TcpStream::connect(sock_addr),
                            )
                            .await
                            {
                                Ok(Ok(stream)) => {
                                    let _ = stream.set_nodelay(true);
                                    let secret = mgr_c.secret.lock().unwrap().clone();
                                    let local_info = mgr_c.local_info.lock().unwrap().clone();
                                    match tokio::time::timeout(
                                        Duration::from_secs(5),
                                        client_handshake(
                                            stream,
                                            StreamKind::Input,
                                            &secret,
                                            local_info.clone(),
                                        ),
                                    )
                                    .await
                                    {
                                        Ok(Ok((peer_info, reader, writer))) => {
                                            if peer_info.instance_id == local_info.instance_id {
                                                last_err = Some("Cannot connect to this same PC".into());
                                                break;
                                            }
                                            connected = true;
                                            let _ = mgr_c.event_tx.send(NetEvent::PeerDialStatus {
                                                peer_id,
                                                error: None,
                                            });
                                            // Spawn dedicated clipboard stream in background
                                            let mgr_clip = mgr_c.clone();
                                            let clip_addr = sock_addr;
                                            tokio::spawn(async move {
                                                mgr_clip.dial_clipboard_stream(clip_addr).await;
                                            });
                                            // Run input session until disconnect
                                            mgr_c
                                                .register_input_session(
                                                    peer_info,
                                                    sock_addr.ip(),
                                                    reader,
                                                    writer,
                                                )
                                                .await;
                                            break;
                                        }
                                        Ok(Err(e)) => {
                                            let reason = if e.kind()
                                                == std::io::ErrorKind::PermissionDenied
                                            {
                                                "Wrong Pairing Key — check Settings on both PCs"
                                                    .to_string()
                                            } else {
                                                format!("Handshake failed: {e}")
                                            };
                                            last_err = Some(reason.clone());
                                            let _ = mgr_c.event_tx.send(NetEvent::Log(format!(
                                                "Handshake with {peer_name} ({sock_addr}) failed: {e}"
                                            )));
                                        }
                                        Err(_) => {
                                            last_err = Some(
                                                "Handshake timed out — check LAN Flow version"
                                                    .into(),
                                            );
                                        }
                                    }
                                }
                                Ok(Err(e)) => {
                                    last_err = Some(match e.kind() {
                                        std::io::ErrorKind::ConnectionRefused => format!(
                                            "Not running on {} (or wrong IP)",
                                            sock_addr.ip()
                                        ),
                                        std::io::ErrorKind::HostUnreachable
                                        | std::io::ErrorKind::NetworkUnreachable => format!(
                                            "{} unreachable — check same Wi-Fi",
                                            sock_addr.ip()
                                        ),
                                        _ => format!("Connect error: {e}"),
                                    });
                                }
                                Err(_) => {
                                    last_err = Some(format!(
                                        "No response from {} — check Wi-Fi or Firewall (port {})",
                                        sock_addr.ip(),
                                        peer_port
                                    ));
                                }
                            }
                        }
                        if !connected {
                            if let Some(err) = last_err {
                                let _ = mgr_c.event_tx.send(NetEvent::PeerDialStatus {
                                    peer_id,
                                    error: Some(err),
                                });
                            }
                        }
                        in_flight_c.lock().unwrap().remove(&peer_id);
                    });
                }
            }
        });
    }

    async fn dial_clipboard_stream(&self, addr: SocketAddr) {
        let Ok(Ok(stream)) =
            tokio::time::timeout(Duration::from_secs(3), TcpStream::connect(addr)).await
        else {
            return;
        };
        let secret = self.secret.lock().unwrap().clone();
        let local_info = self.local_info.lock().unwrap().clone();
        if let Ok(Ok((peer_info, reader, writer))) = tokio::time::timeout(
            Duration::from_secs(5),
            client_handshake(stream, StreamKind::Clipboard, &secret, local_info),
        )
        .await
        {
            self.register_clipboard_session(peer_info, reader, writer)
                .await;
        }
    }

    async fn register_input_session(
        &self,
        peer_info: PeerInfo,
        remote_ip: IpAddr,
        mut reader: EncryptedReader<tokio::io::ReadHalf<TcpStream>>,
        mut writer: EncryptedWriter<tokio::io::WriteHalf<TcpStream>>,
    ) {
        let instance_id = peer_info.instance_id.clone();
        let hostname = peer_info.hostname.clone();
        let (input_tx, mut input_rx) = mpsc::unbounded_channel::<WireMessage>();

        let conn_info = ConnectedPeerInfo {
            instance_id: instance_id.clone(),
            hostname: hostname.clone(),
            os: peer_info.os.clone(),
            remote_ip,
            listen_port: peer_info.listen_port,
            rtt_ms: None,
            has_clipboard_stream: false,
        };

        {
            let mut sessions = self.sessions.lock().unwrap();
            // If already connected to same peer, avoid duplicate input loops by keeping existing unless dead.
            if sessions.contains_key(&instance_id) {
                return;
            }
            sessions.insert(
                instance_id.clone(),
                PeerSession {
                    info: conn_info.clone(),
                    input_tx: input_tx.clone(),
                    clip_tx: None,
                },
            );
        }

        let _ = self.event_tx.send(NetEvent::PeerConnected(conn_info));

        // Writer task with zero-latency 250 Hz (4ms) mouse-move coalescing so high-polling-rate
        // mice (500-1000 Hz) never flood Wi-Fi TX queues while clicks/keys always flush immediately.
        let write_task = tokio::spawn(async move {
            const MIN_MOVE_INTERVAL: Duration = Duration::from_millis(4);
            let mut last_move_sent = Instant::now() - MIN_MOVE_INTERVAL;
            let mut pending_dx = 0.0f64;
            let mut pending_dy = 0.0f64;
            let mut has_pending_move = false;

            loop {
                let next_msg = if has_pending_move {
                    let wait = MIN_MOVE_INTERVAL.saturating_sub(last_move_sent.elapsed());
                    if wait.is_zero() {
                        None
                    } else {
                        match tokio::time::timeout(wait, input_rx.recv()).await {
                            Ok(Some(m)) => Some(m),
                            Ok(None) => break,
                            Err(_) => None,
                        }
                    }
                } else {
                    match input_rx.recv().await {
                        Some(m) => Some(m),
                        None => break,
                    }
                };

                let mut immediate_non_move = None;
                if let Some(m) = next_msg {
                    match m {
                        WireMessage::MouseMove { dx, dy } => {
                            pending_dx += dx;
                            pending_dy += dy;
                            has_pending_move = true;
                        }
                        other => {
                            immediate_non_move = Some(other);
                        }
                    }
                }

                // Drain any already-queued moves without blocking.
                if immediate_non_move.is_none() {
                    while let Ok(more) = input_rx.try_recv() {
                        match more {
                            WireMessage::MouseMove { dx, dy } => {
                                pending_dx += dx;
                                pending_dy += dy;
                                has_pending_move = true;
                            }
                            other => {
                                immediate_non_move = Some(other);
                                break;
                            }
                        }
                    }
                }

                // Flush pending mouse motion immediately if a non-move event arrived OR if 4ms elapsed.
                let flush_move = has_pending_move
                    && (immediate_non_move.is_some()
                        || last_move_sent.elapsed() >= MIN_MOVE_INTERVAL);
                if flush_move {
                    let dx = pending_dx;
                    let dy = pending_dy;
                    pending_dx = 0.0;
                    pending_dy = 0.0;
                    has_pending_move = false;
                    if dx != 0.0 || dy != 0.0 {
                        if writer.send(&WireMessage::MouseMove { dx, dy }).await.is_err() {
                            break;
                        }
                        last_move_sent = Instant::now();
                    }
                }

                if let Some(other) = immediate_non_move {
                    if writer.send(&other).await.is_err() {
                        break;
                    }
                }
            }
        });

        // Heartbeat ping task
        let ping_tx = input_tx.clone();
        let ping_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(3));
            loop {
                interval.tick().await;
                let now_us = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_micros() as u64;
                if ping_tx.send(WireMessage::Ping(now_us)).is_err() {
                    break;
                }
            }
        });

        // Reader loop with timeout
        let disconnect_reason: String;
        let mut last_activity = Instant::now();
        loop {
            match tokio::time::timeout(Duration::from_secs(10), reader.recv()).await {
                Ok(Ok(msg)) => {
                    last_activity = Instant::now();
                    match msg {
                        WireMessage::Ping(ts) => {
                            let _ = input_tx.send(WireMessage::Pong(ts));
                        }
                        WireMessage::Pong(ts) => {
                            let now_us = SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_micros() as u64;
                            let rtt_ms = now_us.saturating_sub(ts) as f32 / 1000.0;
                            if let Some(s) = self.sessions.lock().unwrap().get_mut(&instance_id) {
                                s.info.rtt_ms = Some(rtt_ms);
                            }
                            let _ = self.event_tx.send(NetEvent::PeerRttUpdated);
                        }
                        other => {
                            let _ = self.event_tx.send(NetEvent::Message {
                                instance_id: instance_id.clone(),
                                msg: other,
                            });
                        }
                    }
                }
                Ok(Err(e)) => {
                    disconnect_reason = format!("{e}");
                    break;
                }
                Err(_) => {
                    if last_activity.elapsed() >= Duration::from_secs(10) {
                        disconnect_reason = "heartbeat timeout".to_string();
                        break;
                    }
                }
            }
        }

        ping_task.abort();
        write_task.abort();
        self.sessions.lock().unwrap().remove(&instance_id);
        let _ = self.event_tx.send(NetEvent::PeerDisconnected {
            instance_id,
            hostname,
            reason: disconnect_reason,
        });
    }

    async fn register_clipboard_session(
        &self,
        peer_info: PeerInfo,
        mut reader: EncryptedReader<tokio::io::ReadHalf<TcpStream>>,
        mut writer: EncryptedWriter<tokio::io::WriteHalf<TcpStream>>,
    ) {
        let instance_id = peer_info.instance_id.clone();
        let (clip_tx, mut clip_rx) = mpsc::unbounded_channel::<WireMessage>();

        let attached = {
            let mut sessions = self.sessions.lock().unwrap();
            if let Some(s) = sessions.get_mut(&instance_id) {
                s.clip_tx = Some(clip_tx.clone());
                s.info.has_clipboard_stream = true;
                true
            } else {
                false
            }
        };

        if !attached {
            // Input session may still be finishing handshake; wait briefly once.
            tokio::time::sleep(Duration::from_millis(250)).await;
            let mut sessions = self.sessions.lock().unwrap();
            if let Some(s) = sessions.get_mut(&instance_id) {
                s.clip_tx = Some(clip_tx);
                s.info.has_clipboard_stream = true;
            } else {
                return;
            }
        }

        let write_task = tokio::spawn(async move {
            while let Some(msg) = clip_rx.recv().await {
                if writer.send(&msg).await.is_err() {
                    break;
                }
            }
        });

        while let Ok(msg) = reader.recv().await {
            match msg {
                WireMessage::ClipboardText(_) | WireMessage::ClipboardPng(_) => {
                    let _ = self.event_tx.send(NetEvent::Message {
                        instance_id: instance_id.clone(),
                        msg,
                    });
                }
                _ => {}
            }
        }

        write_task.abort();
        if let Some(s) = self.sessions.lock().unwrap().get_mut(&instance_id) {
            s.clip_tx = None;
            s.info.has_clipboard_stream = false;
        }
    }
}

/// Smart DNS/mDNS resolver:
/// 1. Direct IP literal (`192.168.100.64`)
/// 2. Standard system DNS / mDNS lookup (`DESKTOP-BGS12P9.local`, Tailscale, `/etc/hosts`)
/// 3. Automatic `.local` fallback for bare hostnames (`DESKTOP-BGS12P9` -> `DESKTOP-BGS12P9.local`),
///    preferring IPv4 addresses first for reliable LAN connectivity.
pub async fn resolve_host_smart(host: &str, port: u16) -> Vec<SocketAddr> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return vec![SocketAddr::new(ip, port)];
    }

    let mut addrs: Vec<SocketAddr> = Vec::new();
    if let Ok(iter) = tokio::net::lookup_host((trimmed, port)).await {
        addrs.extend(iter);
    }

    if addrs.is_empty() && !trimmed.contains('.') {
        let mdns = format!("{trimmed}.local");
        let lookup = tokio::net::lookup_host((mdns.as_str(), port)).await;
        if let Ok(iter) = lookup {
            addrs.extend(iter);
        }
    }

    // Prefer IPv4 addresses first (avoids unscoped IPv6 link-local pitfalls on dual-stack LANs).
    addrs.sort_by_key(|a| if a.is_ipv4() { 0 } else { 1 });
    addrs.dedup();
    addrs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Edge;
    use std::collections::HashSet;
    use std::sync::OnceLock;

    fn alloc_unique_test_port() -> u16 {
        static USED: OnceLock<Mutex<HashSet<u16>>> = OnceLock::new();
        let used = USED.get_or_init(|| Mutex::new(HashSet::new()));
        let mut guard = used.lock().unwrap();
        let mut held = Vec::new();
        loop {
            let l = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
            let port = l.local_addr().unwrap().port();
            if guard.insert(port) {
                drop(l);
                drop(held);
                return port;
            }
            held.push(l);
        }
    }

    #[tokio::test]
    async fn full_tcp_dual_stream_input_and_clipboard_sync() {
        let port_a = alloc_unique_test_port();
        let port_b = alloc_unique_test_port();

        let info_a = PeerInfo {
            instance_id: "node-a".into(),
            hostname: "linux-box".into(),
            os: "Linux".into(),
            listen_port: port_a,
        };
        let info_b = PeerInfo {
            instance_id: "node-b".into(),
            hostname: "win-box".into(),
            os: "Windows".into(),
            listen_port: port_b,
        };

        // Node B listens, Node A dials Node B
        let (mgr_b, mut rx_b) = NetworkManager::spawn(info_b, "testpin".into(), vec![]);
        tokio::time::sleep(Duration::from_millis(120)).await;

        let peer_cfg = PeerConfig {
            id: 1,
            name: "win-box".into(),
            host: "127.0.0.1".into(),
            port: port_b,
            edge: Edge::Right,
            enabled: true,
        };
        let (mgr_a, mut rx_a) = NetworkManager::spawn(info_a, "testpin".into(), vec![peer_cfg]);

        // Wait until both sides see PeerConnected
        let wait_conn = async {
            let mut a_ok = false;
            let mut b_ok = false;
            while !(a_ok && b_ok) {
                tokio::select! {
                    Some(ev) = rx_a.recv() => {
                        if let NetEvent::PeerConnected(p) = ev {
                            if p.instance_id == "node-b" { a_ok = true; }
                        }
                    }
                    Some(ev) = rx_b.recv() => {
                        if let NetEvent::PeerConnected(p) = ev {
                            if p.instance_id == "node-a" { b_ok = true; }
                        }
                    }
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(5), wait_conn)
            .await
            .expect("peers should connect over loopback TCP");

        // Give dedicated clipboard stream a brief moment to attach
        tokio::time::sleep(Duration::from_millis(150)).await;

        // Send input events A -> B
        assert!(mgr_a.send_input(
            "node-b",
            WireMessage::Enter {
                edge: Edge::Left,
                pos: 0.5
            }
        ));
        assert!(mgr_a.send_input("node-b", WireMessage::MouseMove { dx: 10.0, dy: -5.0 }));
        assert!(mgr_a.send_input(
            "node-b",
            WireMessage::Key {
                evdev: 30,
                pressed: true
            }
        ));

        // Send clipboard text B -> A over clipboard stream
        let sent_clip = mgr_b.broadcast_clipboard(WireMessage::ClipboardText("Halo Windows!".into()));
        assert_eq!(sent_clip, 1);

        // Verify Node B receives Enter + MouseMove + Key
        let mut got_enter = false;
        let mut got_move = false;
        let mut got_key = false;
        tokio::time::timeout(Duration::from_secs(3), async {
            while !(got_enter && got_move && got_key) {
                if let Some(NetEvent::Message { msg, .. }) = rx_b.recv().await {
                    match msg {
                        WireMessage::Enter { edge: Edge::Left, .. } => got_enter = true,
                        WireMessage::MouseMove { dx, dy } if dx == 10.0 && dy == -5.0 => {
                            got_move = true
                        }
                        WireMessage::Key { evdev: 30, pressed: true } => got_key = true,
                        _ => {}
                    }
                }
            }
        })
        .await
        .expect("node B should receive all input events");

        // Verify Node A receives clipboard text
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(NetEvent::Message {
                    msg: WireMessage::ClipboardText(t),
                    ..
                }) = rx_a.recv().await
                {
                    assert_eq!(t, "Halo Windows!");
                    break;
                }
            }
        })
        .await
        .expect("node A should receive clipboard text");
    }

    #[tokio::test]
    async fn tcp_listener_answers_lfpb_discovery_probe() {
        let port = alloc_unique_test_port();
        let info = PeerInfo {
            instance_id: "probe-srv".into(),
            hostname: "omarchy".into(),
            os: "Linux".into(),
            listen_port: port,
        };
        let (_mgr, _rx) = NetworkManager::spawn(info.clone(), "pin".into(), vec![]);
        tokio::time::sleep(Duration::from_millis(120)).await;

        let stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let got = crate::protocol::client_probe(stream).await.unwrap();
        assert_eq!(got, info);
    }
}
