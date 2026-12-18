use crate::config::{Edge, DEFAULT_PORT};
use crate::engine::{peer_matches_connected, EngineHandle, KvmMode, UiAction};
use egui::{Color32, CornerRadius, Frame, Margin, RichText, Stroke, Vec2};
use std::collections::HashMap;
use std::time::Duration;

const BG_DARK: Color32 = Color32::from_rgb(16, 18, 24);
const CARD_BG: Color32 = Color32::from_rgb(24, 28, 37);
const CARD_BORDER: Color32 = Color32::from_rgb(42, 48, 64);
const TEXT_MUTED: Color32 = Color32::from_rgb(142, 152, 172);
const GREEN: Color32 = Color32::from_rgb(34, 197, 94);
const BLUE: Color32 = Color32::from_rgb(56, 189, 248);
const PURPLE: Color32 = Color32::from_rgb(168, 85, 247);
const AMBER: Color32 = Color32::from_rgb(245, 158, 11);
const RED: Color32 = Color32::from_rgb(239, 68, 68);

pub struct LanFlowApp {
    engine: EngineHandle,
    port_input: String,
    secret_input: String,
    show_secret: bool,
    new_host: String,
    new_port: String,
    new_edge: Edge,
    disc_edges: HashMap<String, Edge>,
    copied_notice: Option<std::time::Instant>,
}

impl LanFlowApp {
    pub fn new(cc: &eframe::CreationContext<'_>, engine: EngineHandle) -> Self {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = BG_DARK;
        visuals.window_fill = CARD_BG;
        visuals.extreme_bg_color = Color32::from_rgb(12, 14, 19);
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, CARD_BORDER);
        visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(32, 37, 49);
        visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(42, 49, 66);
        visuals.widgets.active.weak_bg_fill = Color32::from_rgb(52, 61, 82);
        cc.egui_ctx.set_visuals(visuals);

        let snap = engine.snapshot.lock().unwrap().clone();
        Self {
            engine,
            port_input: snap.config.port.to_string(),
            secret_input: snap.config.secret.clone(),
            show_secret: false,
            new_host: String::new(),
            new_port: DEFAULT_PORT.to_string(),
            new_edge: Edge::Right,
            disc_edges: HashMap::new(),
            copied_notice: None,
        }
    }

    fn card_frame() -> Frame {
        Frame::new()
            .fill(CARD_BG)
            .stroke(Stroke::new(1.0_f32, CARD_BORDER))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(12))
    }
}

impl eframe::App for LanFlowApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Keep UI live for discovery, RTT, and mode transitions without burning CPU.
        ctx.request_repaint_after(Duration::from_millis(250));

        let snap = self.engine.snapshot.lock().unwrap().clone();

        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG_DARK).inner_margin(Margin::same(14)))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    // 1. Header
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("LAN Flow")
                                .size(22.0)
                                .strong()
                                .color(Color32::WHITE),
                        );
                        ui.label(
                            RichText::new(format!("{} · {}", snap.local_hostname, snap.local_os))
                                .size(12.5)
                                .color(TEXT_MUTED),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let (dot_color, mode_text) = match &snap.mode {
                                KvmMode::Idle => {
                                    if snap.connected.is_empty() {
                                        (AMBER, "Waiting for peer".to_string())
                                    } else {
                                        (GREEN, format!("Connected ({})", snap.connected.len()))
                                    }
                                }
                                KvmMode::Capturing { peer_name, .. } => {
                                    (BLUE, format!("Controlling {peer_name}"))
                                }
                                KvmMode::Emulating { peer_name, .. } => {
                                    (PURPLE, format!("Controlled by {peer_name}"))
                                }
                            };
                            if !matches!(snap.mode, KvmMode::Idle) {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Release").color(Color32::WHITE).strong(),
                                        )
                                        .fill(RED),
                                    )
                                    .clicked()
                                {
                                    let _ = self.engine.action_tx.send(UiAction::ForceRelease);
                                }
                            }
                            ui.label(RichText::new(mode_text).color(dot_color).strong());
                            ui.label(RichText::new("●").color(dot_color));
                        });
                    });

                    ui.add_space(6.0);

                    // Local IP copy bar + quick port/key
                    Self::card_frame().show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let addr_label = format!("{}:{}", snap.local_ip, snap.config.port);
                            ui.label(RichText::new("This PC:").color(TEXT_MUTED));
                            ui.label(
                                RichText::new(&addr_label)
                                    .monospace()
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                            let just_copied = self
                                .copied_notice
                                .is_some_and(|t| t.elapsed() < Duration::from_secs(2));
                            if ui
                                .small_button(if just_copied { "Copied!" } else { "Copy IP" })
                                .clicked()
                            {
                                ui.ctx().copy_text(snap.local_ip.clone());
                                self.copied_notice = Some(std::time::Instant::now());
                            }
                        });

                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Port:").color(TEXT_MUTED));
                            ui.add(
                                egui::TextEdit::singleline(&mut self.port_input)
                                    .desired_width(60.0),
                            );
                            ui.add_space(8.0);
                            ui.label(RichText::new("Pairing Key:").color(TEXT_MUTED));
                            ui.add(
                                egui::TextEdit::singleline(&mut self.secret_input)
                                    .password(!self.show_secret)
                                    .desired_width(120.0),
                            );
                            if ui
                                .small_button(if self.show_secret { "Hide" } else { "Show" })
                                .clicked()
                            {
                                self.show_secret = !self.show_secret;
                            }
                            let dirty = self.port_input != snap.config.port.to_string()
                                || self.secret_input != snap.config.secret;
                            if ui
                                .add_enabled(dirty, egui::Button::new("Apply"))
                                .clicked()
                            {
                                if let Ok(p) = self.port_input.trim().parse::<u16>() {
                                    let _ = self.engine.action_tx.send(UiAction::UpdateSettings {
                                        port: p,
                                        secret: self.secret_input.clone(),
                                    });
                                }
                            }
                        });
                    });

                    ui.add_space(10.0);

                    // 2. Discovered on LAN
                    Self::card_frame().show(ui, |ui| {
                        ui.label(RichText::new("Discovered on LAN").strong().size(14.5));
                        ui.add_space(4.0);

                        if snap.discovered.is_empty() {
                            ui.label(
                                RichText::new(
                                    "Scanning local network... Open LAN Flow on your other PC to appear here automatically.",
                                )
                                .size(12.0)
                                .color(TEXT_MUTED),
                            );
                        } else {
                            for d in &snap.discovered {
                                let already_added = snap.config.peers.iter().any(|p| {
                                    p.host == d.ip.to_string()
                                        || p.host.eq_ignore_ascii_case(&d.hostname)
                                });
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("●").color(BLUE));
                                    ui.label(RichText::new(&d.hostname).strong());
                                    ui.label(
                                        RichText::new(format!("({}:{}) · {}", d.ip, d.port, d.os))
                                            .size(12.0)
                                            .color(TEXT_MUTED),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if already_added {
                                                ui.label(RichText::new("Added").color(GREEN));
                                            } else {
                                                let edge = self
                                                    .disc_edges
                                                    .entry(d.instance_id.clone())
                                                    .or_insert(Edge::Right);
                                                if ui.button("+ Connect").clicked() {
                                                    let _ = self.engine.action_tx.send(
                                                        UiAction::AddPeer {
                                                            name: d.hostname.clone(),
                                                            host: d.ip.to_string(),
                                                            port: d.port,
                                                            edge: *edge,
                                                        },
                                                    );
                                                }
                                                egui::ComboBox::from_id_salt(format!(
                                                    "disc_edge_{}",
                                                    d.instance_id
                                                ))
                                                .width(68.0)
                                                .selected_text(edge.label())
                                                .show_ui(ui, |ui| {
                                                    for e in Edge::ALL {
                                                        ui.selectable_value(edge, e, e.label());
                                                    }
                                                });
                                            }
                                        },
                                    );
                                });
                            }
                        }
                    });

                    ui.add_space(10.0);

                    // 3. Peers (configured + inbound)
                    Self::card_frame().show(ui, |ui| {
                        ui.label(RichText::new("Peers").strong().size(14.5));
                        ui.add_space(4.0);

                        if snap.config.peers.is_empty() && snap.connected.is_empty() {
                            ui.label(
                                RichText::new("No peers configured yet. Pick a discovered PC above or add an IP below.")
                                    .size(12.0)
                                    .color(TEXT_MUTED),
                            );
                        }

                        for peer in &snap.config.peers {
                            let conn = snap
                                .connected
                                .iter()
                                .find(|c| peer_matches_connected(peer, c));
                            let (dot_col, state_str) = if !peer.enabled {
                                (TEXT_MUTED, "Disabled".to_string())
                            } else if let Some(c) = conn {
                                let rtt = c
                                    .rtt_ms
                                    .map(|ms| format!(" · {:.1} ms", ms))
                                    .unwrap_or_default();
                                (GREEN, format!("Connected{rtt}"))
                            } else {
                                (AMBER, "Connecting...".to_string())
                            };

                            ui.horizontal(|ui| {
                                ui.label(RichText::new("●").color(dot_col));
                                ui.vertical(|ui| {
                                    ui.label(RichText::new(&peer.name).strong());
                                    ui.label(
                                        RichText::new(format!(
                                            "{}:{} · {}",
                                            peer.host, peer.port, state_str
                                        ))
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                    );
                                });

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("×").on_hover_text("Remove peer").clicked()
                                        {
                                            let _ = self
                                                .engine
                                                .action_tx
                                                .send(UiAction::RemovePeer(peer.id));
                                        }
                                        let mut enabled = peer.enabled;
                                        if ui.checkbox(&mut enabled, "").changed() {
                                            let _ = self.engine.action_tx.send(
                                                UiAction::SetPeerEnabled(peer.id, enabled),
                                            );
                                        }
                                        let mut selected_edge = peer.edge;
                                        egui::ComboBox::from_id_salt(format!("peer_edge_{}", peer.id))
                                            .width(70.0)
                                            .selected_text(selected_edge.label())
                                            .show_ui(ui, |ui| {
                                                for e in Edge::ALL {
                                                    if ui
                                                        .selectable_value(
                                                            &mut selected_edge,
                                                            e,
                                                            e.label(),
                                                        )
                                                        .changed()
                                                    {
                                                        let _ = self.engine.action_tx.send(
                                                            UiAction::SetPeerEdge(peer.id, e),
                                                        );
                                                    }
                                                }
                                            });
                                    },
                                );
                            });
                            ui.add_space(4.0);
                        }

                        // Show inbound connected peers that weren't manually configured on this side
                        for c in &snap.connected {
                            let is_configured = snap
                                .config
                                .peers
                                .iter()
                                .any(|p| peer_matches_connected(p, c));
                            if !is_configured {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("●").color(GREEN));
                                    ui.label(
                                        RichText::new(format!(
                                            "{} ({}) · Inbound connected (receiving ready)",
                                            c.hostname, c.remote_ip
                                        ))
                                        .size(12.0)
                                        .color(Color32::LIGHT_GRAY),
                                    );
                                });
                            }
                        }

                        ui.separator();
                        ui.add_space(4.0);

                        // Quick manual add row
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.new_host)
                                    .hint_text("IP or hostname (e.g. 192.168.100.64)")
                                    .desired_width(210.0),
                            );
                            ui.add(
                                egui::TextEdit::singleline(&mut self.new_port)
                                    .desired_width(55.0),
                            );
                            egui::ComboBox::from_id_salt("new_peer_edge")
                                .width(68.0)
                                .selected_text(self.new_edge.label())
                                .show_ui(ui, |ui| {
                                    for e in Edge::ALL {
                                        ui.selectable_value(&mut self.new_edge, e, e.label());
                                    }
                                });
                            if ui.button("+ Add").clicked() && !self.new_host.trim().is_empty() {
                                let port = self
                                    .new_port
                                    .trim()
                                    .parse::<u16>()
                                    .unwrap_or(DEFAULT_PORT);
                                let _ = self.engine.action_tx.send(UiAction::AddPeer {
                                    name: self.new_host.trim().to_string(),
                                    host: self.new_host.trim().to_string(),
                                    port,
                                    edge: self.new_edge,
                                });
                                self.new_host.clear();
                            }
                        });
                    });

                    ui.add_space(10.0);

                    // 4. Clipboard & Mouse Controls
                    Self::card_frame().show(ui, |ui| {
                        ui.label(RichText::new("Clipboard & Input").strong().size(14.5));
                        ui.add_space(4.0);

                        let mut clip_on = snap.config.clipboard_sync;
                        if ui
                            .checkbox(&mut clip_on, "Sync Clipboard automatically (Text & PNG Images)")
                            .changed()
                        {
                            let _ = self
                                .engine
                                .action_tx
                                .send(UiAction::SetClipboardSync(clip_on));
                        }
                        ui.label(
                            RichText::new(&snap.last_clipboard_activity)
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );

                        ui.add_space(6.0);
                        let mut sens = snap.config.mouse_sensitivity as f32;
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Remote mouse speed:").color(TEXT_MUTED));
                            if ui
                                .add(
                                    egui::Slider::new(&mut sens, 0.4..=2.5)
                                        .step_by(0.05)
                                        .suffix("x"),
                                )
                                .changed()
                            {
                                let _ = self
                                    .engine
                                    .action_tx
                                    .send(UiAction::SetMouseSensitivity(sens as f64));
                            }
                        });

                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!("Input: {}  |  {}", snap.platform_status, snap.clipboard_status))
                                .size(11.0)
                                .color(TEXT_MUTED),
                        );
                        ui.label(
                            RichText::new("Emergency cursor release: Ctrl + Alt + Backspace  or  Ctrl + Shift + F12")
                                .size(11.0)
                                .color(TEXT_MUTED),
                        );
                    });

                    ui.add_space(8.0);

                    // 5. Collapsible Logs (collapsed by default to keep UI super clean)
                    egui::CollapsingHeader::new(
                        RichText::new(format!("Logs ({})", snap.logs.len())).color(TEXT_MUTED),
                    )
                    .default_open(false)
                    .show(ui, |ui| {
                        Self::card_frame().show(ui, |ui| {
                            egui::ScrollArea::vertical()
                                .max_height(150.0)
                                .stick_to_bottom(true)
                                .show(ui, |ui| {
                                    for (_, line) in &snap.logs {
                                        ui.label(
                                            RichText::new(line)
                                                .monospace()
                                                .size(11.0)
                                                .color(Color32::LIGHT_GRAY),
                                        );
                                    }
                                });
                        });
                    });
                });
            });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let _ = self.engine.action_tx.send(UiAction::Shutdown);
    }
}

pub fn run_gui(engine: EngineHandle) -> Result<(), eframe::Error> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("LAN Flow")
            .with_inner_size(Vec2::new(540.0, 620.0))
            .with_min_inner_size(Vec2::new(460.0, 480.0)),
        ..Default::default()
    };
    eframe::run_native(
        "LAN Flow",
        options,
        Box::new(|cc| Ok(Box::new(LanFlowApp::new(cc, engine)))),
    )
}
