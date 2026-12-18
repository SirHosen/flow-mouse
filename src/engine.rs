use crate::clipboard::{spawn_clipboard, ClipboardCommand, ClipboardContent, ClipboardEvent};
use crate::config::{
    detect_local_ipv4, local_hostname, local_os_name, AppConfig, Edge, PeerConfig,
};
use crate::discovery::{spawn_discovery, DiscoveredPeer};
use crate::network::{ConnectedPeerInfo, NetEvent, NetworkManager};
use crate::platform::{spawn_platform, PlatformCommand, PlatformEvent};
use crate::protocol::{PeerInfo, WireMessage};
use rand::Rng;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KvmMode {
    Idle,
    Capturing {
        peer_instance_id: String,
        peer_name: String,
        edge: Edge,
    },
    Emulating {
        peer_instance_id: String,
        peer_name: String,
        entry_edge: Edge,
    },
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
    pub logs: VecDeque<(u64, String)>,
    pub next_log_seq: u64,
}

#[derive(Debug, Clone)]
pub enum UiAction {
    AddPeer {
        name: String,
        host: String,
        port: u16,
        edge: Edge,
    },
    RemovePeer(u32),
    SetPeerEdge(u32, Edge),
    SetPeerEnabled(u32, bool),
    UpdateSettings {
        port: u16,
        secret: String,
    },
    SetClipboardSync(bool),
    SetMouseSensitivity(f64),
    ForceRelease,
    Shutdown,
}

pub struct EngineHandle {
    pub snapshot: Arc<Mutex<UiSnapshot>>,
    pub action_tx: mpsc::UnboundedSender<UiAction>,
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
        platform_status: "Initializing input backend...".into(),
        clipboard_status: "Initializing clipboard...".into(),
        last_clipboard_activity: "No clipboard synced yet".into(),
        connected: Vec::new(),
        discovered: Vec::new(),
        logs: VecDeque::with_capacity(120),
        next_log_seq: 0,
    }));

    let (action_tx, mut action_rx) = mpsc::unbounded_channel::<UiAction>();
    let snap_ref = snapshot.clone();

    rt.spawn(async move {
        let mut config = initial_config;
        let listen_port_shared = Arc::new(Mutex::new(config.port));
        let discovered_map: Arc<Mutex<HashMap<String, DiscoveredPeer>>> =
            Arc::new(Mutex::new(HashMap::new()));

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
        );

        let mut platform = spawn_platform();
        let mut clipboard = spawn_clipboard(
            config.clipboard_sync,
            config.clipboard_max_mb * 1024 * 1024,
        );

        let mut mode = KvmMode::Idle;
        let mut ui_refresh = tokio::time::interval(std::time::Duration::from_millis(400));

        let push_log = |snap: &Arc<Mutex<UiSnapshot>>, msg: String| {
            let line = format!("[{}] {}", timestamp_hms(), msg);
            let mut s = snap.lock().unwrap();
            if s.logs.len() >= 100 {
                s.logs.pop_front();
            }
            let seq = s.next_log_seq;
            s.next_log_seq += 1;
            s.logs.push_back((seq, line));
        };

        let find_connected_peer_for_edge =
            |cfg: &AppConfig, connected: &[ConnectedPeerInfo], edge: Edge| -> Option<ConnectedPeerInfo> {
                let peer_cfg = cfg.peers.iter().find(|p| p.enabled && p.edge == edge)?;
                connected
                    .iter()
                    .find(|c| peer_matches_connected(peer_cfg, c))
                    .cloned()
            };

        let sync_barriers = |cfg: &AppConfig,
                             net: &NetworkManager,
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
            platform.send(PlatformCommand::SetActiveEdges(edges));
        };

        let refresh_snapshot = |snap: &Arc<Mutex<UiSnapshot>>,
                                cfg: &AppConfig,
                                mode: &KvmMode,
                                net: &NetworkManager,
                                disc: &Arc<Mutex<HashMap<String, DiscoveredPeer>>>| {
            let mut s = snap.lock().unwrap();
            s.config = cfg.clone();
            s.mode = mode.clone();
            s.connected = net.connected_peers();
            let mut dlist: Vec<DiscoveredPeer> = disc.lock().unwrap().values().cloned().collect();
            dlist.sort_by(|a, b| a.hostname.cmp(&b.hostname));
            s.discovered = dlist;
        };

        push_log(
            &snap_ref,
            format!("LAN Flow started on {} ({})", local_host, local_os),
        );

        loop {
            tokio::select! {
                _ = ui_refresh.tick() => {
                    if let Some(ip) = detect_local_ipv4() {
                        snap_ref.lock().unwrap().local_ip = ip.to_string();
                    }
                    refresh_snapshot(&snap_ref, &config, &mode, &net, &discovered_map);
                }

                Some(ev) = platform.event_rx.recv() => {
                    match ev {
                        PlatformEvent::CaptureStarted { edge, pos } => {
                            let connected = net.connected_peers();
                            if let Some(target) = find_connected_peer_for_edge(&config, &connected, edge) {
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
                                refresh_snapshot(&snap_ref, &config, &mode, &net, &discovered_map);
                            } else {
                                platform.send(PlatformCommand::ReleaseCapture { edge });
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
                            if let KvmMode::Capturing { ref peer_instance_id, .. } = mode {
                                net.send_input(peer_instance_id, WireMessage::Key { evdev, pressed });
                            }
                        }
                        PlatformEvent::EmergencyRelease => {
                            if let KvmMode::Capturing { peer_instance_id, peer_name, .. } = std::mem::replace(&mut mode, KvmMode::Idle) {
                                net.send_input(&peer_instance_id, WireMessage::ReleaseAll);
                                net.send_input(&peer_instance_id, WireMessage::Leave { pos: 0.5 });
                                push_log(&snap_ref, format!("Emergency release from {peer_name}"));
                                refresh_snapshot(&snap_ref, &config, &mode, &net, &discovered_map);
                            }
                        }
                        PlatformEvent::EmulationEdgeLeave { pos } => {
                            if let KvmMode::Emulating { peer_instance_id, peer_name, .. } = std::mem::replace(&mut mode, KvmMode::Idle) {
                                net.send_input(&peer_instance_id, WireMessage::Leave { pos });
                                push_log(&snap_ref, format!("Returned cursor to {peer_name}"));
                                refresh_snapshot(&snap_ref, &config, &mode, &net, &discovered_map);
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
                                    let status = format!("Sent {summary} → {sent} peer(s)");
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
                            sync_barriers(&config, &net, &platform);
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &discovered_map);
                        }
                        NetEvent::PeerDisconnected { instance_id, hostname, reason } => {
                            push_log(&snap_ref, format!("Disconnected: {hostname} ({reason})"));
                            match &mode {
                                KvmMode::Capturing { peer_instance_id, edge, .. } if peer_instance_id == &instance_id => {
                                    let e = *edge;
                                    mode = KvmMode::Idle;
                                    platform.send(PlatformCommand::ReleaseCapture { edge: e });
                                }
                                KvmMode::Emulating { peer_instance_id, .. } if peer_instance_id == &instance_id => {
                                    mode = KvmMode::Idle;
                                    platform.send(PlatformCommand::EndEmulation);
                                }
                                _ => {}
                            }
                            sync_barriers(&config, &net, &platform);
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &discovered_map);
                        }
                        NetEvent::PeerRttUpdated => {
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &discovered_map);
                        }
                        NetEvent::Log(msg) => {
                            push_log(&snap_ref, msg);
                        }
                        NetEvent::Message { instance_id, msg } => {
                            match msg {
                                WireMessage::Enter { edge, pos } => {
                                    // If we were capturing, release first
                                    if let KvmMode::Capturing { edge: ce, .. } = mode {
                                        platform.send(PlatformCommand::ReleaseCapture { edge: ce });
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
                                    push_log(&snap_ref, format!("Controlled by {peer_name} (from {edge} edge)"));
                                    refresh_snapshot(&snap_ref, &config, &mode, &net, &discovered_map);
                                }
                                WireMessage::Leave { .. } => {
                                    match std::mem::replace(&mut mode, KvmMode::Idle) {
                                        KvmMode::Capturing { edge, peer_name, .. } => {
                                            platform.send(PlatformCommand::ReleaseCapture { edge });
                                            push_log(&snap_ref, format!("Returned from {peer_name}"));
                                        }
                                        KvmMode::Emulating { .. } => {
                                            platform.send(PlatformCommand::EndEmulation);
                                        }
                                        KvmMode::Idle => {}
                                    }
                                    refresh_snapshot(&snap_ref, &config, &mode, &net, &discovered_map);
                                }
                                WireMessage::MouseMove { dx, dy } => {
                                    if matches!(mode, KvmMode::Emulating { ref peer_instance_id, .. } if peer_instance_id == &instance_id) {
                                        platform.send(PlatformCommand::EmulateMouseMove { dx, dy });
                                    }
                                }
                                WireMessage::MouseButton { button, pressed } => {
                                    if matches!(mode, KvmMode::Emulating { ref peer_instance_id, .. } if peer_instance_id == &instance_id) {
                                        platform.send(PlatformCommand::EmulateMouseButton { button, pressed });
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
                                    }
                                }
                                WireMessage::ReleaseAll => {
                                    platform.send(PlatformCommand::ReleaseAllEmulated);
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
                                        let status = format!("Received {} ← {peer_name}", content.summary());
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
                                        let status = format!("Received {} ← {peer_name}", content.summary());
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
                        UiAction::AddPeer { name, host, port, edge } => {
                            let host = host.trim().to_string();
                            if host.is_empty() {
                                continue;
                            }
                            let name = if name.trim().is_empty() { host.clone() } else { name.trim().to_string() };
                            let id = config.next_peer_id();
                            config.peers.push(PeerConfig {
                                id,
                                name: name.clone(),
                                host: host.clone(),
                                port,
                                edge,
                                enabled: true,
                            });
                            let _ = config.save_to(&config_path);
                            net.update_peers(config.peers.clone());
                            sync_barriers(&config, &net, &platform);
                            push_log(&snap_ref, format!("Added peer {name} ({host}:{port}) on {edge} edge"));
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &discovered_map);
                        }
                        UiAction::RemovePeer(id) => {
                            config.peers.retain(|p| p.id != id);
                            let _ = config.save_to(&config_path);
                            net.update_peers(config.peers.clone());
                            sync_barriers(&config, &net, &platform);
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &discovered_map);
                        }
                        UiAction::SetPeerEdge(id, edge) => {
                            if let Some(p) = config.peers.iter_mut().find(|p| p.id == id) {
                                p.edge = edge;
                            }
                            let _ = config.save_to(&config_path);
                            net.update_peers(config.peers.clone());
                            sync_barriers(&config, &net, &platform);
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &discovered_map);
                        }
                        UiAction::SetPeerEnabled(id, enabled) => {
                            if let Some(p) = config.peers.iter_mut().find(|p| p.id == id) {
                                p.enabled = enabled;
                            }
                            let _ = config.save_to(&config_path);
                            net.update_peers(config.peers.clone());
                            sync_barriers(&config, &net, &platform);
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &discovered_map);
                        }
                        UiAction::UpdateSettings { port, secret } => {
                            config.port = port;
                            config.secret = secret.clone();
                            *listen_port_shared.lock().unwrap() = port;
                            let _ = config.save_to(&config_path);
                            net.update_settings(port, secret);
                            push_log(&snap_ref, format!("Updated settings (port {port})"));
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &discovered_map);
                        }
                        UiAction::SetClipboardSync(enabled) => {
                            config.clipboard_sync = enabled;
                            let _ = config.save_to(&config_path);
                            clipboard.send(ClipboardCommand::SetEnabled(enabled));
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &discovered_map);
                        }
                        UiAction::SetMouseSensitivity(sens) => {
                            config.mouse_sensitivity = sens.clamp(0.25, 3.0);
                            let _ = config.save_to(&config_path);
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &discovered_map);
                        }
                        UiAction::ForceRelease => {
                            match std::mem::replace(&mut mode, KvmMode::Idle) {
                                KvmMode::Capturing { peer_instance_id, edge, .. } => {
                                    net.send_input(&peer_instance_id, WireMessage::ReleaseAll);
                                    net.send_input(&peer_instance_id, WireMessage::Leave { pos: 0.5 });
                                    platform.send(PlatformCommand::ReleaseCapture { edge });
                                }
                                KvmMode::Emulating { peer_instance_id, .. } => {
                                    net.send_input(&peer_instance_id, WireMessage::Leave { pos: 0.5 });
                                    platform.send(PlatformCommand::EndEmulation);
                                }
                                KvmMode::Idle => {
                                    platform.send(PlatformCommand::ReleaseAllEmulated);
                                }
                            }
                            refresh_snapshot(&snap_ref, &config, &mode, &net, &discovered_map);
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
        action_tx,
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
