use crate::clipboard::{ClipboardCommand, ClipboardContent, ClipboardEvent, ClipboardHandle};
use std::collections::HashMap;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use wayland_client::backend::ObjectId;
use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{delegate_noop, Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1, zwlr_data_control_manager_v1, zwlr_data_control_offer_v1,
    zwlr_data_control_source_v1,
};

const INTERNAL_MIME: &str = "application/x-lan-flow-internal";

struct LinuxClipboardState {
    event_tx: mpsc::UnboundedSender<ClipboardEvent>,
    enabled: bool,
    max_bytes: usize,
    last_hash: Arc<Mutex<Option<[u8; 32]>>>,

    seat: Option<wl_seat::WlSeat>,
    manager: Option<zwlr_data_control_manager_v1::ZwlrDataControlManagerV1>,
    device: Option<zwlr_data_control_device_v1::ZwlrDataControlDeviceV1>,

    offers: HashMap<ObjectId, Vec<String>>,
    active_source: Option<zwlr_data_control_source_v1::ZwlrDataControlSourceV1>,
    served_content: Option<ClipboardContent>,
}

impl LinuxClipboardState {
    fn new(
        event_tx: mpsc::UnboundedSender<ClipboardEvent>,
        enabled: bool,
        max_bytes: usize,
    ) -> Self {
        Self {
            event_tx,
            enabled,
            max_bytes,
            last_hash: Arc::new(Mutex::new(None)),
            seat: None,
            manager: None,
            device: None,
            offers: HashMap::new(),
            active_source: None,
            served_content: None,
        }
    }

    fn ensure_device(&mut self, qh: &QueueHandle<Self>) {
        if self.device.is_none() {
            if let (Some(mgr), Some(seat)) = (&self.manager, &self.seat) {
                self.device = Some(mgr.get_data_device(seat, qh, ()));
            }
        }
    }

    fn apply_remote(&mut self, content: ClipboardContent, qh: &QueueHandle<Self>) {
        self.ensure_device(qh);
        let (Some(mgr), Some(device)) = (&self.manager, &self.device) else {
            return;
        };

        *self.last_hash.lock().unwrap() = Some(content.hash());

        if let Some(old) = self.active_source.take() {
            old.destroy();
        }

        let source = mgr.create_data_source(qh, ());
        source.offer(INTERNAL_MIME.to_string());
        match &content {
            ClipboardContent::Text(_) => {
                source.offer("text/plain;charset=utf-8".to_string());
                source.offer("text/plain".to_string());
                source.offer("UTF8_STRING".to_string());
            }
            ClipboardContent::Png(_) => {
                source.offer("image/png".to_string());
            }
        }
        device.set_selection(Some(&source));
        self.active_source = Some(source);
        self.served_content = Some(content);
    }
}

delegate_noop!(LinuxClipboardState: ignore wl_seat::WlSeat);
delegate_noop!(LinuxClipboardState: ignore zwlr_data_control_manager_v1::ZwlrDataControlManagerV1);

impl Dispatch<wl_registry::WlRegistry, ()> for LinuxClipboardState {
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
                "wl_seat" => {
                    if state.seat.is_none() {
                        state.seat = Some(registry.bind(name, version.min(2), qh, ()));
                    }
                }
                "zwlr_data_control_manager_v1" => {
                    state.manager = Some(registry.bind(name, version.min(2), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<zwlr_data_control_offer_v1::ZwlrDataControlOfferV1, ()> for LinuxClipboardState {
    fn event(
        state: &mut Self,
        offer: &zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
        event: zwlr_data_control_offer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = event {
            state.offers.entry(offer.id()).or_default().push(mime_type);
        }
    }
}

impl Dispatch<zwlr_data_control_device_v1::ZwlrDataControlDeviceV1, ()> for LinuxClipboardState {
    fn event(
        state: &mut Self,
        _: &zwlr_data_control_device_v1::ZwlrDataControlDeviceV1,
        event: zwlr_data_control_device_v1::Event,
        _: &(),
        conn: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_device_v1::Event::DataOffer { id } => {
                state.offers.insert(id.id(), Vec::new());
            }
            zwlr_data_control_device_v1::Event::Selection { id } => {
                let Some(offer) = id else {
                    return;
                };
                let mimes = state.offers.remove(&offer.id()).unwrap_or_default();

                // Never read back our own selection offer (prevents self-deadlock & echo loops).
                if !state.enabled || mimes.iter().any(|m| m == INTERNAL_MIME) {
                    offer.destroy();
                    return;
                }

                let chosen: Option<(&str, bool)> = if mimes.iter().any(|m| m == "text/plain;charset=utf-8") {
                    Some(("text/plain;charset=utf-8", false))
                } else if mimes.iter().any(|m| m == "UTF8_STRING") {
                    Some(("UTF8_STRING", false))
                } else if mimes.iter().any(|m| m == "text/plain") {
                    Some(("text/plain", false))
                } else if mimes.iter().any(|m| m == "image/png") {
                    Some(("image/png", true))
                } else {
                    None
                };

                let Some((mime, is_png)) = chosen else {
                    offer.destroy();
                    return;
                };

                let mut fds = [0i32; 2];
                if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
                    offer.destroy();
                    return;
                }
                let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
                let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };

                offer.receive(mime.to_string(), write_fd.as_fd());
                let _ = conn.flush();
                drop(write_fd);
                offer.destroy();

                let max_bytes = state.max_bytes;
                let last_hash = state.last_hash.clone();
                let event_tx = state.event_tx.clone();

                std::thread::spawn(move || {
                    if let Some(bytes) = read_fd_with_timeout(read_fd, max_bytes, 2000) {
                        if bytes.is_empty() {
                            return;
                        }
                        let content = if is_png {
                            ClipboardContent::Png(bytes)
                        } else {
                            match String::from_utf8(bytes) {
                                Ok(s) if !s.is_empty() => ClipboardContent::Text(s),
                                _ => return,
                            }
                        };
                        let h = content.hash();
                        {
                            let mut guard = last_hash.lock().unwrap();
                            if *guard == Some(h) {
                                return;
                            }
                            *guard = Some(h);
                        }
                        let _ = event_tx.send(ClipboardEvent::LocalChanged(content));
                    }
                });
            }
            zwlr_data_control_device_v1::Event::PrimarySelection { id } => {
                if let Some(offer) = id {
                    state.offers.remove(&offer.id());
                    offer.destroy();
                }
            }
            zwlr_data_control_device_v1::Event::Finished => {
                state.device = None;
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(LinuxClipboardState, zwlr_data_control_device_v1::ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (zwlr_data_control_offer_v1::ZwlrDataControlOfferV1, ())
    ]);
}

impl Dispatch<zwlr_data_control_source_v1::ZwlrDataControlSourceV1, ()> for LinuxClipboardState {
    fn event(
        state: &mut Self,
        source: &zwlr_data_control_source_v1::ZwlrDataControlSourceV1,
        event: zwlr_data_control_source_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_data_control_source_v1::Event::Send { fd, .. } => {
                if let Some(content) = state.served_content.clone() {
                    std::thread::spawn(move || {
                        let mut file = std::fs::File::from(fd);
                        let bytes = match &content {
                            ClipboardContent::Text(s) => s.as_bytes(),
                            ClipboardContent::Png(b) => b.as_slice(),
                        };
                        let _ = file.write_all(bytes);
                    });
                }
            }
            zwlr_data_control_source_v1::Event::Cancelled => {
                if state
                    .active_source
                    .as_ref()
                    .is_some_and(|s| s.id() == source.id())
                {
                    if let Some(s) = state.active_source.take() {
                        s.destroy();
                    }
                    state.served_content = None;
                }
            }
            _ => {}
        }
    }
}

fn read_fd_with_timeout(fd: OwnedFd, max_bytes: usize, timeout_ms: i32) -> Option<Vec<u8>> {
    let raw = fd.as_raw_fd();
    unsafe {
        let flags = libc::fcntl(raw, libc::F_GETFL);
        libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms as u64);

    loop {
        let rem = deadline
            .saturating_duration_since(std::time::Instant::now())
            .as_millis() as i32;
        if rem <= 0 {
            return None;
        }
        let mut pfd = libc::pollfd {
            fd: raw,
            events: libc::POLLIN,
            revents: 0,
        };
        let r = unsafe { libc::poll(&mut pfd, 1, rem) };
        if r <= 0 {
            return None;
        }
        let n = unsafe { libc::read(raw, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n > 0 {
            let n = n as usize;
            if out.len() + n > max_bytes {
                return None;
            }
            out.extend_from_slice(&buf[..n]);
        } else if n == 0 {
            return Some(out);
        } else {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::WouldBlock {
                continue;
            }
            return None;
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

pub fn spawn_linux_clipboard(enabled: bool, max_bytes: usize) -> ClipboardHandle {
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<ClipboardCommand>();
    let (event_tx, event_rx) = mpsc::unbounded_channel::<ClipboardEvent>();

    let (read_fd, write_fd) = create_wake_pipe().unwrap_or((-1, -1));
    let wake_fd = Arc::new(AtomicI32::new(write_fd));
    let wake_fd_clone = wake_fd.clone();

    std::thread::Builder::new()
        .name("lan-flow-clipboard".into())
        .spawn(move || {
            let conn = match Connection::connect_to_env() {
                Ok(c) => c,
                Err(e) => {
                    let _ = event_tx.send(ClipboardEvent::Error(format!(
                        "Clipboard Wayland connection failed: {e}"
                    )));
                    return;
                }
            };

            let mut event_queue = conn.new_event_queue::<LinuxClipboardState>();
            let qh = event_queue.handle();
            let _registry = conn.display().get_registry(&qh, ());

            let mut state = LinuxClipboardState::new(event_tx.clone(), enabled, max_bytes);
            let _ = event_queue.roundtrip(&mut state);
            state.ensure_device(&qh);
            let _ = event_queue.roundtrip(&mut state);

            if state.device.is_some() {
                let _ = event_tx.send(ClipboardEvent::Status(
                    "Clipboard sync ready (Wayland wlr-data-control)".into(),
                ));
            } else {
                let _ = event_tx.send(ClipboardEvent::Error(
                    "Wayland compositor does not expose zwlr_data_control_manager_v1".into(),
                ));
            }

            let mut running = true;
            while running {
                let _ = event_queue.dispatch_pending(&mut state);
                let _ = conn.flush();

                while let Ok(cmd) = cmd_rx.try_recv() {
                    match cmd {
                        ClipboardCommand::ApplyRemote(content) => {
                            if state.enabled {
                                state.apply_remote(content, &qh);
                            }
                        }
                        ClipboardCommand::SetEnabled(e) => {
                            state.enabled = e;
                        }
                        ClipboardCommand::SetMaxBytes(m) => {
                            state.max_bytes = m;
                        }
                        ClipboardCommand::Shutdown => {
                            running = false;
                            break;
                        }
                    }
                }
                if !running {
                    break;
                }
                let _ = conn.flush();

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
                    let ret = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, 150) };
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
        .expect("failed to spawn linux clipboard thread");

    ClipboardHandle {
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
