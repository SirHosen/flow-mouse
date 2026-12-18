# LAN Flow

Simple, fast cross-platform **Software KVM** written in Rust for sharing **mouse, keyboard, and clipboard (Text + PNG images)** over LAN between **Linux (Wayland / Hyprland / wlroots)** and **Windows**.

## Features
- **Zero-hassle discovery**: Automatically finds other PCs running LAN Flow on the same Wi-Fi/LAN via UDP broadcast (`24801`), plus smart hostname lookup (automatically falls back to `.local` mDNS).
- **Simple pairing**: Short shared Pairing Key (default `lanflow`) with challenge-response authentication + **AES-256-GCM** encrypted transport — no certificate fingerprints to copy.
- **Native Wayland (Hyprland / wlroots)**:
  - Input capture via `zwlr_layer_shell_v1` + `zwp_pointer_constraints_v1` + `zwp_relative_pointer_v1` + `zwp_keyboard_shortcuts_inhibit_v1` (Super / Alt+Tab forwarded cleanly).
  - Input emulation via `zwlr_virtual_pointer_v1` + `zwp_virtual_keyboard_v1`.
  - Background clipboard sync via `zwlr_data_control_v1` (no window focus needed).
- **Native Windows client**:
  - Input emulation via Win32 `SendInput` (hardware scancodes incl. extended keys, multi-monitor virtual desktop, side buttons, V/H scroll).
  - Input capture via `WH_MOUSE_LL` + `WH_KEYBOARD_LL` hooks.
  - Low-CPU clipboard sync via `GetClipboardSequenceNumber` + Win32 text & bitmap image conversion.
- **Dedicated clipboard stream**: Large screenshot PNGs transfer on a separate TCP stream (`24800`) so mouse movement never lags.
- **Safety first**: Edge barriers only activate when a peer is connected, stuck keys auto-release on disconnect/leave, and emergency cursor release works anytime with **`Ctrl + Alt + Backspace`** or **`Ctrl + Shift + F12`**.

## Quick Start

### 1. Linux (Hyprland / Wayland)
```bash
cargo build --release
./target/release/lan-flow
```

Open firewall ports if UFW is active:
```bash
sudo ufw allow 24800/tcp
sudo ufw allow 24801/udp
```

### 2. Windows
Option A — Build natively on Windows (PowerShell):
```powershell
.\build-windows.ps1
.\target\release\lan-flow.exe
```

Option B — Cross-compile `.exe` from Arch Linux:
```bash
./build-windows-cross.sh
```

Allow incoming traffic on Windows Firewall (Admin PowerShell, or click **Allow** on the Windows Defender popup):
```powershell
netsh advfirewall firewall add rule name="LAN Flow TCP" dir=in action=allow protocol=TCP localport=24800
netsh advfirewall firewall add rule name="LAN Flow Discovery" dir=in action=allow protocol=UDP localport=24801
```

### 3. Connect
1. Open **LAN Flow** on both Linux and Windows (both default to port `24800` and pairing key `lanflow`).
2. Your other PC appears under **Discovered on LAN** — pick its screen edge (`Right`, `Left`, `Top`, `Bottom`) and click **`+ Connect`**.
3. Move your cursor past that edge to seamlessly control the other PC. Copy text or screenshots on either PC and paste directly on the other!

### CLI / Headless Mode
```bash
lan-flow --headless            # Run without GUI window
lan-flow --port 24800          # Custom TCP port
lan-flow --config /path.toml   # Custom config path
```
