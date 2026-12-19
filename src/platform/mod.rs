use crate::config::Edge;
use tokio::sync::mpsc;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "windows")]
pub mod windows;

#[derive(Debug, Clone)]
pub enum PlatformEvent {
    /// Cursor entered a configured edge barrier and local input is now captured.
    CaptureStarted { edge: Edge, pos: f32 },
    /// Relative mouse movement while captured.
    MouseMove { dx: f64, dy: f64 },
    /// Mouse button event while captured (Linux evdev button code 272..276).
    MouseButton { button: u32, pressed: bool },
    /// Scroll wheel delta while captured (positive dy = scroll down, positive dx = scroll right).
    MouseScroll { dx: f64, dy: f64 },
    /// Keyboard event while captured (Linux evdev keycode).
    Key { evdev: u32, pressed: bool },
    /// User pressed emergency release hotkey while captured.
    EmergencyRelease,
    /// Keyboard-only capture ended locally (e.g. user moved/clicked local mouse on Windows).
    #[allow(dead_code)]
    KeyboardCaptureReleased,
    /// While emulating remote input, cursor pushed past the entry edge back to host.
    EmulationEdgeLeave { pos: f32 },
    /// Informational status message.
    Status(String),
    /// Non-fatal backend error/warning.
    Error(String),
}

#[derive(Debug, Clone)]
pub enum PlatformCommand {
    /// Update edges that have active, connected peers (only these edges trigger capture).
    SetActiveEdges(Vec<Edge>),
    /// Release active input capture and nudge cursor inward from `edge` (optionally at `pos`).
    ReleaseCapture { edge: Edge, pos: Option<f32> },
    /// Begin keyboard-only capture (Split Keyboard mode: mouse stays free locally).
    BeginKeyboardCapture,
    /// End keyboard-only capture cleanly.
    EndKeyboardCapture,
    /// Begin emulating remote input, positioning cursor at `entry_edge` & normalized `pos` (0.0..=1.0).
    BeginEmulation { entry_edge: Edge, pos: f32 },
    /// End emulation and release all virtual keys/buttons.
    EndEmulation,
    /// Emulate relative mouse movement.
    EmulateMouseMove { dx: f64, dy: f64 },
    /// Emulate mouse button (Linux evdev button code).
    EmulateMouseButton { button: u32, pressed: bool },
    /// Emulate scroll wheel (in wheel detents: positive dy = down, positive dx = right).
    EmulateMouseScroll { dx: f64, dy: f64 },
    /// Emulate key press/release (Linux evdev keycode).
    EmulateKey { evdev: u32, pressed: bool },
    /// Release all currently held virtual keys & mouse buttons (when `force_modifiers` is true,
    /// also unstick any OS modifier key currently reported down).
    ReleaseAllEmulated {
        #[allow(dead_code)]
        force_modifiers: bool,
    },
    /// Shut down platform thread cleanly.
    Shutdown,
}

pub struct PlatformHandle {
    pub cmd_tx: mpsc::UnboundedSender<PlatformCommand>,
    pub event_rx: mpsc::UnboundedReceiver<PlatformEvent>,
    wake_fn: Box<dyn Fn() + Send + Sync>,
}

impl PlatformHandle {
    pub fn send(&self, cmd: PlatformCommand) {
        let _ = self.cmd_tx.send(cmd);
        (self.wake_fn)();
    }
}

pub fn spawn_platform() -> PlatformHandle {
    #[cfg(target_os = "linux")]
    {
        linux::spawn_linux_platform()
    }
    #[cfg(target_os = "windows")]
    {
        windows::spawn_windows_platform()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let (cmd_tx, _cmd_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let _ = event_tx.send(PlatformEvent::Error(
            "Unsupported OS for native input capture/emulation".into(),
        ));
        PlatformHandle {
            cmd_tx,
            event_rx,
            wake_fn: Box::new(|| {}),
        }
    }
}
