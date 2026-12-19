use crate::config::Edge;
use crate::keymap::{
    is_emergency_release, is_modifier_evdev, KEY_CAPSLOCK, KEY_LEFTALT, KEY_LEFTCTRL, KEY_LEFTMETA,
    KEY_LEFTSHIFT, KEY_NUMLOCK, KEY_RIGHTALT, KEY_RIGHTCTRL, KEY_RIGHTMETA, KEY_RIGHTSHIFT,
};
use crate::platform::{PlatformCommand, PlatformEvent, PlatformHandle};
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use wayland_client::backend::ObjectId;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm,
    wl_shm_pool, wl_surface,
};
use wayland_client::{delegate_noop, Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1, zwp_keyboard_shortcuts_inhibitor_v1,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_locked_pointer_v1, zwp_pointer_constraints_v1,
};
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1, zwp_relative_pointer_v1,
};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1, zwp_virtual_keyboard_v1,
};
use wayland_protocols_wlr::layer_shell::v1::client::{zwlr_layer_shell_v1, zwlr_layer_surface_v1};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1, zwlr_virtual_pointer_v1,
};

struct OutputInfo {
    output: wl_output::WlOutput,
    xdg_output: Option<zxdg_output_v1::ZxdgOutputV1>,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    scale: i32,
}

struct BarrierSurface {
    surface: wl_surface::WlSurface,
    layer_surface: zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
    buffer: Option<wl_buffer::WlBuffer>,
    width: u32,
    height: u32,
}

struct ActiveCapture {
    edge: Edge,
    locked_pointer: Option<zwp_locked_pointer_v1::ZwpLockedPointerV1>,
    relative_pointer: Option<zwp_relative_pointer_v1::ZwpRelativePointerV1>,
    shortcuts_inhibitor: Option<zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1>,
}

struct WaylandState {
    event_tx: mpsc::UnboundedSender<PlatformEvent>,
    start_time: Instant,

    // Bound globals
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    seat: Option<wl_seat::WlSeat>,
    layer_shell: Option<zwlr_layer_shell_v1::ZwlrLayerShellV1>,
    pointer_constraints: Option<zwp_pointer_constraints_v1::ZwpPointerConstraintsV1>,
    relative_pointer_mgr: Option<zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1>,
    shortcuts_inhibit_mgr:
        Option<zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1>,
    virtual_pointer_mgr: Option<zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1>,
    virtual_keyboard_mgr: Option<zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1>,
    xdg_output_mgr: Option<zxdg_output_manager_v1::ZxdgOutputManagerV1>,

    // Seat devices
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,

    // Outputs
    outputs: HashMap<ObjectId, OutputInfo>,
    xdg_to_output: HashMap<ObjectId, ObjectId>,

    // Barriers
    active_edges: Vec<Edge>,
    barriers: HashMap<Edge, BarrierSurface>,
    surface_to_edge: HashMap<ObjectId, Edge>,

    // Capture state
    capture: Option<ActiveCapture>,
    kb_only_capture: bool,
    kb_only_edge: Option<Edge>,
    kb_only_inhibitor: Option<zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1>,
    captured_keys: HashSet<u32>,
    capture_mods_depressed: u32,
    last_release_at: Instant,
    scroll_v120: i32,
    scroll_h120: i32,
    scroll_v_cont: f64,
    scroll_h_cont: f64,

    // Emulation state
    virtual_pointer: Option<zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1>,
    virtual_keyboard: Option<zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1>,
    keymap_bytes: Option<Vec<u8>>,
    keymap_uploaded: bool,
    emul_active: bool,
    emul_entry_edge: Edge,
    emul_barrier_edge: Option<Edge>,
    emul_on_entry_barrier: Option<f32>,
    emul_pushback_accum: f64,
    emul_started_at: Instant,
    emul_x: f64,
    emul_y: f64,
    emul_pressed_keys: HashSet<u32>,
    emul_pressed_buttons: HashSet<u32>,
    emul_locked_mods: u32,
}

impl WaylandState {
    fn new(event_tx: mpsc::UnboundedSender<PlatformEvent>) -> Self {
        Self {
            event_tx,
            start_time: Instant::now(),
            compositor: None,
            shm: None,
            seat: None,
            layer_shell: None,
            pointer_constraints: None,
            relative_pointer_mgr: None,
            shortcuts_inhibit_mgr: None,
            virtual_pointer_mgr: None,
            virtual_keyboard_mgr: None,
            xdg_output_mgr: None,
            pointer: None,
            keyboard: None,
            outputs: HashMap::new(),
            xdg_to_output: HashMap::new(),
            active_edges: Vec::new(),
            barriers: HashMap::new(),
            surface_to_edge: HashMap::new(),
            capture: None,
            kb_only_capture: false,
            kb_only_edge: None,
            kb_only_inhibitor: None,
            captured_keys: HashSet::new(),
            capture_mods_depressed: 0,
            last_release_at: Instant::now() - Duration::from_secs(5),
            scroll_v120: 0,
            scroll_h120: 0,
            scroll_v_cont: 0.0,
            scroll_h_cont: 0.0,
            virtual_pointer: None,
            virtual_keyboard: None,
            keymap_bytes: None,
            keymap_uploaded: false,
            emul_active: false,
            emul_entry_edge: Edge::Left,
            emul_barrier_edge: None,
            emul_on_entry_barrier: None,
            emul_pushback_accum: 0.0,
            emul_started_at: Instant::now(),
            emul_x: 0.0,
            emul_y: 0.0,
            emul_pressed_keys: HashSet::new(),
            emul_pressed_buttons: HashSet::new(),
            emul_locked_mods: 0,
        }
    }

    fn time_ms(&self) -> u32 {
        self.start_time.elapsed().as_millis() as u32
    }

    fn desktop_bounds(&self) -> (f64, f64, f64, f64) {
        if self.outputs.is_empty() {
            return (0.0, 0.0, 1920.0, 1080.0);
        }
        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;
        for out in self.outputs.values() {
            let w = out.width.max(1);
            let h = out.height.max(1);
            min_x = min_x.min(out.x);
            min_y = min_y.min(out.y);
            max_x = max_x.max(out.x + w);
            max_y = max_y.max(out.y + h);
        }
        if min_x >= max_x || min_y >= max_y {
            (0.0, 0.0, 1920.0, 1080.0)
        } else {
            (min_x as f64, min_y as f64, max_x as f64, max_y as f64)
        }
    }

    fn output_for_edge(&self, edge: Edge) -> Option<&wl_output::WlOutput> {
        let best = match edge {
            Edge::Left => self.outputs.values().min_by_key(|o| o.x),
            Edge::Right => self.outputs.values().max_by_key(|o| o.x + o.width),
            Edge::Top => self.outputs.values().min_by_key(|o| o.y),
            Edge::Bottom => self.outputs.values().max_by_key(|o| o.y + o.height),
        };
        best.map(|o| &o.output)
    }

    fn ensure_virtual_devices(&mut self, qh: &QueueHandle<Self>) {
        if self.virtual_pointer.is_none() {
            if let Some(mgr) = &self.virtual_pointer_mgr {
                let vp = mgr.create_virtual_pointer(self.seat.as_ref(), qh, ());
                self.virtual_pointer = Some(vp);
            }
        }
        if self.virtual_keyboard.is_none() {
            if let (Some(mgr), Some(seat)) = (&self.virtual_keyboard_mgr, &self.seat) {
                let vk = mgr.create_virtual_keyboard(seat, qh, ());
                self.virtual_keyboard = Some(vk);
                self.keymap_uploaded = false;
            }
        }
        self.upload_keymap_if_ready();
    }

    fn upload_keymap_if_ready(&mut self) {
        if self.keymap_uploaded {
            return;
        }
        let Some(vk) = &self.virtual_keyboard else {
            return;
        };
        let bytes: &[u8] = match &self.keymap_bytes {
            Some(b) => b.as_slice(),
            None => FALLBACK_XKB_KEYMAP,
        };
        if let Some(fd) = create_memfd_with_bytes("lan-flow-keymap", bytes) {
            vk.keymap(
                wl_keyboard::KeymapFormat::XkbV1.into(),
                fd.as_fd(),
                bytes.len() as u32,
            );
            self.keymap_uploaded = true;
        }
    }

    fn rebuild_barriers(&mut self, qh: &QueueHandle<Self>) {
        let mut wanted: HashSet<Edge> = self.active_edges.iter().copied().collect();
        if let Some(e) = self.emul_barrier_edge {
            wanted.insert(e);
        }
        if let Some(e) = self.kb_only_edge {
            wanted.insert(e);
        }

        // Remove unneeded barriers
        let to_remove: Vec<Edge> = self
            .barriers
            .keys()
            .copied()
            .filter(|e| !wanted.contains(e))
            .collect();
        for edge in to_remove {
            if self.capture.as_ref().is_some_and(|c| c.edge == edge) {
                self.release_capture(edge, None, false);
            }
            if let Some(b) = self.barriers.remove(&edge) {
                self.surface_to_edge.remove(&b.surface.id());
                if let Some(buf) = b.buffer {
                    buf.destroy();
                }
                b.layer_surface.destroy();
                b.surface.destroy();
            }
        }

        // Create missing barriers
        let (Some(compositor), Some(layer_shell)) =
            (self.compositor.clone(), self.layer_shell.clone())
        else {
            return;
        };

        let wanted_list: Vec<Edge> = wanted.into_iter().collect();
        for edge in wanted_list {
            if self.barriers.contains_key(&edge) {
                continue;
            }
            let surface = compositor.create_surface(qh, ());
            let output = self.output_for_edge(edge);
            let layer_surface = layer_shell.get_layer_surface(
                &surface,
                output,
                zwlr_layer_shell_v1::Layer::Overlay,
                format!("lan-flow-edge-{}", edge.label().to_lowercase()),
                qh,
                edge,
            );

            let (anchor, w, h) = match edge {
                Edge::Left => (
                    zwlr_layer_surface_v1::Anchor::Left
                        | zwlr_layer_surface_v1::Anchor::Top
                        | zwlr_layer_surface_v1::Anchor::Bottom,
                    1,
                    0,
                ),
                Edge::Right => (
                    zwlr_layer_surface_v1::Anchor::Right
                        | zwlr_layer_surface_v1::Anchor::Top
                        | zwlr_layer_surface_v1::Anchor::Bottom,
                    1,
                    0,
                ),
                Edge::Top => (
                    zwlr_layer_surface_v1::Anchor::Top
                        | zwlr_layer_surface_v1::Anchor::Left
                        | zwlr_layer_surface_v1::Anchor::Right,
                    0,
                    1,
                ),
                Edge::Bottom => (
                    zwlr_layer_surface_v1::Anchor::Bottom
                        | zwlr_layer_surface_v1::Anchor::Left
                        | zwlr_layer_surface_v1::Anchor::Right,
                    0,
                    1,
                ),
            };

            layer_surface.set_anchor(anchor);
            layer_surface.set_size(w, h);
            layer_surface.set_exclusive_zone(-1);
            layer_surface
                .set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::None);
            surface.set_input_region(None);
            surface.commit();

            let sid = surface.id();
            self.surface_to_edge.insert(sid, edge);
            self.barriers.insert(
                edge,
                BarrierSurface {
                    surface,
                    layer_surface,
                    buffer: None,
                    width: w.max(1),
                    height: h.max(1),
                },
            );
        }
    }

    fn start_capture(
        &mut self,
        edge: Edge,
        pos: f32,
        enter_serial: u32,
        qh: &QueueHandle<Self>,
    ) {
        if self.capture.is_some() {
            return;
        }
        if self.kb_only_capture {
            self.end_keyboard_capture(qh);
        }
        let (Some(pointer), Some(barrier)) = (self.pointer.clone(), self.barriers.get(&edge)) else {
            return;
        };

        // Hide cursor while captured
        pointer.set_cursor(enter_serial, None, 0, 0);

        // Grab keyboard focus exclusively on the edge barrier surface
        barrier
            .layer_surface
            .set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive);
        barrier.surface.commit();

        let locked_pointer = self.pointer_constraints.as_ref().map(|pc| {
            pc.lock_pointer(
                &barrier.surface,
                &pointer,
                None,
                zwp_pointer_constraints_v1::Lifetime::Persistent,
                qh,
                (),
            )
        });

        let relative_pointer = self
            .relative_pointer_mgr
            .as_ref()
            .map(|rpm| rpm.get_relative_pointer(&pointer, qh, ()));

        let shortcuts_inhibitor =
            if let (Some(mgr), Some(seat)) = (&self.shortcuts_inhibit_mgr, &self.seat) {
                Some(mgr.inhibit_shortcuts(&barrier.surface, seat, qh, ()))
            } else {
                None
            };

        self.captured_keys.clear();
        self.capture_mods_depressed = 0;
        self.scroll_v120 = 0;
        self.scroll_h120 = 0;
        self.scroll_v_cont = 0.0;
        self.scroll_h_cont = 0.0;
        self.capture = Some(ActiveCapture {
            edge,
            locked_pointer,
            relative_pointer,
            shortcuts_inhibitor,
        });

        let _ = self
            .event_tx
            .send(PlatformEvent::CaptureStarted { edge, pos });
    }

    fn release_captured_keys_to_remote(&mut self) {
        if self.captured_keys.is_empty() {
            return;
        }
        let mut non_mods = Vec::new();
        let mut mods = Vec::new();
        for k in self.captured_keys.drain() {
            if is_modifier_evdev(k) {
                mods.push(k);
            } else {
                non_mods.push(k);
            }
        }
        for evdev in non_mods.into_iter().chain(mods) {
            let _ = self
                .event_tx
                .send(PlatformEvent::Key { evdev, pressed: false });
        }
    }

    fn nudge_inward_from(&self, edge: Edge, px: f64) {
        if let Some(vp) = &self.virtual_pointer {
            let (dx, dy) = match edge {
                Edge::Left => (px, 0.0),
                Edge::Right => (-px, 0.0),
                Edge::Top => (0.0, px),
                Edge::Bottom => (0.0, -px),
            };
            let t = self.time_ms();
            vp.motion(t, dx, dy);
            vp.frame();
        }
    }

    fn release_capture(&mut self, edge: Edge, exit_pos: Option<f32>, nudge: bool) {
        if let Some(cap) = self.capture.take() {
            if let Some(lp) = cap.locked_pointer {
                lp.destroy();
            }
            if let Some(rp) = cap.relative_pointer {
                rp.destroy();
            }
            if let Some(si) = cap.shortcuts_inhibitor {
                si.destroy();
            }
            if let Some(barrier) = self.barriers.get(&cap.edge) {
                barrier
                    .layer_surface
                    .set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::None);
                barrier.surface.commit();
            }
            self.captured_keys.clear();
            self.capture_mods_depressed = 0;
            self.last_release_at = Instant::now();

            // Place cursor cleanly inward from the 1px edge barrier (at exact exit_pos if known).
            if nudge {
                if let Some(pos) = exit_pos {
                    if let Some(vp) = &self.virtual_pointer {
                        let (min_x, min_y, max_x, max_y) = self.desktop_bounds();
                        let w = (max_x - min_x).max(1.0);
                        let h = (max_y - min_y).max(1.0);
                        let p = pos.clamp(0.0, 1.0) as f64;
                        let (x, y) = match edge {
                            Edge::Left => (min_x + 14.0, min_y + p * h),
                            Edge::Right => (max_x - 14.0, min_y + p * h),
                            Edge::Top => (min_x + p * w, min_y + 14.0),
                            Edge::Bottom => (min_x + p * w, max_y - 14.0),
                        };
                        let t = self.time_ms();
                        let abs_x = ((x - min_x).clamp(0.0, w)) as u32;
                        let abs_y = ((y - min_y).clamp(0.0, h)) as u32;
                        vp.motion_absolute(t, abs_x, abs_y, w as u32, h as u32);
                        vp.frame();
                    }
                } else {
                    self.nudge_inward_from(edge, 14.0);
                }
            }
        }
    }

    fn begin_keyboard_capture(&mut self, qh: &QueueHandle<Self>) {
        if self.capture.is_some() || self.kb_only_capture {
            return;
        }
        let edge = self
            .active_edges
            .first()
            .copied()
            .unwrap_or(self.emul_entry_edge);
        if !self.barriers.contains_key(&edge) {
            self.kb_only_edge = Some(edge);
            self.rebuild_barriers(qh);
        } else {
            self.kb_only_edge = Some(edge);
        }
        let Some(barrier) = self.barriers.get(&edge) else {
            return;
        };
        barrier
            .layer_surface
            .set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::Exclusive);
        barrier.surface.commit();

        self.kb_only_inhibitor =
            if let (Some(mgr), Some(seat)) = (&self.shortcuts_inhibit_mgr, &self.seat) {
                Some(mgr.inhibit_shortcuts(&barrier.surface, seat, qh, ()))
            } else {
                None
            };
        self.captured_keys.clear();
        self.capture_mods_depressed = 0;
        self.kb_only_capture = true;
    }

    fn end_keyboard_capture(&mut self, qh: &QueueHandle<Self>) {
        if !self.kb_only_capture {
            return;
        }
        self.kb_only_capture = false;
        if let Some(si) = self.kb_only_inhibitor.take() {
            si.destroy();
        }
        if let Some(edge) = self.kb_only_edge.take() {
            if let Some(barrier) = self.barriers.get(&edge) {
                barrier
                    .layer_surface
                    .set_keyboard_interactivity(zwlr_layer_surface_v1::KeyboardInteractivity::None);
                barrier.surface.commit();
            }
            self.rebuild_barriers(qh);
        }
        self.captured_keys.clear();
        self.capture_mods_depressed = 0;
    }

    fn begin_emulation(&mut self, entry_edge: Edge, pos: f32, qh: &QueueHandle<Self>) {
        if self.kb_only_capture {
            self.end_keyboard_capture(qh);
        }
        self.ensure_virtual_devices(qh);
        // Ensure a 1px overlay barrier exists on entry_edge so we get hardware-accurate
        // wl_pointer::Event::Enter return detection regardless of pointer acceleration or HiDPI.
        if !self.barriers.contains_key(&entry_edge) {
            self.emul_barrier_edge = Some(entry_edge);
            self.rebuild_barriers(qh);
        }

        let (min_x, min_y, max_x, max_y) = self.desktop_bounds();
        let w = (max_x - min_x).max(1.0);
        let h = (max_y - min_y).max(1.0);
        let p = (pos.clamp(0.0, 1.0)) as f64;

        let (x, y) = match entry_edge {
            Edge::Left => (min_x + 12.0, min_y + p * h),
            Edge::Right => (max_x - 12.0, min_y + p * h),
            Edge::Top => (min_x + p * w, min_y + 12.0),
            Edge::Bottom => (min_x + p * w, max_y - 12.0),
        };

        self.emul_active = true;
        self.emul_entry_edge = entry_edge;
        self.emul_on_entry_barrier = None;
        self.emul_pushback_accum = 0.0;
        self.emul_started_at = Instant::now();
        self.emul_x = x;
        self.emul_y = y;

        if let Some(vp) = &self.virtual_pointer {
            let t = self.time_ms();
            let abs_x = ((x - min_x).clamp(0.0, w)) as u32;
            let abs_y = ((y - min_y).clamp(0.0, h)) as u32;
            vp.motion_absolute(t, abs_x, abs_y, w as u32, h as u32);
            vp.frame();
        }
    }

    fn end_emulation(&mut self, qh: &QueueHandle<Self>) {
        self.emul_active = false;
        self.emul_on_entry_barrier = None;
        self.emul_pushback_accum = 0.0;
        self.release_all_emulated();
        if self.emul_barrier_edge.take().is_some() {
            self.rebuild_barriers(qh);
        }
    }

    fn finish_emulation_leave(&mut self, pos: f32, qh: &QueueHandle<Self>) {
        let entry_edge = self.emul_entry_edge;
        self.emul_active = false;
        self.emul_on_entry_barrier = None;
        self.emul_pushback_accum = 0.0;
        self.last_release_at = Instant::now();
        self.release_all_emulated();
        // Step cursor cleanly off the 1px barrier so it won't bounce back into capture.
        self.nudge_inward_from(entry_edge, 14.0);
        if self.emul_barrier_edge.take().is_some() {
            self.rebuild_barriers(qh);
        }
        let _ = self
            .event_tx
            .send(PlatformEvent::EmulationEdgeLeave { pos });
    }

    fn emulate_mouse_move(&mut self, dx: f64, dy: f64, qh: &QueueHandle<Self>) {
        if let Some(vp) = &self.virtual_pointer {
            let t = self.time_ms();
            vp.motion(t, dx, dy);
            vp.frame();
        }

        if !self.emul_active {
            return;
        }

        let (min_x, min_y, max_x, max_y) = self.desktop_bounds();
        let next_x = self.emul_x + dx;
        let next_y = self.emul_y + dy;

        if self.emul_started_at.elapsed() >= Duration::from_millis(160) {
            let outward_delta = match self.emul_entry_edge {
                Edge::Left => if dx < 0.0 { -dx } else { 0.0 },
                Edge::Right => if dx > 0.0 { dx } else { 0.0 },
                Edge::Top => if dy < 0.0 { -dy } else { 0.0 },
                Edge::Bottom => if dy > 0.0 { dy } else { 0.0 },
            };
            // Primary trigger: real Hyprland cursor is on the 1px overlay barrier AND user
            // pushes outward >= 6px (prevents accidental exit when clicking a scrollbar or X button).
            if let Some(pos) = self.emul_on_entry_barrier {
                if outward_delta > 0.0 {
                    self.emul_pushback_accum += outward_delta;
                    if self.emul_pushback_accum >= 6.0 {
                        self.finish_emulation_leave(pos, qh);
                        return;
                    }
                } else {
                    self.emul_pushback_accum = 0.0;
                }
            }

            // Secondary dead-reckoning fallback (e.g. if an implicit drag grab suppressed barrier Enter).
            let crossed = match self.emul_entry_edge {
                Edge::Left => next_x < min_x - 6.0 && dx < 0.0,
                Edge::Right => next_x > max_x + 6.0 && dx > 0.0,
                Edge::Top => next_y < min_y - 6.0 && dy < 0.0,
                Edge::Bottom => next_y > max_y + 6.0 && dy > 0.0,
            };
            if crossed {
                let w = (max_x - min_x).max(1.0);
                let h = (max_y - min_y).max(1.0);
                let pos = match self.emul_entry_edge {
                    Edge::Left | Edge::Right => ((self.emul_y - min_y) / h).clamp(0.0, 1.0) as f32,
                    Edge::Top | Edge::Bottom => ((self.emul_x - min_x) / w).clamp(0.0, 1.0) as f32,
                };
                self.finish_emulation_leave(pos, qh);
                return;
            }
        }

        self.emul_x = next_x.clamp(min_x, max_x);
        self.emul_y = next_y.clamp(min_y, max_y);
    }

    fn emulate_mouse_button(&mut self, button: u32, pressed: bool) {
        if pressed {
            self.emul_pressed_buttons.insert(button);
        } else {
            self.emul_pressed_buttons.remove(&button);
        }
        if let Some(vp) = &self.virtual_pointer {
            let t = self.time_ms();
            let state = if pressed {
                wl_pointer::ButtonState::Pressed
            } else {
                wl_pointer::ButtonState::Released
            };
            vp.button(t, button, state);
            vp.frame();
        }
    }

    fn emulate_mouse_scroll(&mut self, dx: f64, dy: f64) {
        if let Some(vp) = &self.virtual_pointer {
            let t = self.time_ms();
            vp.axis_source(wl_pointer::AxisSource::Wheel);
            if dy.abs() > 0.001 {
                let val = dy * 15.0;
                let steps = if dy.abs() >= 0.5 {
                    dy.round() as i32
                } else if dy > 0.0 {
                    1
                } else {
                    -1
                };
                vp.axis_discrete(t, wl_pointer::Axis::VerticalScroll, val, steps);
            }
            if dx.abs() > 0.001 {
                let val = dx * 15.0;
                let steps = if dx.abs() >= 0.5 {
                    dx.round() as i32
                } else if dx > 0.0 {
                    1
                } else {
                    -1
                };
                vp.axis_discrete(t, wl_pointer::Axis::HorizontalScroll, val, steps);
            }
            vp.frame();
        }
    }

    fn compute_depressed_mods(&self) -> u32 {
        let mut m = 0u32;
        if self.emul_pressed_keys.contains(&KEY_LEFTSHIFT)
            || self.emul_pressed_keys.contains(&KEY_RIGHTSHIFT)
        {
            m |= 0x01; // Shift
        }
        if self.emul_pressed_keys.contains(&KEY_LEFTCTRL)
            || self.emul_pressed_keys.contains(&KEY_RIGHTCTRL)
        {
            m |= 0x04; // Control
        }
        if self.emul_pressed_keys.contains(&KEY_LEFTALT)
            || self.emul_pressed_keys.contains(&KEY_RIGHTALT)
        {
            m |= 0x08; // Mod1 / Alt
        }
        if self.emul_pressed_keys.contains(&KEY_LEFTMETA)
            || self.emul_pressed_keys.contains(&KEY_RIGHTMETA)
        {
            m |= 0x40; // Mod4 / Super
        }
        m
    }

    fn emulate_key(&mut self, evdev: u32, pressed: bool, qh: &QueueHandle<Self>) {
        self.ensure_virtual_devices(qh);
        if !self.keymap_uploaded {
            return;
        }
        if pressed {
            let newly_pressed = self.emul_pressed_keys.insert(evdev);
            // Only flip lock state on fresh press (ignore Windows key-repeat WM_KEYDOWN).
            if newly_pressed {
                if evdev == KEY_CAPSLOCK {
                    self.emul_locked_mods ^= 0x02;
                } else if evdev == KEY_NUMLOCK {
                    self.emul_locked_mods ^= 0x10;
                }
            }
        } else {
            self.emul_pressed_keys.remove(&evdev);
        }

        let depressed = self.compute_depressed_mods();
        if let Some(vk) = &self.virtual_keyboard {
            let t = self.time_ms();
            vk.key(t, evdev, if pressed { 1 } else { 0 });
            vk.modifiers(depressed, 0, self.emul_locked_mods, 0);
        }
    }

    fn release_all_emulated(&mut self) {
        let t = self.time_ms();
        if let Some(vp) = &self.virtual_pointer {
            let buttons: Vec<u32> = self.emul_pressed_buttons.drain().collect();
            if !buttons.is_empty() {
                for b in buttons {
                    vp.button(t, b, wl_pointer::ButtonState::Released);
                }
                vp.frame();
            }
        } else {
            self.emul_pressed_buttons.clear();
        }

        if let Some(vk) = &self.virtual_keyboard {
            let keys: Vec<u32> = self.emul_pressed_keys.drain().collect();
            for k in keys {
                vk.key(t, k, 0);
            }
            vk.modifiers(0, 0, self.emul_locked_mods, 0);
        } else {
            self.emul_pressed_keys.clear();
        }
    }
}

fn create_memfd_with_bytes(name: &str, data: &[u8]) -> Option<OwnedFd> {
    let cname = CString::new(name).ok()?;
    let fd = unsafe { libc::memfd_create(cname.as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut written = 0usize;
    while written < data.len() {
        let n = unsafe {
            libc::write(
                owned.as_raw_fd(),
                data[written..].as_ptr() as *const libc::c_void,
                data.len() - written,
            )
        };
        if n <= 0 {
            return None;
        }
        written += n as usize;
    }
    unsafe {
        libc::lseek(owned.as_raw_fd(), 0, libc::SEEK_SET);
    }
    Some(owned)
}

fn create_transparent_buffer(
    shm: &wl_shm::WlShm,
    width: u32,
    height: u32,
    qh: &QueueHandle<WaylandState>,
) -> Option<wl_buffer::WlBuffer> {
    let w = width.max(1) as i32;
    let h = height.max(1) as i32;
    let stride = w * 4;
    let size = (stride * h) as usize;
    let zeros = vec![0u8; size];
    let fd = create_memfd_with_bytes("lan-flow-barrier", &zeros)?;
    let pool = shm.create_pool(fd.as_fd(), size as i32, qh, ());
    let buffer = pool.create_buffer(0, w, h, stride, wl_shm::Format::Argb8888, qh, ());
    pool.destroy();
    Some(buffer)
}

// --- Wayland Dispatch implementations ---

delegate_noop!(WaylandState: ignore wl_compositor::WlCompositor);
delegate_noop!(WaylandState: ignore wl_shm::WlShm);
delegate_noop!(WaylandState: ignore wl_shm_pool::WlShmPool);
delegate_noop!(WaylandState: ignore wl_surface::WlSurface);
delegate_noop!(WaylandState: ignore wl_buffer::WlBuffer);
delegate_noop!(WaylandState: ignore zwlr_layer_shell_v1::ZwlrLayerShellV1);
delegate_noop!(WaylandState: ignore zwp_pointer_constraints_v1::ZwpPointerConstraintsV1);
delegate_noop!(WaylandState: ignore zwp_locked_pointer_v1::ZwpLockedPointerV1);
delegate_noop!(WaylandState: ignore zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1);
delegate_noop!(WaylandState: ignore zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1);
delegate_noop!(WaylandState: ignore zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1);
delegate_noop!(WaylandState: ignore zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1);
delegate_noop!(WaylandState: ignore zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1);
delegate_noop!(WaylandState: ignore zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1);
delegate_noop!(WaylandState: ignore zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1);
delegate_noop!(WaylandState: ignore zxdg_output_manager_v1::ZxdgOutputManagerV1);

impl Dispatch<wl_registry::WlRegistry, ()> for WaylandState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => {
                    state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                }
                "wl_shm" => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "wl_seat" => {
                    if state.seat.is_none() {
                        state.seat = Some(registry.bind(name, version.min(8), qh, ()));
                    }
                }
                "wl_output" => {
                    let output: wl_output::WlOutput = registry.bind(name, version.min(4), qh, ());
                    let oid = output.id();
                    let xdg = state.xdg_output_mgr.as_ref().map(|mgr| {
                        let xo = mgr.get_xdg_output(&output, qh, oid.clone());
                        state.xdg_to_output.insert(xo.id(), oid.clone());
                        xo
                    });
                    state.outputs.insert(
                        oid,
                        OutputInfo {
                            output,
                            xdg_output: xdg,
                            x: 0,
                            y: 0,
                            width: 1920,
                            height: 1080,
                            scale: 1,
                        },
                    );
                }
                "zxdg_output_manager_v1" => {
                    let mgr: zxdg_output_manager_v1::ZxdgOutputManagerV1 =
                        registry.bind(name, version.min(3), qh, ());
                    for (oid, info) in state.outputs.iter_mut() {
                        if info.xdg_output.is_none() {
                            let xo = mgr.get_xdg_output(&info.output, qh, oid.clone());
                            state.xdg_to_output.insert(xo.id(), oid.clone());
                            info.xdg_output = Some(xo);
                        }
                    }
                    state.xdg_output_mgr = Some(mgr);
                }
                "zwlr_layer_shell_v1" => {
                    state.layer_shell = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "zwp_pointer_constraints_v1" => {
                    state.pointer_constraints = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwp_relative_pointer_manager_v1" => {
                    state.relative_pointer_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwp_keyboard_shortcuts_inhibit_manager_v1" => {
                    state.shortcuts_inhibit_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "zwlr_virtual_pointer_manager_v1" => {
                    state.virtual_pointer_mgr = Some(registry.bind(name, version.min(2), qh, ()));
                }
                "zwp_virtual_keyboard_manager_v1" => {
                    state.virtual_keyboard_mgr = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for WaylandState {
    fn event(
        state: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(info) = state.outputs.get_mut(&output.id()) else {
            return;
        };
        match event {
            wl_output::Event::Geometry { x, y, .. } => {
                if info.xdg_output.is_none() {
                    info.x = x;
                    info.y = y;
                }
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                ..
            } => {
                if let WEnum::Value(f) = flags {
                    if f.contains(wl_output::Mode::Current) && info.xdg_output.is_none() {
                        info.width = width / info.scale.max(1);
                        info.height = height / info.scale.max(1);
                    }
                }
            }
            wl_output::Event::Scale { factor } => {
                info.scale = factor.max(1);
            }
            _ => {}
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, ObjectId> for WaylandState {
    fn event(
        state: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        output_id: &ObjectId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(info) = state.outputs.get_mut(output_id) else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => {
                info.x = x;
                info.y = y;
            }
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                info.width = width;
                info.height = height;
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for WaylandState {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            if caps.contains(wl_seat::Capability::Pointer) {
                if state.pointer.is_none() {
                    state.pointer = Some(seat.get_pointer(qh, ()));
                }
            } else if let Some(ptr) = state.pointer.take() {
                ptr.release();
            }
            if caps.contains(wl_seat::Capability::Keyboard) {
                if state.keyboard.is_none() {
                    state.keyboard = Some(seat.get_keyboard(qh, ()));
                }
            } else if let Some(kb) = state.keyboard.take() {
                kb.release();
            }
        }
    }
}

impl Dispatch<zwlr_layer_surface_v1::ZwlrLayerSurfaceV1, Edge> for WaylandState {
    fn event(
        state: &mut Self,
        layer_surface: &zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        edge: &Edge,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                layer_surface.ack_configure(serial);
                let w = width.max(1);
                let h = height.max(1);
                let shm = state.shm.clone();
                if let Some(barrier) = state.barriers.get_mut(edge) {
                    barrier.width = w;
                    barrier.height = h;
                    if let Some(shm) = shm {
                        if let Some(buf) = create_transparent_buffer(&shm, w, h, qh) {
                            if let Some(old) = barrier.buffer.replace(buf) {
                                old.destroy();
                            }
                            if let Some(b) = &barrier.buffer {
                                barrier.surface.attach(Some(b), 0, 0);
                                barrier.surface.damage_buffer(0, 0, w as i32, h as i32);
                            }
                        }
                    }
                    barrier.surface.commit();
                }
            }
            zwlr_layer_surface_v1::Event::Closed => {
                if let Some(b) = state.barriers.remove(edge) {
                    state.surface_to_edge.remove(&b.surface.id());
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } => {
                if state.emul_active {
                    // Hardware-accurate return-to-host detection: the instant Hyprland's real
                    // cursor touches the 1px overlay barrier on emul_entry_edge, sync position
                    // and return control back to the remote host (immune to pointer acceleration
                    // or HiDPI scaling drift).
                    if state.surface_to_edge.get(&surface.id()) == Some(&state.emul_entry_edge) {
                        let edge = state.emul_entry_edge;
                        let pos = if let Some(b) = state.barriers.get(&edge) {
                            match edge {
                                Edge::Left | Edge::Right => {
                                    (surface_y / b.height.max(1) as f64).clamp(0.0, 1.0) as f32
                                }
                                Edge::Top | Edge::Bottom => {
                                    (surface_x / b.width.max(1) as f64).clamp(0.0, 1.0) as f32
                                }
                            }
                        } else {
                            0.5
                        };
                        let (min_x, min_y, max_x, max_y) = state.desktop_bounds();
                        let w = (max_x - min_x).max(1.0);
                        let h = (max_y - min_y).max(1.0);
                        match edge {
                            Edge::Left => {
                                state.emul_x = min_x;
                                state.emul_y = min_y + pos as f64 * h;
                            }
                            Edge::Right => {
                                state.emul_x = max_x;
                                state.emul_y = min_y + pos as f64 * h;
                            }
                            Edge::Top => {
                                state.emul_x = min_x + pos as f64 * w;
                                state.emul_y = min_y;
                            }
                            Edge::Bottom => {
                                state.emul_x = min_x + pos as f64 * w;
                                state.emul_y = max_y;
                            }
                        }
                        state.emul_on_entry_barrier = Some(pos);
                        state.emul_pushback_accum = 0.0;
                    }
                    return;
                }
                if state.capture.is_some()
                    || state.last_release_at.elapsed() < Duration::from_millis(200)
                {
                    return;
                }
                if let Some(&edge) = state.surface_to_edge.get(&surface.id()) {
                    if state.active_edges.contains(&edge) {
                        let pos = if let Some(b) = state.barriers.get(&edge) {
                            match edge {
                                Edge::Left | Edge::Right => {
                                    (surface_y / b.height.max(1) as f64).clamp(0.0, 1.0) as f32
                                }
                                Edge::Top | Edge::Bottom => {
                                    (surface_x / b.width.max(1) as f64).clamp(0.0, 1.0) as f32
                                }
                            }
                        } else {
                            0.5
                        };
                        state.start_capture(edge, pos, serial, qh);
                    }
                }
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                if state.emul_active && state.emul_on_entry_barrier.is_some() {
                    let edge = state.emul_entry_edge;
                    if let Some(b) = state.barriers.get(&edge) {
                        let pos = match edge {
                            Edge::Left | Edge::Right => {
                                (surface_y / b.height.max(1) as f64).clamp(0.0, 1.0) as f32
                            }
                            Edge::Top | Edge::Bottom => {
                                (surface_x / b.width.max(1) as f64).clamp(0.0, 1.0) as f32
                            }
                        };
                        state.emul_on_entry_barrier = Some(pos);
                    }
                }
            }
            wl_pointer::Event::Leave { surface, .. } => {
                if state.surface_to_edge.get(&surface.id()) == Some(&state.emul_entry_edge) {
                    state.emul_on_entry_barrier = None;
                    state.emul_pushback_accum = 0.0;
                }
            }
            wl_pointer::Event::Button { button, state: st, .. } => {
                if state.capture.is_some() {
                    let pressed = matches!(st, WEnum::Value(wl_pointer::ButtonState::Pressed));
                    let _ = state
                        .event_tx
                        .send(PlatformEvent::MouseButton { button, pressed });
                }
            }
            wl_pointer::Event::AxisValue120 { axis, value120 } => {
                if state.capture.is_some() {
                    match axis {
                        WEnum::Value(wl_pointer::Axis::VerticalScroll) => {
                            state.scroll_v120 += value120;
                        }
                        WEnum::Value(wl_pointer::Axis::HorizontalScroll) => {
                            state.scroll_h120 += value120;
                        }
                        _ => {}
                    }
                }
            }
            wl_pointer::Event::Axis { axis, value, .. } => {
                if state.capture.is_some() {
                    match axis {
                        WEnum::Value(wl_pointer::Axis::VerticalScroll) => {
                            state.scroll_v_cont += value;
                        }
                        WEnum::Value(wl_pointer::Axis::HorizontalScroll) => {
                            state.scroll_h_cont += value;
                        }
                        _ => {}
                    }
                }
            }
            wl_pointer::Event::Frame => {
                if state.capture.is_some() {
                    let dy = if state.scroll_v120 != 0 {
                        state.scroll_v120 as f64 / 120.0
                    } else if state.scroll_v_cont.abs() > 0.001 {
                        state.scroll_v_cont / 15.0
                    } else {
                        0.0
                    };
                    let dx = if state.scroll_h120 != 0 {
                        state.scroll_h120 as f64 / 120.0
                    } else if state.scroll_h_cont.abs() > 0.001 {
                        state.scroll_h_cont / 15.0
                    } else {
                        0.0
                    };
                    state.scroll_v120 = 0;
                    state.scroll_h120 = 0;
                    state.scroll_v_cont = 0.0;
                    state.scroll_h_cont = 0.0;
                    if dx.abs() > 0.0001 || dy.abs() > 0.0001 {
                        let _ = state.event_tx.send(PlatformEvent::MouseScroll { dx, dy });
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<zwp_relative_pointer_v1::ZwpRelativePointerV1, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &zwp_relative_pointer_v1::ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion { dx, dy, .. } = event {
            if state.capture.is_some() && (dx != 0.0 || dy != 0.0) {
                let _ = state.event_tx.send(PlatformEvent::MouseMove { dx, dy });
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap { format, fd, size } => {
                if matches!(format, WEnum::Value(wl_keyboard::KeymapFormat::XkbV1)) && size > 0 {
                    let ptr = unsafe {
                        libc::mmap(
                            std::ptr::null_mut(),
                            size as usize,
                            libc::PROT_READ,
                            libc::MAP_PRIVATE,
                            fd.as_raw_fd(),
                            0,
                        )
                    };
                    if ptr != libc::MAP_FAILED {
                        let slice =
                            unsafe { std::slice::from_raw_parts(ptr as *const u8, size as usize) };
                        state.keymap_bytes = Some(slice.to_vec());
                        unsafe {
                            libc::munmap(ptr, size as usize);
                        }
                        state.keymap_uploaded = false;
                        state.upload_keymap_if_ready();
                    }
                }
            }
            wl_keyboard::Event::Leave { .. } => {
                // If compositor takes keyboard focus away from our barrier surface during capture
                // (e.g. Super shortcut or popup), Wayland won't send Key(Released) for held keys —
                // flush key-ups immediately so modifiers like Win/Super never stick on remote!
                if state.capture.is_some() || state.kb_only_capture {
                    state.release_captured_keys_to_remote();
                    state.capture_mods_depressed = 0;
                }
            }
            wl_keyboard::Event::Key {
                key,
                state: key_state,
                ..
            } => {
                let cap_edge = state.capture.as_ref().map(|c| c.edge);
                if cap_edge.is_some() || state.kb_only_capture {
                    let pressed =
                        matches!(key_state, WEnum::Value(wl_keyboard::KeyState::Pressed));
                    if pressed {
                        state.captured_keys.insert(key);
                        if is_emergency_release(&state.captured_keys) {
                            if let Some(edge) = cap_edge {
                                state.release_capture(edge, None, true);
                            } else {
                                state.end_keyboard_capture(qh);
                            }
                            let _ = state.event_tx.send(PlatformEvent::EmergencyRelease);
                            return;
                        }
                        let _ = state
                            .event_tx
                            .send(PlatformEvent::Key { evdev: key, pressed: true });
                    } else if state.captured_keys.remove(&key) {
                        let _ = state
                            .event_tx
                            .send(PlatformEvent::Key { evdev: key, pressed: false });
                    }
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_locked,
                ..
            } => {
                if !state.emul_active {
                    state.emul_locked_mods = mods_locked;
                }
                if state.capture.is_some() || state.kb_only_capture {
                    let prev = state.capture_mods_depressed;
                    state.capture_mods_depressed = mods_depressed;
                    // If a compositor shortcut consumed a modifier key's release event (common
                    // with Hyprland Super+C / Super+V binds), the depressed modifier bit still
                    // drops 1 -> 0 here: immediately emit the missing key-up to remote!
                    let dropped = prev & !mods_depressed;
                    if dropped != 0 {
                        const MOD_BITS: &[(u32, &[u32])] = &[
                            (0x01, &[KEY_LEFTSHIFT, KEY_RIGHTSHIFT]),
                            (0x04, &[KEY_LEFTCTRL, KEY_RIGHTCTRL]),
                            (0x08, &[KEY_LEFTALT, KEY_RIGHTALT]),
                            (0x40, &[KEY_LEFTMETA, KEY_RIGHTMETA]),
                        ];
                        for &(bit, keys) in MOD_BITS {
                            if (dropped & bit) != 0 {
                                for &k in keys {
                                    if state.captured_keys.remove(&k) {
                                        let _ = state.event_tx.send(PlatformEvent::Key {
                                            evdev: k,
                                            pressed: false,
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn create_wake_pipe() -> Option<(RawFd, RawFd)> {
    let mut fds = [0i32; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
        return None;
    }
    Some((fds[0], fds[1]))
}

pub fn spawn_wayland_backend() -> PlatformHandle {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<PlatformCommand>();
    let (event_tx, event_rx) = mpsc::unbounded_channel::<PlatformEvent>();

    let (read_fd, write_fd) = create_wake_pipe().unwrap_or((-1, -1));
    let wake_fd = Arc::new(AtomicI32::new(write_fd));
    let wake_fd_clone = wake_fd.clone();

    std::thread::Builder::new()
        .name("lan-flow-wayland".into())
        .spawn(move || {
            let conn = match Connection::connect_to_env() {
                Ok(c) => c,
                Err(e) => {
                    let _ = event_tx.send(PlatformEvent::Error(format!(
                        "Cannot connect to Wayland display: {e}"
                    )));
                    return;
                }
            };

            let mut event_queue = conn.new_event_queue::<WaylandState>();
            let qh = event_queue.handle();
            let display = conn.display();
            let _registry = display.get_registry(&qh, ());

            let mut state = WaylandState::new(event_tx.clone());

            // Initial two roundtrips so globals, seat capabilities, outputs, and keymap bind.
            let _ = event_queue.roundtrip(&mut state);
            let _ = event_queue.roundtrip(&mut state);
            state.ensure_virtual_devices(&qh);
            let _ = event_queue.roundtrip(&mut state);

            let mut missing = Vec::new();
            if state.layer_shell.is_none() {
                missing.push("zwlr_layer_shell_v1");
            }
            if state.pointer_constraints.is_none() {
                missing.push("zwp_pointer_constraints_v1");
            }
            if state.relative_pointer_mgr.is_none() {
                missing.push("zwp_relative_pointer_manager_v1");
            }
            if state.virtual_pointer_mgr.is_none() {
                missing.push("zwlr_virtual_pointer_manager_v1");
            }
            if state.virtual_keyboard_mgr.is_none() {
                missing.push("zwp_virtual_keyboard_manager_v1");
            }
            if missing.is_empty() {
                let bounds = state.desktop_bounds();
                let _ = event_tx.send(PlatformEvent::Status(format!(
                    "Wayland ready ({}x{}, full capture + emulation)",
                    (bounds.2 - bounds.0) as i32,
                    (bounds.3 - bounds.1) as i32
                )));
            } else {
                let _ = event_tx.send(PlatformEvent::Error(format!(
                    "Wayland compositor missing protocols: {}",
                    missing.join(", ")
                )));
            }

            let mut running = true;
            while running {
                let _ = event_queue.dispatch_pending(&mut state);
                let _ = conn.flush();

                // Drain pending commands from engine, coalescing consecutive relative moves
                // into a single virtual pointer frame to eliminate jitter bursts.
                let mut move_dx = 0.0f64;
                let mut move_dy = 0.0f64;
                let mut has_move = false;
                while let Ok(cmd) = cmd_rx.try_recv() {
                    if let PlatformCommand::EmulateMouseMove { dx, dy } = cmd {
                        move_dx += dx;
                        move_dy += dy;
                        has_move = true;
                        continue;
                    }
                    if has_move {
                        state.emulate_mouse_move(move_dx, move_dy, &qh);
                        move_dx = 0.0;
                        move_dy = 0.0;
                        has_move = false;
                    }
                    match cmd {
                        PlatformCommand::SetActiveEdges(edges) => {
                            if state.active_edges != edges {
                                state.active_edges = edges;
                                state.rebuild_barriers(&qh);
                            }
                        }
                        PlatformCommand::ReleaseCapture { edge, pos } => {
                            state.release_capture(edge, pos, true);
                        }
                        PlatformCommand::BeginKeyboardCapture => {
                            state.begin_keyboard_capture(&qh);
                        }
                        PlatformCommand::EndKeyboardCapture => {
                            state.end_keyboard_capture(&qh);
                        }
                        PlatformCommand::BeginEmulation { entry_edge, pos } => {
                            state.begin_emulation(entry_edge, pos, &qh);
                        }
                        PlatformCommand::EndEmulation => {
                            state.end_emulation(&qh);
                        }
                        PlatformCommand::EmulateMouseMove { .. } => {}
                        PlatformCommand::EmulateMouseButton { button, pressed } => {
                            state.emulate_mouse_button(button, pressed);
                        }
                        PlatformCommand::EmulateMouseScroll { dx, dy } => {
                            state.emulate_mouse_scroll(dx, dy);
                        }
                        PlatformCommand::EmulateKey { evdev, pressed } => {
                            state.emulate_key(evdev, pressed, &qh);
                        }
                        PlatformCommand::ReleaseAllEmulated { .. } => {
                            state.release_all_emulated();
                        }
                        PlatformCommand::Shutdown => {
                            if let Some(cap) = &state.capture {
                                let e = cap.edge;
                                state.release_capture(e, None, false);
                            }
                            state.end_keyboard_capture(&qh);
                            state.release_all_emulated();
                            running = false;
                            break;
                        }
                    }
                }
                if has_move && running {
                    state.emulate_mouse_move(move_dx, move_dy, &qh);
                }

                if !running {
                    break;
                }

                let _ = conn.flush();

                // Prepare non-blocking Wayland read and poll both Wayland fd and wakeup pipe.
                if let Some(guard) = event_queue.prepare_read() {
                    let wl_fd = guard.connection_fd().as_raw_fd();
                    let mut pfds = [
                        libc::pollfd {
                            fd: wl_fd,
                            events: libc::POLLIN,
                            revents: 0,
                        },
                        libc::pollfd {
                            fd: read_fd,
                            events: libc::POLLIN,
                            revents: 0,
                        },
                    ];
                    let nfds = if read_fd >= 0 { 2 } else { 1 };
                    let ret = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, 100) };
                    if ret > 0 {
                        if (pfds[0].revents & libc::POLLIN) != 0 {
                            let _ = guard.read();
                        } else {
                            drop(guard);
                        }
                        if nfds == 2 && (pfds[1].revents & libc::POLLIN) != 0 {
                            let mut drain = [0u8; 64];
                            while unsafe {
                                libc::read(
                                    read_fd,
                                    drain.as_mut_ptr() as *mut libc::c_void,
                                    drain.len(),
                                )
                            } > 0
                            {}
                        }
                    } else {
                        drop(guard);
                    }
                }
            }

            let wfd = wake_fd.swap(-1, Ordering::SeqCst);
            if wfd >= 0 {
                unsafe { libc::close(wfd) };
            }
            if read_fd >= 0 {
                unsafe { libc::close(read_fd) };
            }
        })
        .expect("failed to spawn wayland backend thread");

    PlatformHandle {
        cmd_tx,
        event_rx,
        wake_fn: Box::new(move || {
            let fd = wake_fd_clone.load(Ordering::SeqCst);
            if fd >= 0 {
                let b = [1u8; 1];
                unsafe {
                    libc::write(fd, b.as_ptr() as *const libc::c_void, 1);
                }
            }
        }),
    }
}

/// Verified minimal US QWERTY XKB v1 keymap used only if a compositor hasn't sent
/// `wl_keyboard::Event::Keymap` yet (e.g. headless mode), preventing `NoKeymap` protocol errors.
const FALLBACK_XKB_KEYMAP: &[u8] = concat!(
    r#"xkb_keymap {
xkb_keycodes "(unnamed)" {
    minimum = 8;
    maximum = 255;
    <ESC> = 9; <AE01> = 10; <AE02> = 11; <AE03> = 12; <AE04> = 13; <AE05> = 14; <AE06> = 15;
    <AE07> = 16; <AE08> = 17; <AE09> = 18; <AE10> = 19; <AE11> = 20; <AE12> = 21; <BKSP> = 22;
    <TAB> = 23; <AD01> = 24; <AD02> = 25; <AD03> = 26; <AD04> = 27; <AD05> = 28; <AD06> = 29;
    <AD07> = 30; <AD08> = 31; <AD09> = 32; <AD10> = 33; <AD11> = 34; <AD12> = 35; <RTRN> = 36;
    <LCTL> = 37; <AC01> = 38; <AC02> = 39; <AC03> = 40; <AC04> = 41; <AC05> = 42; <AC06> = 43;
    <AC07> = 44; <AC08> = 45; <AC09> = 46; <AC10> = 47; <AC11> = 48; <TLDE> = 49; <LFSH> = 50;
    <BKSL> = 51; <AB01> = 52; <AB02> = 53; <AB03> = 54; <AB04> = 55; <AB05> = 56; <AB06> = 57;
    <AB07> = 58; <AB08> = 59; <AB09> = 60; <AB10> = 61; <RTSH> = 62; <LALT> = 64; <SPCE> = 65;
    <CAPS> = 66; <FK01> = 67; <FK02> = 68; <FK03> = 69; <FK04> = 70; <FK05> = 71; <FK06> = 72;
    <FK07> = 73; <FK08> = 74; <FK09> = 75; <FK10> = 76; <FK11> = 95; <FK12> = 96;
    <RCTL> = 105; <RALT> = 108; <HOME> = 110; <UP> = 111; <PGUP> = 112; <LEFT> = 113;
    <RGHT> = 114; <END> = 115; <DOWN> = 116; <PGDN> = 117; <INS> = 118; <DELE> = 119;
    <LWIN> = 133; <RWIN> = 134;
};
xkb_types "(unnamed)" {
    virtual_modifiers Alt,Super;
    type "ONE_LEVEL" { modifiers= none; level_name[Level1]= "Any"; };
    type "TWO_LEVEL" { modifiers= Shift; map[Shift]= Level2; level_name[Level1]= "Base"; level_name[Level2]= "Shift"; };
    type "ALPHABETIC" { modifiers= Shift+Lock; map[Shift]= Level2; map[Lock]= Level2; level_name[Level1]= "Base"; level_name[Level2]= "Caps"; };
};
xkb_compatibility "(unnamed)" {
    virtual_modifiers Alt,Super;
    interpret Shift_L { action= SetMods(modifiers=Shift); };
    interpret Shift_R { action= SetMods(modifiers=Shift); };
    interpret Control_L { action= SetMods(modifiers=Control); };
    interpret Control_R { action= SetMods(modifiers=Control); };
    interpret Alt_L { action= SetMods(modifiers=Mod1); };
    interpret Alt_R { action= SetMods(modifiers=Mod1); };
    interpret Super_L { action= SetMods(modifiers=Mod4); };
    interpret Super_R { action= SetMods(modifiers=Mod4); };
    interpret Caps_Lock { action= LockMods(modifiers=Lock); };
};
xkb_symbols "(unnamed)" {
    key <ESC> { [ Escape ] };
    key <AE01> { [ 1, exclam ] }; key <AE02> { [ 2, at ] }; key <AE03> { [ 3, numbersign ] };
    key <AE04> { [ 4, dollar ] }; key <AE05> { [ 5, percent ] }; key <AE06> { [ 6, asciicircum ] };
    key <AE07> { [ 7, ampersand ] }; key <AE08> { [ 8, asterisk ] }; key <AE09> { [ 9, parenleft ] };
    key <AE10> { [ 0, parenright ] }; key <AE11> { [ minus, underscore ] }; key <AE12> { [ equal, plus ] };
    key <BKSP> { [ BackSpace ] }; key <TAB> { [ Tab, ISO_Left_Tab ] };
    key <AD01> { [ q, Q ] }; key <AD02> { [ w, W ] }; key <AD03> { [ e, E ] }; key <AD04> { [ r, R ] };
    key <AD05> { [ t, T ] }; key <AD06> { [ y, Y ] }; key <AD07> { [ u, U ] }; key <AD08> { [ i, I ] };
    key <AD09> { [ o, O ] }; key <AD10> { [ p, P ] }; key <AD11> { [ bracketleft, braceleft ] };
    key <AD12> { [ bracketright, braceright ] }; key <RTRN> { [ Return ] };
    key <LCTL> { [ Control_L ] }; key <RCTL> { [ Control_R ] };
    key <AC01> { [ a, A ] }; key <AC02> { [ s, S ] }; key <AC03> { [ d, D ] }; key <AC04> { [ f, F ] };
    key <AC05> { [ g, G ] }; key <AC06> { [ h, H ] }; key <AC07> { [ j, J ] }; key <AC08> { [ k, K ] };
    key <AC09> { [ l, L ] }; key <AC10> { [ semicolon, colon ] }; key <AC11> { [ apostrophe, quotedbl ] };
    key <TLDE> { [ grave, asciitilde ] }; key <LFSH> { [ Shift_L ] }; key <RTSH> { [ Shift_R ] };
    key <BKSL> { [ backslash, bar ] };
    key <AB01> { [ z, Z ] }; key <AB02> { [ x, X ] }; key <AB03> { [ c, C ] }; key <AB04> { [ v, V ] };
    key <AB05> { [ b, B ] }; key <AB06> { [ n, N ] }; key <AB07> { [ m, M ] };
    key <AB08> { [ comma, less ] }; key <AB09> { [ period, greater ] }; key <AB10> { [ slash, question ] };
    key <LALT> { [ Alt_L ] }; key <RALT> { [ Alt_R ] }; key <SPCE> { [ space ] }; key <CAPS> { [ Caps_Lock ] };
    key <FK01> { [ F1 ] }; key <FK02> { [ F2 ] }; key <FK03> { [ F3 ] }; key <FK04> { [ F4 ] };
    key <FK05> { [ F5 ] }; key <FK06> { [ F6 ] }; key <FK07> { [ F7 ] }; key <FK08> { [ F8 ] };
    key <FK09> { [ F9 ] }; key <FK10> { [ F10 ] }; key <FK11> { [ F11 ] }; key <FK12> { [ F12 ] };
    key <HOME> { [ Home ] }; key <UP> { [ Up ] }; key <PGUP> { [ Prior ] }; key <LEFT> { [ Left ] };
    key <RGHT> { [ Right ] }; key <END> { [ End ] }; key <DOWN> { [ Down ] }; key <PGDN> { [ Next ] };
    key <INS> { [ Insert ] }; key <DELE> { [ Delete ] };
    key <LWIN> { [ Super_L ] }; key <RWIN> { [ Super_R ] };
    modifier_map Shift { <LFSH>, <RTSH> };
    modifier_map Lock { <CAPS> };
    modifier_map Control { <LCTL>, <RCTL> };
    modifier_map Mod1 { <LALT>, <RALT> };
    modifier_map Mod4 { <LWIN>, <RWIN> };
};
};"#,
    "\0"
)
.as_bytes();
