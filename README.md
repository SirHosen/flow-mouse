<div align="center">

<img src="assets/logo.svg" alt="LAN Flow Logo" width="124" height="124" />

# LAN Flow

**Ultra-lightweight Software KVM written in Rust.**  
Share one mouse, keyboard, and clipboard seamlessly across **Linux (Wayland / Hyprland)** and **Windows** over your local network.

[![Build & Release](https://github.com/SirHosen/flow-mouse/actions/workflows/build.yml/badge.svg)](https://github.com/SirHosen/flow-mouse/actions/workflows/build.yml)
[![Rust](https://img.shields.io/badge/Rust-2021-orange?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Platforms](https://img.shields.io/badge/Platform-Linux%20Wayland%20%7C%20Windows-38bdf8)](#architecture)
[![Security](https://img.shields.io/badge/Crypto-AES--256--GCM-22c55e)](#security--safety)
[![License: MIT](https://img.shields.io/badge/License-MIT-94a3b8)](LICENSE)

<br />

<img src="assets/screenshot.png" alt="LAN Flow UI Preview" width="680" />

</div>

---

## Why LAN Flow?

Most software KVMs either choke on Wayland compositors, require copying long TLS fingerprints and configuring both machines manually, or ship heavy runtimes that burn RAM in the background.

**LAN Flow is engineered in pure Rust for zero-friction usability and native speed:**

- **Featherweight Native Binary** — Single self-contained executable (`~6–9 MB`) with no Electron, no WebView2, no JVM, and virtually `0%` idle CPU usage.
- **Sub-Millisecond Input Feel** — Direct `TCP_NODELAY` input stream with automatic relative mouse-move coalescing so fast flicks stay silky smooth even on Wi-Fi.
- **Non-Blocking Clipboard Sync** — Text and **PNG screenshots** travel on a **separate dedicated TCP stream**, so copying a 10 MB image never stutters a single mouse frame.
- **1-Click Automatic 2-Way Setup** — Open LAN Flow on both PCs, click **`← Left`** or **`Right →`** on *one* machine, and the other PC automatically mirrors the opposite edge. Both mice and keyboards work immediately in both directions.
- **Simple, Clutter-Free UI** — Visual screen layout map front and center; ports, pairing keys, pointer speed, and logs stay neatly tucked inside **Settings**.
- **Built-in Smart Discovery** — Automatic UDP LAN discovery plus smart `.local` mDNS fallback (no broken bare-hostname DNS headaches).

---

## Quick Start (3 Steps)

### 1. Get the Binary
- **GitHub Releases (recommended):** Download `lan-flow-windows-x86_64.exe` or `lan-flow-linux-x86_64` from the [Releases](https://github.com/SirHosen/flow-mouse/releases) page (or latest CI build under [Actions](https://github.com/SirHosen/flow-mouse/actions)).
- **Or build from source** in one command (`cargo build --release`).

### 2. Allow LAN Ports (Once per PC)

**Linux (UFW):**
```bash
sudo ufw allow 24800/tcp
sudo ufw allow 24801/udp
```

**Windows (Admin PowerShell, or click *Allow* on the Windows Defender popup):**
```powershell
netsh advfirewall firewall add rule name="LAN Flow TCP" dir=in action=allow protocol=TCP localport=24800
netsh advfirewall firewall add rule name="LAN Flow Discovery" dir=in action=allow protocol=UDP localport=24801
```

### 3. Open & Click Once
1. Launch **LAN Flow** on both your Linux and Windows PCs (same Wi-Fi / LAN).
2. Your other PC appears automatically under **Nearby Devices**.
3. Click **`Right →`** or **`← Left`** (or click any slot on the **Screen Layout** map).
4. **Done!** Move your cursor across the glowing edge from *either* PC, and copy/paste text or screenshots freely between both screens.

---

## Architecture

LAN Flow talks directly to each OS's lowest-latency native input & clipboard APIs without external daemons:

| Layer | Linux (Wayland / Hyprland / wlroots) | Windows (10 / 11) |
| :--- | :--- | :--- |
| **Input Capture** | `zwlr_layer_shell_v1` + `zwp_pointer_constraints_v1` + `zwp_relative_pointer_v1` + `zwp_keyboard_shortcuts_inhibit_v1` | Low-level Win32 hooks (`WH_MOUSE_LL` + `WH_KEYBOARD_LL`) |
| **Input Emulation** | `zwlr_virtual_pointer_v1` + `zwp_virtual_keyboard_v1` (live compositor XKB keymap) | Win32 `SendInput` (hardware PS/2 scancodes + extended keys + sub-pixel accumulator) |
| **Clipboard Sync** | Native `zwlr_data_control_v1` (event-driven background, Text + PNG) | Zero-CPU `GetClipboardSequenceNumber()` + Win32 Text & Bitmap/PNG |
| **Transport** | Dual-stream TCP (`24800`): dedicated Input (`TCP_NODELAY`) + dedicated Clipboard stream | Same encrypted wire protocol |
| **Discovery** | UDP LAN broadcast (`24801`) + smart `.local` mDNS fallback | Same UDP LAN broadcast (`24801`) |
| **UI** | Hardware-accelerated `eframe` / `egui` (`glow`) | Same single-binary `eframe` / `egui` (`opengl32.dll`) |

---

## Security & Safety

- **Encrypted & Authenticated:** Every session uses a challenge-response handshake derived from your short **Pairing Key** (default `lanflow`, changeable in **Settings**) followed by **AES-256-GCM** per-frame encryption with directional monotonic nonces.
- **Zero Stuck Keys / Trapped Cursor:**
  - Screen edge barriers only activate while a peer is actively connected.
  - All held virtual keys & mouse buttons automatically release on disconnect or edge return.
  - **Emergency release anytime:** press **`Ctrl + Alt + Backspace`** or **`Ctrl + Shift + F12`** (or click **Release** in the header).

---

## CLI / Headless Mode

Prefer running LAN Flow silently in the background or via autostart?

```bash
lan-flow --headless            # Run without GUI window
lan-flow --port 24800          # Override TCP listen port
lan-flow --config /path.toml   # Custom config file location
```

Configuration is saved automatically to:
- **Linux:** `~/.config/lan-flow/config.toml`
- **Windows:** `%APPDATA%\lan-flow\config.toml`

---

## Building from Source

### Linux (Arch / Ubuntu / Fedora)
```bash
cargo build --release
./target/release/lan-flow
```

### Windows (PowerShell)
```powershell
.\build-windows.ps1
.\target\release\lan-flow.exe
```

### Cross-Compile Windows `.exe` from Linux
```bash
./build-windows-cross.sh
```

---

## Creating a Public Release

Push a version tag to automatically trigger GitHub Actions and publish downloadable Linux & Windows binaries on the **Releases** page:

```bash
git tag v0.2.0
git push origin main --tags
```

---

## License

Released under the [MIT License](LICENSE).
