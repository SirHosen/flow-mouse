use crate::config::{Edge, DEFAULT_PORT};
use crate::engine::{peer_matches_connected, EdgeLink, EngineHandle, KvmMode, UiAction, UiSnapshot};
use egui::{
    Align, Align2, Color32, ColorImage, CornerRadius, FontId, Frame, Layout, Margin, Pos2,
    RichText, Sense, Stroke, TextureHandle, TextureOptions, Ui, Vec2,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuiExitAction {
    Quit,
    SwitchToBackground,
}

const ICON_RGBA: &[u8] = include_bytes!("../assets/icon-64.rgba");
const ICON_SIZE: usize = 64;

// Sleek modern dark palette
const BG_DARK: Color32 = Color32::from_rgb(11, 15, 25);
const SURFACE: Color32 = Color32::from_rgb(19, 25, 39);
const SURFACE_ALT: Color32 = Color32::from_rgb(25, 33, 52);
const BORDER: Color32 = Color32::from_rgb(38, 49, 73);
const BORDER_HOVER: Color32 = Color32::from_rgb(66, 86, 126);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(241, 245, 249);
const TEXT_MUTED: Color32 = Color32::from_rgb(138, 154, 181);
const ACCENT_CYAN: Color32 = Color32::from_rgb(56, 189, 248);
const ACCENT_GREEN: Color32 = Color32::from_rgb(34, 197, 94);
const ACCENT_PURPLE: Color32 = Color32::from_rgb(168, 85, 247);
const ACCENT_AMBER: Color32 = Color32::from_rgb(245, 158, 11);
const ACCENT_RED: Color32 = Color32::from_rgb(239, 68, 68);

pub struct LanFlowApp {
    engine: EngineHandle,
    cached_snap: UiSnapshot,
    cached_rev: u64,
    switch_to_bg: Arc<AtomicBool>,
    logo_tex: Option<TextureHandle>,
    show_settings: bool,
    show_manual_ip: bool,
    port_input: String,
    secret_input: String,
    show_secret: bool,
    manual_host: String,
    manual_port: String,
    manual_edge: Edge,
    copied_at: Option<Instant>,
}

impl LanFlowApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        engine: EngineHandle,
        switch_to_bg: Arc<AtomicBool>,
    ) -> Self {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = BG_DARK;
        visuals.window_fill = SURFACE;
        visuals.extreme_bg_color = Color32::from_rgb(9, 12, 20);
        visuals.override_text_color = Some(TEXT_PRIMARY);
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
        visuals.widgets.inactive.weak_bg_fill = SURFACE_ALT;
        visuals.widgets.inactive.bg_fill = SURFACE_ALT;
        visuals.widgets.inactive.corner_radius = CornerRadius::same(8);
        visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(34, 45, 70);
        visuals.widgets.hovered.bg_fill = Color32::from_rgb(34, 45, 70);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, BORDER_HOVER);
        visuals.widgets.hovered.corner_radius = CornerRadius::same(8);
        visuals.widgets.active.weak_bg_fill = Color32::from_rgb(44, 58, 90);
        visuals.widgets.active.bg_fill = Color32::from_rgb(44, 58, 90);
        visuals.widgets.active.corner_radius = CornerRadius::same(8);
        cc.egui_ctx.set_visuals(visuals);

        let ctx_wake = cc.egui_ctx.clone();
        engine.set_ui_waker(move || ctx_wake.request_repaint());

        let logo_tex = if ICON_RGBA.len() == ICON_SIZE * ICON_SIZE * 4 {
            let img = ColorImage::from_rgba_unmultiplied([ICON_SIZE, ICON_SIZE], ICON_RGBA);
            Some(
                cc.egui_ctx
                    .load_texture("lan-flow-logo", img, TextureOptions::LINEAR),
            )
        } else {
            None
        };

        let cached_rev = engine.snapshot_rev.load(Ordering::Relaxed);
        let cached_snap = engine.snapshot.lock().unwrap().clone();
        let port_input = cached_snap.config.port.to_string();
        let secret_input = cached_snap.config.secret.clone();
        Self {
            engine,
            cached_snap,
            cached_rev,
            switch_to_bg,
            logo_tex,
            show_settings: false,
            show_manual_ip: false,
            port_input,
            secret_input,
            show_secret: false,
            manual_host: String::new(),
            manual_port: DEFAULT_PORT.to_string(),
            manual_edge: Edge::Right,
            copied_at: None,
        }
    }

    fn card() -> Frame {
        Frame::new()
            .fill(SURFACE)
            .stroke(Stroke::new(1.0_f32, BORDER))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::same(14))
    }

    fn status_dot(ui: &mut Ui, color: Color32, radius: f32) {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(radius * 2.0 + 2.0), Sense::hover());
        ui.painter().circle_filled(rect.center(), radius, color);
    }

    fn pill_badge(ui: &mut Ui, color: Color32, text: &str) {
        let bg = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 28);
        let border = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 90);
        Frame::new()
            .fill(bg)
            .stroke(Stroke::new(1.0_f32, border))
            .corner_radius(CornerRadius::same(99))
            .inner_margin(Margin::symmetric(10, 4))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    Self::status_dot(ui, color, 4.0);
                    ui.label(RichText::new(text).size(12.0).strong().color(color));
                });
            });
    }

    fn toggle_switch(ui: &mut Ui, on: &mut bool) -> bool {
        let desired_size = Vec2::new(40.0, 22.0);
        let (rect, mut response) = ui.allocate_exact_size(desired_size, Sense::click());
        if response.clicked() {
            *on = !*on;
            response.mark_changed();
        }
        let how_on = ui.ctx().animate_bool_responsive(response.id, *on);
        let bg = if *on { ACCENT_GREEN } else { SURFACE_ALT };
        let stroke = if *on {
            Stroke::new(1.0_f32, ACCENT_GREEN)
        } else {
            Stroke::new(1.0_f32, BORDER_HOVER)
        };
        let radius = rect.height() * 0.5;
        ui.painter().rect(rect, radius, bg, stroke, egui::StrokeKind::Inside);
        let knob_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), how_on);
        let center = Pos2::new(knob_x, rect.center().y);
        ui.painter()
            .circle_filled(center, radius - 3.0, Color32::WHITE);
        response.changed()
    }

    fn render_header(&mut self, ui: &mut Ui, snap: &UiSnapshot) {
        ui.horizontal(|ui| {
            if let Some(tex) = &self.logo_tex {
                ui.add(egui::Image::new((tex.id(), Vec2::splat(36.0))));
                ui.add_space(4.0);
            }
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.label(
                    RichText::new("LAN Flow")
                        .size(19.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.label(
                    RichText::new(format!("{} · {}", snap.local_hostname, snap.local_os))
                        .size(11.5)
                        .color(TEXT_MUTED),
                );
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let settings_label = if self.show_settings { "Back" } else { "Settings" };
                if ui
                    .add(
                        egui::Button::new(RichText::new(settings_label).size(12.0))
                            .min_size(Vec2::new(62.0, 28.0)),
                    )
                    .clicked()
                {
                    self.show_settings = !self.show_settings;
                }

                let bg_tip = if cfg!(target_os = "windows") {
                    "Hide window to System Tray (~6 MB RAM, zero GPU). Click tray icon to reopen."
                } else {
                    "Close GPU window & keep running in background (~6 MB RAM). Open LAN Flow again anytime to show UI."
                };
                if ui
                    .add(
                        egui::Button::new(RichText::new("Hide").size(12.0))
                            .min_size(Vec2::new(48.0, 28.0)),
                    )
                    .on_hover_text(bg_tip)
                    .clicked()
                {
                    self.switch_to_bg.store(true, Ordering::SeqCst);
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }

                if !matches!(snap.mode, KvmMode::Idle) {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("Release").size(12.0).strong().color(Color32::WHITE),
                            )
                            .fill(ACCENT_RED)
                            .min_size(Vec2::new(64.0, 28.0)),
                        )
                        .clicked()
                    {
                        let _ = self.engine.action_tx.send(UiAction::ForceRelease);
                    }
                }

                let (color, text) = match &snap.mode {
                    KvmMode::Idle => {
                        if !snap.connected.is_empty() {
                            (ACCENT_GREEN, "Connected".to_string())
                        } else {
                            (ACCENT_AMBER, "Ready".to_string())
                        }
                    }
                    KvmMode::Capturing { peer_name, .. } => {
                        (ACCENT_CYAN, format!("Controlling {peer_name}"))
                    }
                    KvmMode::KeyboardCapture { peer_name, .. } => {
                        (ACCENT_CYAN, format!("Keys -> {peer_name}"))
                    }
                    KvmMode::Emulating { peer_name, .. } => {
                        (ACCENT_PURPLE, format!("From {peer_name}"))
                    }
                };
                Self::pill_badge(ui, color, &text);
            });
        });
    }

    /// Interactive visual desk layout showing This PC in the center and connected/available
    /// peer slots around it (Top, Left, Right, Bottom).
    fn render_desk_map(&mut self, ui: &mut Ui, snap: &UiSnapshot) {
        Self::card().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Screen Layout").size(13.5).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let hint = if snap.edge_links.is_empty() {
                        "Pick a device below to link"
                    } else {
                        "Move cursor across the highlighted edge"
                    };
                    ui.label(RichText::new(hint).size(11.5).color(TEXT_MUTED));
                });
            });

            ui.add_space(10.0);

            let avail_w = ui.available_width();
            let map_w = avail_w.min(540.0);
            let outer_pad = ((avail_w - map_w) * 0.5).max(0.0);
            let center_w = (map_w * 0.34).clamp(124.0, 162.0);
            let side_w = ((map_w - center_w - 28.0) / 2.0).max(90.0);
            let top_w = center_w;

            // Choose a primary target peer when clicking an empty edge slot to reposition easily
            let movable_peer = snap
                .config
                .peers
                .first()
                .map(|p| (p.name.clone(), p.host.clone(), p.port))
                .or_else(|| {
                    snap.discovered
                        .first()
                        .map(|d| (d.hostname.clone(), d.ip.to_string(), d.port))
                });

            // TOP SLOT
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let pad = outer_pad + ((map_w - top_w) * 0.5).max(0.0);
                ui.add_space(pad);
                self.render_edge_slot(
                    ui,
                    Edge::Top,
                    Vec2::new(top_w, 46.0),
                    snap.edge_links.get(&Edge::Top),
                    movable_peer.as_ref(),
                );
            });

            ui.add_space(8.0);

            // MIDDLE ROW: LEFT | THIS PC | RIGHT
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                if outer_pad > 0.0 {
                    ui.add_space(outer_pad);
                }
                self.render_edge_slot(
                    ui,
                    Edge::Left,
                    Vec2::new(side_w, 84.0),
                    snap.edge_links.get(&Edge::Left),
                    movable_peer.as_ref(),
                );
                ui.add_space(14.0);

                // Center card: THIS PC (click to copy IP)
                let (rect, resp) =
                    ui.allocate_exact_size(Vec2::new(center_w, 84.0), Sense::click());
                let stroke_col = if resp.hovered() {
                    ACCENT_CYAN
                } else {
                    Color32::from_rgba_unmultiplied(56, 189, 248, 130)
                };
                ui.painter().rect(
                    rect,
                    CornerRadius::same(12),
                    Color32::from_rgb(19, 34, 54),
                    Stroke::new(1.5_f32, stroke_col),
                    egui::StrokeKind::Inside,
                );
                let p = ui.painter();
                p.text(
                    Pos2::new(rect.center().x, rect.top() + 22.0),
                    Align2::CENTER_CENTER,
                    "This PC",
                    FontId::proportional(13.5),
                    TEXT_PRIMARY,
                );
                p.text(
                    Pos2::new(rect.center().x, rect.center().y + 2.0),
                    Align2::CENTER_CENTER,
                    truncate_str(&snap.local_hostname, 16),
                    FontId::proportional(11.5),
                    ACCENT_CYAN,
                );
                let copied = self
                    .copied_at
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(2));
                let ip_txt = if copied {
                    "IP copied!".to_string()
                } else {
                    snap.local_ip.clone()
                };
                p.text(
                    Pos2::new(rect.center().x, rect.bottom() - 18.0),
                    Align2::CENTER_CENTER,
                    ip_txt,
                    FontId::monospace(10.5),
                    if copied { ACCENT_GREEN } else { TEXT_MUTED },
                );
                if resp.on_hover_text("Click to copy your LAN IP").clicked() {
                    ui.ctx().copy_text(snap.local_ip.clone());
                    self.copied_at = Some(Instant::now());
                }

                ui.add_space(14.0);
                self.render_edge_slot(
                    ui,
                    Edge::Right,
                    Vec2::new(side_w, 84.0),
                    snap.edge_links.get(&Edge::Right),
                    movable_peer.as_ref(),
                );
            });

            ui.add_space(8.0);

            // BOTTOM SLOT
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let pad = outer_pad + ((map_w - top_w) * 0.5).max(0.0);
                ui.add_space(pad);
                self.render_edge_slot(
                    ui,
                    Edge::Bottom,
                    Vec2::new(top_w, 46.0),
                    snap.edge_links.get(&Edge::Bottom),
                    movable_peer.as_ref(),
                );
            });
        });
    }

    fn render_listen_warning(&self, ui: &mut Ui, snap: &UiSnapshot) {
        let msg = snap
            .listen_error
            .as_deref()
            .or(snap.discovery_status.bind_warning.as_deref());
        let Some(warning) = msg else {
            return;
        };
        let fill = Color32::from_rgb(56, 26, 22);
        let stroke = Stroke::new(1.0_f32, ACCENT_RED);
        Frame::new()
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    Self::status_dot(ui, ACCENT_RED, 4.5);
                    ui.label(
                        RichText::new(warning)
                            .size(11.5)
                            .color(Color32::from_rgb(254, 202, 202)),
                    );
                });
            });
        ui.add_space(10.0);
    }

    fn short_edge_error(err: &str) -> &'static str {
        if err.contains("Wrong Pairing Key") {
            "Wrong Key"
        } else if err.contains("Not running") {
            "Port Closed"
        } else if err.contains("No response") {
            "No Response"
        } else if err.contains("unreachable") {
            "Unreachable"
        } else if err.contains("not found") {
            "Host Not Found"
        } else if err.contains("same PC") {
            "Same PC"
        } else {
            "Failed"
        }
    }

    fn first_free_edge(snap: &UiSnapshot) -> Edge {
        for e in [Edge::Right, Edge::Left, Edge::Top, Edge::Bottom] {
            if !snap.edge_links.contains_key(&e) {
                return e;
            }
        }
        Edge::Right
    }

    #[cfg(target_os = "windows")]
    fn trigger_windows_firewall_fix(port: u16, discovery_port: u16) {
        let inner = format!(
            "netsh advfirewall firewall delete rule name=LANFlowTCP & \
             netsh advfirewall firewall delete rule name=LANFlowUDP & \
             netsh advfirewall firewall add rule name=LANFlowTCP dir=in action=allow protocol=TCP localport={port} profile=any & \
             netsh advfirewall firewall add rule name=LANFlowUDP dir=in action=allow protocol=UDP localport={discovery_port} profile=any"
        );
        let cmd = format!("Start-Process cmd -Verb RunAs -ArgumentList '/c {inner}'");
        let _ = std::process::Command::new("powershell")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &cmd])
            .spawn();
    }

    fn render_edge_slot(
        &mut self,
        ui: &mut Ui,
        edge: Edge,
        size: Vec2,
        link: Option<&EdgeLink>,
        movable_peer: Option<&(String, String, u16)>,
    ) {
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
        let p = ui.painter();

        if let Some(l) = link {
            let status = if l.connected {
                if let Some(ms) = l.rtt_ms {
                    format!("2-Way · {:.1} ms", ms)
                } else {
                    "2-Way Ready".to_string()
                }
            } else if let Some(err) = &l.error {
                Self::short_edge_error(err).to_string()
            } else {
                "Connecting...".to_string()
            };
            let accent = if l.connected {
                ACCENT_GREEN
            } else if l.error.is_some() {
                ACCENT_RED
            } else {
                ACCENT_AMBER
            };
            let fill = if l.connected {
                Color32::from_rgb(17, 42, 34)
            } else if l.error.is_some() {
                Color32::from_rgb(46, 20, 22)
            } else {
                Color32::from_rgb(42, 34, 18)
            };
            p.rect(
                rect,
                CornerRadius::same(12),
                fill,
                Stroke::new(1.5_f32, accent),
                egui::StrokeKind::Inside,
            );

            if size.y >= 64.0 {
                p.text(
                    Pos2::new(rect.center().x, rect.top() + 24.0),
                    Align2::CENTER_CENTER,
                    truncate_str(&l.name, 14),
                    FontId::proportional(12.5),
                    TEXT_PRIMARY,
                );
                p.text(
                    Pos2::new(rect.center().x, rect.center().y + 4.0),
                    Align2::CENTER_CENTER,
                    status,
                    FontId::proportional(11.0),
                    accent,
                );
                let sub = if l.auto_mirrored {
                    "Auto-linked".to_string()
                } else {
                    l.os.clone().unwrap_or_else(|| edge.label().to_string())
                };
                p.text(
                    Pos2::new(rect.center().x, rect.bottom() - 16.0),
                    Align2::CENTER_CENTER,
                    sub,
                    FontId::proportional(10.0),
                    TEXT_MUTED,
                );
            } else {
                p.text(
                    Pos2::new(rect.center().x, rect.center().y - 7.0),
                    Align2::CENTER_CENTER,
                    truncate_str(&l.name, 16),
                    FontId::proportional(12.0),
                    TEXT_PRIMARY,
                );
                p.text(
                    Pos2::new(rect.center().x, rect.center().y + 9.0),
                    Align2::CENTER_CENTER,
                    status,
                    FontId::proportional(10.5),
                    accent,
                );
            }

            if let Some(pid) = l.peer_id {
                if resp.on_hover_text("Click to disconnect this side").clicked() {
                    let _ = self.engine.action_tx.send(UiAction::RemovePeer(pid));
                }
            } else {
                resp.on_hover_text("Automatically linked by peer (2-way active)");
            }
        } else {
            let hovered = resp.hovered() && movable_peer.is_some();
            let fill = if hovered {
                Color32::from_rgb(24, 34, 54)
            } else {
                Color32::from_rgb(15, 20, 32)
            };
            let stroke_col = if hovered { ACCENT_CYAN } else { BORDER };
            p.rect(
                rect,
                CornerRadius::same(12),
                fill,
                Stroke::new(1.0_f32, stroke_col),
                egui::StrokeKind::Inside,
            );
            let label = match edge {
                Edge::Left => "< Left",
                Edge::Right => "Right >",
                Edge::Top => "Top",
                Edge::Bottom => "Bottom",
            };
            p.text(
                rect.center(),
                Align2::CENTER_CENTER,
                label,
                FontId::proportional(11.5),
                if hovered { ACCENT_CYAN } else { TEXT_MUTED },
            );

            if let Some((name, host, port)) = movable_peer {
                if resp
                    .on_hover_text(format!("Click to place {name} on {edge} edge"))
                    .clicked()
                {
                    let _ = self.engine.action_tx.send(UiAction::QuickConnect {
                        name: name.clone(),
                        host: host.clone(),
                        port: *port,
                        edge,
                    });
                }
            }
        }
    }

    fn render_nearby_devices(&mut self, ui: &mut Ui, snap: &UiSnapshot) {
        let default_edge = Self::first_free_edge(snap);
        Self::card().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Nearby Devices").size(13.5).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let lbl = if self.show_manual_ip {
                        "Hide IP"
                    } else {
                        "+ Enter IP"
                    };
                    if ui.small_button(lbl).clicked() {
                        self.show_manual_ip = !self.show_manual_ip;
                    }

                    let scanning = snap.discovery_status.scanning;
                    let scan_btn = egui::Button::new(
                        RichText::new(if scanning { "Scanning..." } else { "Scan" }).size(11.5),
                    );
                    if ui.add_enabled(!scanning, scan_btn).clicked() {
                        let _ = self.engine.action_tx.send(UiAction::ScanNow);
                    }
                });
            });

            // Concise scan status subtitle so users always know which subnet was checked.
            let subnet_info = if snap.discovery_status.subnets.is_empty() {
                "detecting LAN".to_string()
            } else {
                snap.discovery_status.subnets.join(", ")
            };
            let scan_summary = if snap.discovery_status.scanning {
                format!("Scanning {subnet_info} (TCP {} + UDP {})...", snap.config.port, snap.config.discovery_port)
            } else if let Some(done) = snap.discovery_status.last_scan_done {
                let secs = done.elapsed().as_secs();
                let found = snap.discovered.len();
                let found_txt = if found == 0 {
                    "no other PC found yet".to_string()
                } else if found == 1 {
                    "1 device found — click it to connect".to_string()
                } else {
                    format!("{found} devices found — click one to connect")
                };
                format!("{subnet_info} · {found_txt} ({secs}s ago)")
            } else {
                format!("{subnet_info} · ready to scan")
            };
            ui.label(RichText::new(scan_summary).size(11.0).color(TEXT_MUTED));

            ui.add_space(6.0);

            if snap.discovered.is_empty() && snap.config.peers.is_empty() && snap.connected.is_empty()
            {
                ui.vertical_centered(|ui| {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(if snap.discovery_status.scanning {
                            "Scanning your Wi-Fi / LAN for another PC..."
                        } else {
                            "No other PC running LAN Flow found yet"
                        })
                        .size(13.0)
                        .color(TEXT_PRIMARY),
                    );
                    ui.label(
                        RichText::new(format!(
                            "Open LAN Flow on both PCs on the same Wi-Fi (allow TCP {} & UDP {} in Firewall).",
                            snap.config.port, snap.config.discovery_port
                        ))
                        .size(11.2)
                        .color(TEXT_MUTED),
                    );
                    #[cfg(target_os = "windows")]
                    {
                        ui.add_space(6.0);
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Allow in Windows Firewall")
                                        .size(11.5)
                                        .color(Color32::WHITE),
                                )
                                .fill(ACCENT_CYAN),
                            )
                            .clicked()
                        {
                            Self::trigger_windows_firewall_fix(
                                snap.config.port,
                                snap.config.discovery_port,
                            );
                        }
                    }
                    ui.add_space(4.0);
                });
            }

            // Show all auto-discovered peers on LAN — click the card directly to connect,
            // or pick `< Left` / `Right >` explicitly.
            for d in &snap.discovered {
                let linked_edge = snap
                    .edge_links
                    .iter()
                    .find(|(_, l)| {
                        l.host == d.ip.to_string() || l.name.eq_ignore_ascii_case(&d.hostname)
                    })
                    .map(|(e, l)| (*e, l.connected));

                let card_resp = Frame::new()
                    .fill(SURFACE_ALT)
                    .stroke(Stroke::new(
                        1.0_f32,
                        match linked_edge {
                            Some((_, true)) => ACCENT_GREEN,
                            Some((_, false)) => ACCENT_AMBER,
                            None => BORDER,
                        },
                    ))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let dot = match linked_edge {
                                Some((_, true)) => ACCENT_GREEN,
                                Some((_, false)) => ACCENT_AMBER,
                                None => ACCENT_CYAN,
                            };
                            Self::status_dot(ui, dot, 4.5);
                            let info_resp = ui
                                .vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 1.0;
                                    ui.label(RichText::new(&d.hostname).strong().size(13.0));
                                    let status_txt = match linked_edge {
                                        Some((e, true)) => {
                                            format!("{} · {} · Connected ({e})", d.os, d.ip)
                                        }
                                        Some((e, false)) => {
                                            format!("{} · {} · Connecting ({e})...", d.os, d.ip)
                                        }
                                        None => {
                                            format!("{} · {} · Click to connect", d.os, d.ip)
                                        }
                                    };
                                    ui.label(
                                        RichText::new(status_txt).size(11.0).color(TEXT_MUTED),
                                    );
                                })
                                .response
                                .interact(Sense::click());
                            if info_resp
                                .on_hover_text(format!(
                                    "Click to connect {} on {} edge",
                                    d.hostname,
                                    linked_edge.map(|(e, _)| e).unwrap_or(default_edge)
                                ))
                                .clicked()
                            {
                                let target_edge =
                                    linked_edge.map(|(e, _)| e).unwrap_or(default_edge);
                                let _ = self.engine.action_tx.send(UiAction::QuickConnect {
                                    name: d.hostname.clone(),
                                    host: d.ip.to_string(),
                                    port: d.port,
                                    edge: target_edge,
                                });
                            }

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let mk_btn = |ui: &mut Ui, edge: Edge, label: &str| {
                                    let active = linked_edge.is_some_and(|(e, _)| e == edge);
                                    let btn = if active {
                                        egui::Button::new(
                                            RichText::new(label)
                                                .size(11.5)
                                                .strong()
                                                .color(Color32::WHITE),
                                        )
                                        .fill(ACCENT_GREEN)
                                    } else {
                                        egui::Button::new(RichText::new(label).size(11.5))
                                    };
                                    ui.add(btn.min_size(Vec2::new(62.0, 26.0))).clicked()
                                };

                                if mk_btn(ui, Edge::Right, "Right >") {
                                    let _ = self.engine.action_tx.send(UiAction::QuickConnect {
                                        name: d.hostname.clone(),
                                        host: d.ip.to_string(),
                                        port: d.port,
                                        edge: Edge::Right,
                                    });
                                }
                                if mk_btn(ui, Edge::Left, "< Left") {
                                    let _ = self.engine.action_tx.send(UiAction::QuickConnect {
                                        name: d.hostname.clone(),
                                        host: d.ip.to_string(),
                                        port: d.port,
                                        edge: Edge::Left,
                                    });
                                }
                            });
                        });
                    })
                    .response;
                let _ = card_resp;
                ui.add_space(4.0);
            }

            // Show manually added peers separately labeled as "Manual IP" so they are never
            // mistaken for live auto-discovered devices.
            for p in &snap.config.peers {
                let in_disc = snap.discovered.iter().any(|d| {
                    d.ip.to_string() == p.host || d.hostname.eq_ignore_ascii_case(&p.name)
                });
                if in_disc {
                    continue;
                }
                let conn = snap
                    .connected
                    .iter()
                    .find(|c| peer_matches_connected(p, c));
                let has_err = snap.peer_errors.contains_key(&p.id);
                let dot = if !p.enabled {
                    TEXT_MUTED
                } else if conn.is_some() {
                    ACCENT_GREEN
                } else if has_err {
                    ACCENT_RED
                } else {
                    ACCENT_AMBER
                };

                Frame::new()
                    .fill(SURFACE_ALT)
                    .stroke(Stroke::new(1.0_f32, BORDER))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            Self::status_dot(ui, dot, 4.5);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.label(
                                    RichText::new(format!("{} (Manual IP)", p.name))
                                        .strong()
                                        .size(13.0),
                                );
                                let (st, st_color) = if !p.enabled {
                                    ("Paused".to_string(), TEXT_MUTED)
                                } else if let Some(c) = conn {
                                    (
                                        format!(
                                            "Connected ({}) · {}",
                                            p.edge,
                                            c.rtt_ms
                                                .map(|ms| format!("{ms:.1} ms"))
                                                .unwrap_or_else(|| "Ready".into())
                                        ),
                                        ACCENT_GREEN,
                                    )
                                } else if let Some(err) = snap.peer_errors.get(&p.id) {
                                    (err.clone(), Color32::from_rgb(252, 165, 165))
                                } else {
                                    (format!("Connecting to {}...", p.host), TEXT_MUTED)
                                };
                                ui.label(RichText::new(st).size(11.0).color(st_color));
                            });

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("×").on_hover_text("Remove").clicked() {
                                    let _ = self.engine.action_tx.send(UiAction::RemovePeer(p.id));
                                }
                                let mut on = p.enabled;
                                if Self::toggle_switch(ui, &mut on) {
                                    let _ = self
                                        .engine
                                        .action_tx
                                        .send(UiAction::SetPeerEnabled(p.id, on));
                                }
                            });
                        });
                    });
                ui.add_space(4.0);
            }

            // Optional collapsible manual IP entry (hidden by default to keep UI clean)
            if self.show_manual_ip {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let edit_resp = ui.add(
                        egui::TextEdit::singleline(&mut self.manual_host)
                            .hint_text("Other PC IP (e.g. 192.168.100.64)")
                            .desired_width(195.0),
                    );
                    let enter_pressed = edit_resp.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    egui::ComboBox::from_id_salt("quick_manual_edge")
                        .width(68.0)
                        .selected_text(self.manual_edge.label())
                        .show_ui(ui, |ui| {
                            for e in Edge::ALL {
                                ui.selectable_value(&mut self.manual_edge, e, e.label());
                            }
                        });
                    let btn_clicked = ui
                        .add(
                            egui::Button::new(
                                RichText::new("Connect").color(Color32::WHITE).strong(),
                            )
                            .fill(ACCENT_CYAN),
                        )
                        .clicked();
                    if (btn_clicked || enter_pressed) && !self.manual_host.trim().is_empty() {
                        let port = self
                            .manual_port
                            .trim()
                            .parse::<u16>()
                            .unwrap_or(DEFAULT_PORT);
                        let _ = self.engine.action_tx.send(UiAction::QuickConnect {
                            name: self.manual_host.trim().to_string(),
                            host: self.manual_host.trim().to_string(),
                            port,
                            edge: self.manual_edge,
                        });
                        self.manual_host.clear();
                        self.show_manual_ip = false;
                    }
                });
            }
        });
    }

    fn render_clipboard_strip(&mut self, ui: &mut Ui, snap: &UiSnapshot) {
        Self::card().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new("Shared Clipboard").size(13.5).strong());
                    ui.label(
                        RichText::new(&snap.last_clipboard_activity)
                            .size(11.5)
                            .color(TEXT_MUTED),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let mut clip = snap.config.clipboard_sync;
                    if Self::toggle_switch(ui, &mut clip) {
                        let _ = self.engine.action_tx.send(UiAction::SetClipboardSync(clip));
                    }
                });
            });
        });
    }

    fn render_settings(&mut self, ui: &mut Ui, snap: &UiSnapshot) {
        // Mouse speed & split keyboard
        Self::card().show(ui, |ui| {
            ui.label(RichText::new("Input & Devices").size(13.5).strong());
            ui.add_space(6.0);
            let mut sens = snap.config.mouse_sensitivity as f32;
            ui.horizontal(|ui| {
                ui.label(RichText::new("Remote cursor speed:").size(12.0).color(TEXT_MUTED));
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
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(RichText::new("Split Keyboard Follow").size(12.5).strong());
                    ui.label(
                        RichText::new(
                            "Turn on if mouse is on one PC and keyboard is on the other PC",
                        )
                        .size(11.0)
                        .color(TEXT_MUTED),
                    );
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let mut split = snap.config.split_keyboard;
                    if Self::toggle_switch(ui, &mut split) {
                        let _ = self
                            .engine
                            .action_tx
                            .send(UiAction::SetSplitKeyboard(split));
                    }
                });
            });
        });

        ui.add_space(10.0);

        // Network & Pairing Key
        Self::card().show(ui, |ui| {
            ui.label(RichText::new("Network & Security").size(13.5).strong());
            ui.label(
                RichText::new("Both PCs must use the same Pairing Key (encrypted with AES-256-GCM).")
                    .size(11.5)
                    .color(TEXT_MUTED),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Port:").size(12.0).color(TEXT_MUTED));
                ui.add(egui::TextEdit::singleline(&mut self.port_input).desired_width(64.0));
                ui.add_space(8.0);
                ui.label(RichText::new("Key:").size(12.0).color(TEXT_MUTED));
                ui.add(
                    egui::TextEdit::singleline(&mut self.secret_input)
                        .password(!self.show_secret)
                        .desired_width(130.0),
                );
                if ui
                    .small_button(if self.show_secret { "Hide" } else { "Show" })
                    .clicked()
                {
                    self.show_secret = !self.show_secret;
                }
                let dirty = self.port_input != snap.config.port.to_string()
                    || self.secret_input != snap.config.secret;
                if ui.add_enabled(dirty, egui::Button::new("Save")).clicked() {
                    if let Ok(p) = self.port_input.trim().parse::<u16>() {
                        let _ = self.engine.action_tx.send(UiAction::UpdateSettings {
                            port: p,
                            secret: self.secret_input.clone(),
                        });
                    }
                }
            });
            #[cfg(target_os = "windows")]
            {
                ui.add_space(8.0);
                if ui.button("Allow LAN Flow in Windows Firewall").clicked() {
                    Self::trigger_windows_firewall_fix(
                        snap.config.port,
                        snap.config.discovery_port,
                    );
                }
            }
        });

        ui.add_space(10.0);

        // Saved peers management
        if !snap.config.peers.is_empty() {
            Self::card().show(ui, |ui| {
                ui.label(RichText::new("Saved Devices").size(13.5).strong());
                ui.add_space(6.0);
                for peer in &snap.config.peers {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&peer.name).strong().size(12.5));
                        ui.label(
                            RichText::new(format!("({}:{})", peer.host, peer.port))
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("Remove").clicked() {
                                let _ = self.engine.action_tx.send(UiAction::RemovePeer(peer.id));
                            }
                            let mut selected_edge = peer.edge;
                            egui::ComboBox::from_id_salt(format!("cfg_edge_{}", peer.id))
                                .width(68.0)
                                .selected_text(selected_edge.label())
                                .show_ui(ui, |ui| {
                                    for e in Edge::ALL {
                                        if ui
                                            .selectable_value(&mut selected_edge, e, e.label())
                                            .changed()
                                        {
                                            let _ = self
                                                .engine
                                                .action_tx
                                                .send(UiAction::SetPeerEdge(peer.id, e));
                                        }
                                    }
                                });
                        });
                    });
                }
            });
            ui.add_space(10.0);
        }

        // System status & activity logs
        Self::card().show(ui, |ui| {
            ui.label(RichText::new("Diagnostics & Logs").size(13.5).strong());
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!("Input: {}", snap.platform_status))
                    .size(11.5)
                    .color(TEXT_MUTED),
            );
            ui.label(
                RichText::new(format!("Clipboard: {}", snap.clipboard_status))
                    .size(11.5)
                    .color(TEXT_MUTED),
            );
            ui.add_space(6.0);
            Frame::new()
                .fill(BG_DARK)
                .stroke(Stroke::new(1.0_f32, BORDER))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::same(8))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(150.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for (_, line) in &snap.logs {
                                ui.label(
                                    RichText::new(line)
                                        .monospace()
                                        .size(10.5)
                                        .color(Color32::from_rgb(176, 190, 212)),
                                );
                            }
                        });
                });
        });
    }
}

impl eframe::App for LanFlowApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Event-driven updates via EngineHandle::set_ui_waker; gentle 2s tick only when visible
        // to refresh relative timestamps ("Xs ago") while keeping idle CPU near 0%.
        if !ctx.input(|i| i.viewport().minimized.unwrap_or(false)) {
            ctx.request_repaint_after(Duration::from_secs(2));
        }

        let rev = self.engine.snapshot_rev.load(Ordering::Relaxed);
        if rev != self.cached_rev {
            self.cached_snap = self.engine.snapshot.lock().unwrap().clone();
            self.cached_rev = rev;
        }
        let snap = self.cached_snap.clone();

        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG_DARK).inner_margin(Margin::same(16)))
            .show(ctx, |ui| {
                self.render_header(ui, &snap);
                ui.add_space(12.0);
                self.render_listen_warning(ui, &snap);

                egui::ScrollArea::vertical().show(ui, |ui| {
                    if self.show_settings {
                        self.render_settings(ui, &snap);
                    } else {
                        self.render_desk_map(ui, &snap);
                        ui.add_space(10.0);
                        self.render_nearby_devices(ui, &snap);
                        ui.add_space(10.0);
                        self.render_clipboard_strip(ui, &snap);
                    }

                    ui.add_space(10.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(
                                "Tip: Click 'Hide' to run ultra-light in background (~6 MB RAM, zero GPU)",
                            )
                            .size(11.0)
                            .color(TEXT_MUTED),
                        );
                    });
                });
            });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let _ = self.engine.action_tx.send(UiAction::Shutdown);
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(2)).collect();
        out.push_str("..");
        out
    }
}

pub fn run_gui(engine: EngineHandle) -> Result<GuiExitAction, eframe::Error> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("LAN Flow")
        .with_inner_size(Vec2::new(470.0, 580.0))
        .with_min_inner_size(Vec2::new(430.0, 500.0));

    if ICON_RGBA.len() == ICON_SIZE * ICON_SIZE * 4 {
        viewport = viewport.with_icon(egui::IconData {
            rgba: ICON_RGBA.to_vec(),
            width: ICON_SIZE as u32,
            height: ICON_SIZE as u32,
        });
    }

    let switch_to_bg = Arc::new(AtomicBool::new(false));
    let switch_clone = switch_to_bg.clone();

    let options = eframe::NativeOptions {
        viewport,
        // Disable 4x MSAA & depth/stencil buffers to shrink GPU framebuffer RAM ~4x
        // (egui already anti-aliases all shapes and text cleanly in tessellation).
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        // Disable EGL VSync on Linux Wayland so off-workspace/occluded windows
        // never block inside eglSwapBuffers waiting for compositor frame callbacks
        // (prevents Hyprland "Application Not Responding" dialogs).
        vsync: !cfg!(target_os = "linux"),
        ..Default::default()
    };
    eframe::run_native(
        "LAN Flow",
        options,
        Box::new(move |cc| Ok(Box::new(LanFlowApp::new(cc, engine, switch_clone)))),
    )?;

    if switch_to_bg.load(Ordering::SeqCst) {
        Ok(GuiExitAction::SwitchToBackground)
    } else {
        Ok(GuiExitAction::Quit)
    }
}
