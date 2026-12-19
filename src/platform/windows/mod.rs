pub mod capture;
pub mod clipboard;
pub mod emulate;
pub mod tray;

use crate::platform::PlatformHandle;

pub fn spawn_windows_platform() -> PlatformHandle {
    capture::spawn_windows_backend()
}
