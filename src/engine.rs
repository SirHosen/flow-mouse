use crate::clipboard::{spawn_clipboard, ClipboardCommand, ClipboardContent, ClipboardEvent};
use crate::config::{
    detect_local_ipv4, local_hostname, local_os_name, AppConfig, Edge, PeerConfig,
};
use crate::discovery::{spawn_discovery, DiscoveredPeer, DiscoveryStatus};
use crate::network::{ConnectedPeerInfo, NetEvent, NetworkManager};
use crate::platform::{spawn_platform, PlatformCommand, PlatformEvent};
use crate::protocol::{PeerInfo, WireMessage};
use rand::Rng;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KvmMode {
    Idle,
    Capturing {
        peer_instance_id: String,
        peer_name: String,
        edge: Edge,
    },
    /// Split-device mode: mouse stays free on this PC while this PC's keyboard follows
    /// the remote peer's active cursor.
    KeyboardCapture {
        peer_instance_id: String,
        peer_name: String,
    },
    Emulating {
        peer_instance_id: String,
        peer_name: String,
        entry_edge: Edge,
    },
}

/// Effective peer currently occupying one of this PC's screen edges (either configured
/// locally or automatically mirrored from a remote peer via `LinkEdge`).
#[derive(Debug, Clone)]
pub struct EdgeLink {
    pub peer_id: Option<u32>,
    pub name: String,
    pub host: String,
    pub os: Option<String>,
    pub connected: bool,
    pub rtt_ms: Option<f32>,
    pub auto_mirrored: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UiSnapshot {
    pub local_hostname: String,
    pub local_os: String,
    pub local_ip: String,
    pub config: AppConfig,
    pub mode: KvmMode,
    pub platform_status: String,
    pub clipboard_status: String,
    pub last_clipboard_activity: String,
    pub connected: Vec<ConnectedPeerInfo>,
    pub discovered: Vec<DiscoveredPeer>,
    pub discovery_status: DiscoveryStatus,
    pub listen_error: Option<String>,
    pub edge_links: HashMap<Edge, EdgeLink>,
    pub peer_errors: HashMap<u32, String>,
    pub logs: VecDeque<(u64, String)>,
    pub next_log_seq: u64,
}

#[derive(Debug, Clone)]
pub enum UiAction {
    /// One-click connect/move a device onto a chosen edge (adds or updates existing peer).
    QuickConnect {
        name: String,
        host: String,
        port: u16,
        edge: Edge,
    },
    ScanNow,
    RemovePeer(u32),
    SetPeerEdge(u32, Edge),
    SetPeerEnabled(u32, bool),
    UpdateSettings {
        port: u16,
        secret: String,
    },
    SetClipboardSync(bool),
    SetMouseSensitivity(f64),
    SetSplitKeyboard(bool),
    ForceRelease,
    Shutdown,
}

type UiWaker = Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>;

pub struct EngineHandle {
    pub snapshot: Arc<Mutex<UiSnapshot>>,
    pub snapshot_rev: Arc<AtomicU64>,
    pub action_tx: mpsc::UnboundedSender<UiAction>,
    ui_waker: UiWaker,
}

impl EngineHandle {
    pub fn set_ui_waker<F: Fn() + Send + Sync + 'static>(&self, waker: F) {
        *self.ui_waker.lock().unwrap() = Some(Box::new(waker));
    }
}

fn generate_instance_id() -> String {
    let mut rng = rand::thread_rng();
    format!("{:016x}", rng.gen::<u64>())
}

fn timestamp_hms() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let h = (secs / 3600) % 24;
    let m = (secs / 60) % 60;
    let s = secs % 60;
    format!("{h:02}:{m:02}:{s:02}Z")
}

pub fn spawn_engine(
    rt: &tokio::runtime::Handle,
    config_path: PathBuf,
    initial_config: AppConfig,
) -> EngineHandle {
    let local_host = local_hostname();
    let local_os = local_os_name().to_string();
    let local_ip = detect_local_ipv4()
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let instance_id = generate_instance_id();

    let snapshot = Arc::new(Mutex::new(UiSnapshot {
        local_hostname: local_host.clone(),
        local_os: local_os.clone(),
        local_ip,
        config: initial_config.clone(),
        mode: KvmMode::Idle,
        platform_status: "Starting input...".into(),
        clipboard_status: "Starting clipboard...".into(),
        last_clipboard_activity: "Ready — copy text or screenshots on either PC".into(),
        connected: Vec::new(),
        discovered: Vec::new(),
        discovery_status: DiscoveryStatus::default(),
        listen_error: None,
        edge_links: HashMap::new(),
        peer_errors: HashMap::new(),
        logs: VecDeque::with_capacity(64),
        next_log_seq: 0,
    }));

    let snapshot_rev = Arc::new(AtomicU64::new(1));
    let ui_waker: UiWaker = Arc::new(Mutex::new(None));
    let (action_tx, mut action_rx) = mpsc::unbounded_channel::<UiAction>();
    let snap_ref = snapshot.clone();
    let rev_ref = snapshot_rev.clone();
    let waker_ref = ui_waker.clone();

    // Refresh local LAN IP off the hot input-relay task (avoids blocking Windows DNS/getaddrinfo
    // stalls every 450ms that previously caused visible cursor stutter).
    {
        let ip_snap = snapshot.clone();
        let ip_rev = snapshot_rev.clone();
        let ip_waker = ui_waker.clone();
        rt.spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(15));
            ticker.tick().await;
            loop {
                ticker.tick().await;
                if let Ok(Some(ip)) = tokio::task::spawn_blocking(detect_local_ipv4).await {
                    let ip_str = ip.to_string();
                    let changed = {
                        let mut s = ip_snap.lock().unwrap();
                        if s.local_ip != ip_str {
                            s.local_ip = ip_str;
                            true
                        } else {
                            false
                        }
                    };
                    if changed {
                        ip_rev.fetch_add(1, Ordering::Relaxed);
                        if let Some(w) = ip_waker.lock().unwrap().as_ref() {
                            w();
                        }
                    }
                }
            }
        });
    }

    rt.spawn(async move {
        let mut config = initial_config;
        let listen_port_shared = Arc::new(Mutex::new(config.port));
        let discovered_map: Arc<Mutex<HashMap<String, DiscoveredPeer>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let discovery_status: Arc<Mutex<DiscoveryStatus>> =
            Arc::new(Mutex::new(DiscoveryStatus::default()));
        let (scan_now_tx, scan_now_rx) = mpsc::unbounded_channel::<()>();
        // Edges automatically learned from connected peers via `WireMessage::LinkEdge`
        let mut auto_edges: HashMap<String, Edge> = HashMap::new();

        let local_info = PeerInfo {
            instance_id: instance_id.clone(),
            hostname: local_host.clone(),
            os: local_os.clone(),
            listen_port: config.port,
        };

        let (net, mut net_rx) =
            NetworkManager::spawn(local_info, config.secret.clone(), config.peers.clone());

        spawn_discovery(
            instance_id.clone(),
            local_host.clone(),
            local_os.clone(),
            listen_port_shared.clone(),
            config.discovery_port,
            discovered_map.clone(),
            discovery_status.clone(),
            scan_now_rx,
        );

        let mut platform = spawn_platform();
        let mut clipboard = spawn_clipboard(
            config.clipboard_sync,
            config.clipboard_max_mb * 1024 * 1024,
        );

        let mut mode = KvmMode::Idle;
        let mut last_leave_sent_at = Instant::now() - Duration::from_secs(5);
        let mut ui_refresh = tokio::time::interval(std::time::Duration::from_millis(1200));

        let notify_ui = |rev: &Arc<AtomicU64>, waker: &UiWaker| {
            rev.fetch_add(1, Ordering::Relaxed);
            if let Some(w) = waker.lock().unwrap().as_ref() {
                w();
            }
        };

        let push_log = |snap: &Arc<Mutex<UiSnapshot>>, msg: String| {
            let line = format!("[{}] {}", timestamp_hms(), msg);
            let mut s = snap.lock().unwrap();
            if s.logs.len() >= 60 {
                s.logs.pop_front();
            }
            let seq = s.next_log_seq;
            s.next_log_seq += 1;
            s.logs.push_back((seq, line));
            notify_ui(&rev_ref, &waker_ref);
        };

        let find_connected_peer_for_edge = |cfg: &AppConfig,
                                            connected: &[ConnectedPeerInfo],
                                            auto_map: &HashMap<String, Edge>,
                                            edge: Edge|
         -> Option<ConnectedPeerInfo> {
            // 1. Prefer explicitly configured & enabled peer on this edge
            if let Some(peer_cfg) = cfg.peers.iter().find(|p| p.enabled && p.edge == edge) {
                if let Some(c) = connected.iter().find(|c| peer_matches_connected(peer_cfg, c)) {
                    return Some(c.clone());
                }
            }
            // 2. Fallback to auto-mirrored peer edge (zero-config 2-way link!)
            for c in connected {
                let explicitly_configured = cfg.peers.iter().any(|p| peer_matches_connected(p, c));
                if !explicitly_configured && auto_map.get(&c.instance_id) == Some(&edge) {
                    return Some(c.clone());
                }
            }
            None
        };

        let build_edge_links = |cfg: &AppConfig,
                                connected: &[ConnectedPeerInfo],
                                auto_map: &HashMap<String, Edge>,
                                peer_errors: &HashMap<u32, String>|
         -> HashMap<Edge, EdgeLink> {
            let mut map = HashMap::new();
            for p in &cfg.peers {
                if !p.enabled {
                    continue;
                }
                let conn = connected.iter().find(|c| peer_matches_connected(p, c));
                map.insert(
                    p.edge,
                    EdgeLink {
                        peer_id: Some(p.id),
                        name: conn
                            .map(|c| c.hostname.clone())
                            .unwrap_or_else(|| p.name.clone()),
                        host: p.host.clone(),
                        os: conn.map(|c| c.os.clone()),
                        connected: conn.is_some(),
                        rtt_ms: conn.and_then(|c| c.rtt_ms),
                        auto_mirrored: false,
                        error: if conn.is_some() {
                            None
                        } else {
                            peer_errors.get(&p.id).cloned()
                        },
                    },
                );
            }
            for c in connected {
                let explicitly_configured = cfg.peers.iter().any(|p| peer_matches_connected(p, c));
                if !explicitly_configured {
                    if let Some(&edge) = auto_map.get(&c.instance_id) {
                        map.entry(edge).or_insert_with(|| EdgeLink {
                            peer_id: None,
                            name: c.hostname.clone(),
                            host: c.remote_ip.to_string(),
                            os: Some(c.os.clone()),
                            connected: true,
                            rtt_ms: c.rtt_ms,
                            auto_mirrored: true,
                            error: None,
                        });
                    }
                }
            }
            map
        };

        let sync_barriers = |cfg: &AppConfig,
                             net: &NetworkManager,
                             auto_map: &HashMap<String, Edge>,
                             platform: &crate::platform::PlatformHandle| {
            let connected = net.connected_peers();
            let mut edges = Vec::new();
            for p in &cfg.peers {
                if p.enabled && connected.iter().any(|c| peer_matches_connected(p, c)) {
                    if !edges.contains(&p.edge) {
                        edges.push(p.edge);
                    }
                }
            }
            for c in &connected {
                let explicitly_configured = cfg.peers.iter().any(|p| peer_matches_connected(p, c));
                if !explicitly_configured {
                    if let Some(&edge) = auto_map.get(&c.instance_id) {
                        if !edges.contains(&edge) {
                            edges.push(edge);
                        }
                    }
                }
            }
            platform.send(PlatformCommand::SetActiveEdges(edges));
        };

        let announce_configured_edges = |cfg: &AppConfig, net: &NetworkManager| {
            let connected = net.connected_peers();
            for p in &cfg.peers {
                if !p.enabled {
                    continue;
                }
                if let Some(c) = connected.iter().find(|c| peer_matches_connected(p, c)) {
                    net.send_input(&c.instance_id, WireMessage::LinkEdge { my_edge: p.edge });
                }
            }
        };

        let refresh_snapshot = |snap: &Arc<Mutex<UiSnapshot>>,
                                cfg: &AppConfig,
                                mode: &KvmMode,
                                net: &NetworkManager,
                                auto_map: &HashMap<String, Edge>,
                                disc: &Arc<Mutex<HashMap<String, DiscoveredPeer>>>,
                                dstatus: &Arc<Mutex<DiscoveryStatus>>| {
            let connected = net.connected_peers();
            let mut dlist: Vec<DiscoveredPeer> = disc.lock().unwrap().values().cloned().collect();
            dlist.sort_by(|a, b| a.hostname.cmp(&b.hostname));
            let dstat = dstatus.lock().unwrap().clone();

            let mut s = snap.lock().unwrap();
            let edge_links = build_edge_links(cfg, &connected, auto_map, &s.peer_errors);
            s.config = cfg.clone();
            s.mode = mode.clone();
            s.connected = connected;
            s.edge_links = edge_links;
            s.discovered = dlist;
            s.discovery_status = dstat;
            drop(s);
            notify_ui(&rev_ref, &waker_ref);
        };

        push_log(
            &snap_ref,
            format!("LAN Flow ready on {} ({})", local_host, local_os),
        );

        loop {
            tokio::select! {
                _ = ui_refresh.tick() => {
                    // Never burn cycles cloning UI snapshots while actively relaying mouse/keyboard.
                    if matches!(mode, KvmMode::Idle) {
                        refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                    }
                }

                Some(ev) = platform.event_rx.recv() => {
                    match ev {
                        PlatformEvent::CaptureStarted { edge, pos } => {
                            if let KvmMode::KeyboardCapture { ref peer_instance_id, .. } = mode {
                                net.send_input(peer_instance_id, WireMessage::ReleaseAll);
                                platform.send(PlatformCommand::EndKeyboardCapture);
                            }
                            let connected = net.connected_peers();
                            if let Some(target) = find_connected_peer_for_edge(&config, &connected, &auto_edges, edge) {
                                mode = KvmMode::Capturing {
                                    peer_instance_id: target.instance_id.clone(),
                                    peer_name: target.hostname.clone(),
                                    edge,
                                };
                                net.send_input(
                                    &target.instance_id,
                                    WireMessage::Enter { edge: edge.opposite(), pos },
                                );
                                push_log(
                                    &snap_ref,
                                    format!("Entered {} via {} edge", target.hostname, edge),
                                );
                                refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                            } else {
                                platform.send(PlatformCommand::ReleaseCapture { edge, pos: None });
                            }
                        }
                        PlatformEvent::MouseMove { dx, dy } => {
                            if let KvmMode::Capturing { ref peer_instance_id, .. } = mode {
                                let sens = config.mouse_sensitivity;
                                net.send_input(
                                    peer_instance_id,
                                    WireMessage::MouseMove { dx: dx * sens, dy: dy * sens },
                                );
                            }
                        }
                        PlatformEvent::MouseButton { button, pressed } => {
                            if let KvmMode::Capturing { ref peer_instance_id, .. } = mode {
                                net.send_input(peer_instance_id, WireMessage::MouseButton { button, pressed });
                            }
                        }
                        PlatformEvent::MouseScroll { dx, dy } => {
                            if let KvmMode::Capturing { ref peer_instance_id, .. } = mode {
                                net.send_input(peer_instance_id, WireMessage::MouseScroll { dx, dy });
                            }
                        }
                        PlatformEvent::Key { evdev, pressed } => {
                            match &mode {
                                KvmMode::Capturing { peer_instance_id, .. } => {
                                    net.send_input(peer_instance_id, WireMessage::Key { evdev, pressed });
                                }
                                KvmMode::KeyboardCapture { peer_instance_id, .. } => {
                                    net.send_input(peer_instance_id, WireMessage::SplitKey { evdev, pressed });
                                }
                                _ => {}
                            }
                        }
                        PlatformEvent::KeyboardCaptureReleased => {
                            if let KvmMode::KeyboardCapture { peer_instance_id, peer_name } = std::mem::replace(&mut mode, KvmMode::Idle) {
                                net.send_input(&peer_instance_id, WireMessage::ReleaseAll);
                                push_log(&snap_ref, format!("Keyboard returned locally (from {peer_name})"));
                                refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                            }
                        }
                        PlatformEvent::EmergencyRelease => {
                            match std::mem::replace(&mut mode, KvmMode::Idle) {
                                KvmMode::Capturing { peer_instance_id, peer_name, .. } => {
                                    net.send_input(&peer_instance_id, WireMessage::ReleaseAll);
                                    net.send_input(&peer_instance_id, WireMessage::Leave { pos: 0.5 });
                                    last_leave_sent_at = Instant::now();
                                    push_log(&snap_ref, format!("Emergency release from {peer_name}"));
                                    refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                                }
                                KvmMode::KeyboardCapture { peer_instance_id, peer_name } => {
                                    net.send_input(&peer_instance_id, WireMessage::ReleaseAll);
                                    push_log(&snap_ref, format!("Released keyboard from {peer_name}"));
                                    refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                                }
                                _ => {}
                            }
                            platform.send(PlatformCommand::ReleaseAllEmulated { force_modifiers: true });
                        }
                        PlatformEvent::EmulationEdgeLeave { pos } => {
                            if let KvmMode::Emulating { peer_instance_id, peer_name, .. } = std::mem::replace(&mut mode, KvmMode::Idle) {
                                net.send_input(&peer_instance_id, WireMessage::Leave { pos });
                                last_leave_sent_at = Instant::now();
                                if config.split_keyboard {
                                    mode = KvmMode::KeyboardCapture {
                                        peer_instance_id,
                                        peer_name: peer_name.clone(),
                                    };
                                    platform.send(PlatformCommand::BeginKeyboardCapture);
                                    push_log(&snap_ref, format!("Returned cursor to {peer_name} (keyboard following)"));
                                } else {
                                    push_log(&snap_ref, format!("Returned cursor to {peer_name}"));
                                }
                                refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                            }
                        }
                        PlatformEvent::Status(msg) => {
                            snap_ref.lock().unwrap().platform_status = msg.clone();
                            push_log(&snap_ref, msg);
                        }
                        PlatformEvent::Error(err) => {
                            snap_ref.lock().unwrap().platform_status = format!("Error: {err}");
                            push_log(&snap_ref, format!("Platform error: {err}"));
                        }
                    }
                }

                Some(cev) = clipboard.event_rx.recv() => {
                    match cev {
                        ClipboardEvent::LocalChanged(content) => {
                            if config.clipboard_sync {
                                let summary = content.summary();
                                let wire = match content {
                                    ClipboardContent::Text(t) => WireMessage::ClipboardText(t),
                                    ClipboardContent::Png(b) => WireMessage::ClipboardPng(b),
                                };
                                let sent = net.broadcast_clipboard(wire);
                                if sent > 0 {
                                    let status = format!("Sent {summary}");
                                    snap_ref.lock().unwrap().last_clipboard_activity = status.clone();
                                    push_log(&snap_ref, format!("Clipboard: {status}"));
                                }
                            }
                        }
                        ClipboardEvent::Status(msg) => {
                            snap_ref.lock().unwrap().clipboard_status = msg.clone();
                            push_log(&snap_ref, msg);
                        }
                        ClipboardEvent::Error(err) => {
                            snap_ref.lock().unwrap().clipboard_status = format!("Error: {err}");
                            push_log(&snap_ref, format!("Clipboard error: {err}"));
                        }
                    }
                }

                Some(nev) = net_rx.recv() => {
                    match nev {
                        NetEvent::PeerConnected(info) => {
                            push_log(
                                &snap_ref,
                                format!("Connected: {} ({}) [{}]", info.hostname, info.remote_ip, info.os),
                            );
                            // Tell peer which edge we placed it on so 2-way flow works automatically!
                            if let Some(p) = config.peers.iter().find(|p| p.enabled && peer_matches_connected(p, &info)) {
                                net.send_input(&info.instance_id, WireMessage::LinkEdge { my_edge: p.edge });
                            }
                            sync_barriers(&config, &net, &auto_edges, &platform);
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                        }
                        NetEvent::PeerDisconnected { instance_id, hostname, reason } => {
                            push_log(&snap_ref, format!("Disconnected: {hostname} ({reason})"));
                            auto_edges.remove(&instance_id);
                            match &mode {
                                KvmMode::Capturing { peer_instance_id, edge, .. } if peer_instance_id == &instance_id => {
                                    let e = *edge;
                                    mode = KvmMode::Idle;
                                    platform.send(PlatformCommand::ReleaseCapture { edge: e, pos: None });
                                }
                                KvmMode::KeyboardCapture { peer_instance_id, .. } if peer_instance_id == &instance_id => {
                                    mode = KvmMode::Idle;
                                    platform.send(PlatformCommand::EndKeyboardCapture);
                                }
                                KvmMode::Emulating { peer_instance_id, .. } if peer_instance_id == &instance_id => {
                                    mode = KvmMode::Idle;
                                    platform.send(PlatformCommand::EndEmulation);
                                }
                                _ => {}
                            }
                            sync_barriers(&config, &net, &auto_edges, &platform);
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                        }
                        NetEvent::PeerRttUpdated => {
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                        }
                        NetEvent::ListenStatus(err) => {
                            snap_ref.lock().unwrap().listen_error = err;
                        }
                        NetEvent::PeerDialStatus { peer_id, error } => {
                            {
                                let mut s = snap_ref.lock().unwrap();
                                match error {
                                    Some(err) => {
                                        s.peer_errors.insert(peer_id, err);
                                    }
                                    None => {
                                        s.peer_errors.remove(&peer_id);
                                    }
                                }
                            }
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                        }
                        NetEvent::Log(msg) => {
                            push_log(&snap_ref, msg);
                        }
                        NetEvent::Message { instance_id, msg } => {
                            match msg {
                                WireMessage::LinkEdge { my_edge } => {
                                    let opposite = my_edge.opposite();
                                    auto_edges.insert(instance_id.clone(), opposite);
                                    let peer_name = net
                                        .connected_peers()
                                        .into_iter()
                                        .find(|p| p.instance_id == instance_id)
                                        .map(|p| p.hostname)
                                        .unwrap_or_else(|| "Peer".into());
                                    push_log(
                                        &snap_ref,
                                        format!("Auto-linked {peer_name} on {opposite} edge (2-way ready)"),
                                    );
                                    sync_barriers(&config, &net, &auto_edges, &platform);
                                    refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                                }
                                WireMessage::Enter { edge, pos } => {
                                    match &mode {
                                        KvmMode::Capturing { peer_instance_id: old_peer, edge: ce, .. } => {
                                            net.send_input(old_peer, WireMessage::ReleaseAll);
                                            platform.send(PlatformCommand::ReleaseCapture { edge: *ce, pos: None });
                                        }
                                        KvmMode::KeyboardCapture { peer_instance_id: old_peer, .. } => {
                                            net.send_input(old_peer, WireMessage::ReleaseAll);
                                            platform.send(PlatformCommand::EndKeyboardCapture);
                                        }
                                        _ => {}
                                    }
                                    let peer_name = net
                                        .connected_peers()
                                        .into_iter()
                                        .find(|p| p.instance_id == instance_id)
                                        .map(|p| p.hostname)
                                        .unwrap_or_else(|| "Remote".into());
                                    mode = KvmMode::Emulating {
                                        peer_instance_id: instance_id,
                                        peer_name: peer_name.clone(),
                                        entry_edge: edge,
                                    };
                                    platform.send(PlatformCommand::BeginEmulation { entry_edge: edge, pos });
                                    push_log(&snap_ref, format!("Controlled by {peer_name} ({edge} edge)"));
                                    refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                                }
                                WireMessage::Leave { pos } => {
                                    match std::mem::replace(&mut mode, KvmMode::Idle) {
                                        KvmMode::Capturing { peer_instance_id, edge, peer_name } => {
                                            net.send_input(&peer_instance_id, WireMessage::ReleaseAll);
                                            platform.send(PlatformCommand::ReleaseCapture { edge, pos: Some(pos) });
                                            push_log(&snap_ref, format!("Returned from {peer_name}"));
                                        }
                                        KvmMode::KeyboardCapture { peer_instance_id, .. } => {
                                            net.send_input(&peer_instance_id, WireMessage::ReleaseAll);
                                            platform.send(PlatformCommand::EndKeyboardCapture);
                                        }
                                        KvmMode::Emulating { .. } => {
                                            platform.send(PlatformCommand::EndEmulation);
                                        }
                                        KvmMode::Idle => {}
                                    }
                                    refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                                }
                                WireMessage::MouseMove { dx, dy } => {
                                    if matches!(mode, KvmMode::Emulating { ref peer_instance_id, .. } if peer_instance_id == &instance_id) {
                                        platform.send(PlatformCommand::EmulateMouseMove { dx, dy });
                                    } else if matches!(mode, KvmMode::Idle)
                                        && last_leave_sent_at.elapsed() >= Duration::from_millis(300)
                                    {
                                        // Self-heal: remote peer is still streaming input while we are Idle.
                                        last_leave_sent_at = Instant::now();
                                        net.send_input(&instance_id, WireMessage::Leave { pos: 0.5 });
                                    }
                                }
                                WireMessage::MouseButton { button, pressed } => {
                                    if matches!(mode, KvmMode::Emulating { ref peer_instance_id, .. } if peer_instance_id == &instance_id) {
                                        platform.send(PlatformCommand::EmulateMouseButton { button, pressed });
                                    } else if matches!(mode, KvmMode::Idle)
                                        && last_leave_sent_at.elapsed() >= Duration::from_millis(300)
                                    {
                                        last_leave_sent_at = Instant::now();
                                        net.send_input(&instance_id, WireMessage::Leave { pos: 0.5 });
                                    }
                                }
                                WireMessage::MouseScroll { dx, dy } => {
                                    if matches!(mode, KvmMode::Emulating { ref peer_instance_id, .. } if peer_instance_id == &instance_id) {
                                        platform.send(PlatformCommand::EmulateMouseScroll { dx, dy });
                                    }
                                }
                                WireMessage::Key { evdev, pressed } => {
                                    if matches!(mode, KvmMode::Emulating { ref peer_instance_id, .. } if peer_instance_id == &instance_id) {
                                        platform.send(PlatformCommand::EmulateKey { evdev, pressed });
                                    } else if matches!(mode, KvmMode::Idle)
                                        && last_leave_sent_at.elapsed() >= Duration::from_millis(300)
                                    {
                                        last_leave_sent_at = Instant::now();
                                        net.send_input(&instance_id, WireMessage::Leave { pos: 0.5 });
                                    }
                                }
                                WireMessage::SplitKey { evdev, pressed } => {
                                    // Accept Split Keyboard input whenever this PC is the active screen
                                    // (Idle or Emulating), without triggering stale-capture Leave.
                                    if matches!(mode, KvmMode::Idle | KvmMode::Emulating { .. }) {
                                        platform.send(PlatformCommand::EmulateKey { evdev, pressed });
                                    }
                                }
                                WireMessage::ReleaseAll => {
                                    platform.send(PlatformCommand::ReleaseAllEmulated { force_modifiers: false });
                                }
                                WireMessage::ClipboardText(text) => {
                                    if config.clipboard_sync {
                                        let peer_name = net
                                            .connected_peers()
                                            .into_iter()
                                            .find(|p| p.instance_id == instance_id)
                                            .map(|p| p.hostname)
                                            .unwrap_or_else(|| "Remote".into());
                                        let content = ClipboardContent::Text(text);
                                        let status = format!("Synced {} from {peer_name}", content.summary());
                                        clipboard.send(ClipboardCommand::ApplyRemote(content));
                                        snap_ref.lock().unwrap().last_clipboard_activity = status.clone();
                                        push_log(&snap_ref, format!("Clipboard: {status}"));
                                    }
                                }
                                WireMessage::ClipboardPng(bytes) => {
                                    if config.clipboard_sync && bytes.len() <= config.clipboard_max_mb * 1024 * 1024 {
                                        let peer_name = net
                                            .connected_peers()
                                            .into_iter()
                                            .find(|p| p.instance_id == instance_id)
                                            .map(|p| p.hostname)
                                            .unwrap_or_else(|| "Remote".into());
                                        let content = ClipboardContent::Png(bytes);
                                        let status = format!("Synced {} from {peer_name}", content.summary());
                                        clipboard.send(ClipboardCommand::ApplyRemote(content));
                                        snap_ref.lock().unwrap().last_clipboard_activity = status.clone();
                                        push_log(&snap_ref, format!("Clipboard: {status}"));
                                    }
                                }
                                WireMessage::Ping(_) | WireMessage::Pong(_) => {}
                            }
                        }
                    }
                }

                Some(action) = action_rx.recv() => {
                    match action {
                        UiAction::QuickConnect { name, host, port, edge } => {
                            let host = host.trim().to_string();
                            if host.is_empty() {
                                continue;
                            }
                            let name = if name.trim().is_empty() {
                                host.clone()
                            } else {
                                name.trim().to_string()
                            };
                            let mut peer_id_cleared = None;
                            if let Some(existing) = config.peers.iter_mut().find(|p| {
                                p.host.eq_ignore_ascii_case(&host)
                                    || p.name.eq_ignore_ascii_case(&name)
                            }) {
                                existing.edge = edge;
                                existing.port = port;
                                existing.enabled = true;
                                peer_id_cleared = Some(existing.id);
                            } else {
                                let id = config.next_peer_id();
                                config.peers.push(PeerConfig {
                                    id,
                                    name: name.clone(),
                                    host: host.clone(),
                                    port,
                                    edge,
                                    enabled: true,
                                });
                            }
                            if let Some(pid) = peer_id_cleared {
                                snap_ref.lock().unwrap().peer_errors.remove(&pid);
                            }
                            let _ = config.save_to(&config_path);
                            net.update_peers(config.peers.clone());
                            net.dial_now();
                            announce_configured_edges(&config, &net);
                            sync_barriers(&config, &net, &auto_edges, &platform);
                            push_log(&snap_ref, format!("Linked {name} ({host}) on {edge} edge"));
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                        }
                        UiAction::ScanNow => {
                            let _ = scan_now_tx.send(());
                            push_log(&snap_ref, "Scanning local network...".into());
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                        }
                        UiAction::RemovePeer(id) => {
                            config.peers.retain(|p| p.id != id);
                            snap_ref.lock().unwrap().peer_errors.remove(&id);
                            let _ = config.save_to(&config_path);
                            net.update_peers(config.peers.clone());
                            sync_barriers(&config, &net, &auto_edges, &platform);
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                        }
                        UiAction::SetPeerEdge(id, edge) => {
                            if let Some(p) = config.peers.iter_mut().find(|p| p.id == id) {
                                p.edge = edge;
                            }
                            let _ = config.save_to(&config_path);
                            net.update_peers(config.peers.clone());
                            announce_configured_edges(&config, &net);
                            sync_barriers(&config, &net, &auto_edges, &platform);
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                        }
                        UiAction::SetPeerEnabled(id, enabled) => {
                            if let Some(p) = config.peers.iter_mut().find(|p| p.id == id) {
                                p.enabled = enabled;
                            }
                            let _ = config.save_to(&config_path);
                            net.update_peers(config.peers.clone());
                            announce_configured_edges(&config, &net);
                            sync_barriers(&config, &net, &auto_edges, &platform);
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                        }
                        UiAction::UpdateSettings { port, secret } => {
                            config.port = port;
                            config.secret = secret.clone();
                            *listen_port_shared.lock().unwrap() = port;
                            let _ = config.save_to(&config_path);
                            net.update_settings(port, secret);
                            push_log(&snap_ref, format!("Updated settings (port {port})"));
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                        }
                        UiAction::SetClipboardSync(enabled) => {
                            config.clipboard_sync = enabled;
                            let _ = config.save_to(&config_path);
                            clipboard.send(ClipboardCommand::SetEnabled(enabled));
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                        }
                        UiAction::SetMouseSensitivity(sens) => {
                            config.mouse_sensitivity = sens.clamp(0.25, 3.0);
                            let _ = config.save_to(&config_path);
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                        }
                        UiAction::SetSplitKeyboard(enabled) => {
                            config.split_keyboard = enabled;
                            let _ = config.save_to(&config_path);
                            if !enabled {
                                if let KvmMode::KeyboardCapture { peer_instance_id, .. } = std::mem::replace(&mut mode, KvmMode::Idle) {
                                    net.send_input(&peer_instance_id, WireMessage::ReleaseAll);
                                    platform.send(PlatformCommand::EndKeyboardCapture);
                                }
                            }
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                        }
                        UiAction::ForceRelease => {
                            match std::mem::replace(&mut mode, KvmMode::Idle) {
                                KvmMode::Capturing { peer_instance_id, edge, .. } => {
                                    net.send_input(&peer_instance_id, WireMessage::ReleaseAll);
                                    net.send_input(&peer_instance_id, WireMessage::Leave { pos: 0.5 });
                                    last_leave_sent_at = Instant::now();
                                    platform.send(PlatformCommand::ReleaseCapture { edge, pos: None });
                                }
                                KvmMode::KeyboardCapture { peer_instance_id, .. } => {
                                    net.send_input(&peer_instance_id, WireMessage::ReleaseAll);
                                    platform.send(PlatformCommand::EndKeyboardCapture);
                                }
                                KvmMode::Emulating { peer_instance_id, .. } => {
                                    net.send_input(&peer_instance_id, WireMessage::Leave { pos: 0.5 });
                                    last_leave_sent_at = Instant::now();
                                    platform.send(PlatformCommand::EndEmulation);
                                }
                                KvmMode::Idle => {}
                            }
                            platform.send(PlatformCommand::ReleaseAllEmulated { force_modifiers: true });
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &auto_edges, &discovered_map, &discovery_status);
                        }
                        UiAction::Shutdown => {
                            platform.send(PlatformCommand::Shutdown);
                            clipboard.send(ClipboardCommand::Shutdown);
                            break;
                        }
                    }
                }
            }
        }
    });

    EngineHandle {
        snapshot,
        snapshot_rev,
        action_tx,
        ui_waker,
    }
}

pub fn peer_matches_connected(cfg: &PeerConfig, conn: &ConnectedPeerInfo) -> bool {
    let host_clean = cfg.host.trim();
    if host_clean == conn.remote_ip.to_string() {
        return true;
    }
    let bare = host_clean.trim_end_matches(".local");
    conn.hostname.eq_ignore_ascii_case(host_clean) || conn.hostname.eq_ignore_ascii_case(bare)
}
