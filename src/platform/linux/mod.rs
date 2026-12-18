pub mod clipboard;
pub mod wayland;

use crate::platform::PlatformHandle;

pub fn spawn_linux_platform() -> PlatformHandle {
    wayland::spawn_wayland_backend()
}
