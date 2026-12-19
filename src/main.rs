#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod clipboard;
mod config;
mod discovery;
mod engine;
mod keymap;
mod network;
mod platform;
mod protocol;
mod ui;

use config::AppConfig;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

fn install_crash_logger() {
    std::panic::set_hook(Box::new(|info| {
        let log_path = AppConfig::default_path()
            .parent()
            .map(|p| p.join("crash.log"))
            .unwrap_or_else(|| PathBuf::from("lan-flow-crash.log"));
        if let Some(parent) = log_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let entry = format!("[{secs}] PANIC: {info}\n");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            use std::io::Write;
            let _ = f.write_all(entry.as_bytes());
        }
        eprintln!("{entry}");
    }));
}

#[cfg(target_os = "linux")]
fn pid_file_path(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("lan-flow.pid")
}

#[cfg(target_os = "linux")]
fn stop_existing_background_instance(config_path: &Path) {
    let path = pid_file_path(config_path);
    let Ok(txt) = std::fs::read_to_string(&path) else {
        return;
    };
    let Ok(pid) = txt.trim().parse::<i32>() else {
        let _ = std::fs::remove_file(&path);
        return;
    };
    if pid <= 1 || pid as u32 == std::process::id() {
        return;
    }
    let comm_path = format!("/proc/{pid}/comm");
    let Ok(comm) = std::fs::read_to_string(&comm_path) else {
        let _ = std::fs::remove_file(&path);
        return;
    };
    if !comm.trim().starts_with("lan-flow") {
        let _ = std::fs::remove_file(&path);
        return;
    }
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    let deadline = std::time::Instant::now() + Duration::from_millis(600);
    while std::time::Instant::now() < deadline {
        if unsafe { libc::kill(pid, 0) } != 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = std::fs::remove_file(&path);
}

#[cfg(target_os = "windows")]
fn stop_existing_background_instance(_config_path: &Path) {
    platform::windows::tray::stop_existing_background_instance();
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn stop_existing_background_instance(_config_path: &Path) {}

fn spawn_detached_self(headless: bool, config_path: &Path, port_override: Option<u16>) {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let mut cmd = std::process::Command::new(exe);
    if headless {
        cmd.arg("--headless");
    }
    cmd.arg("-c").arg(config_path);
    if let Some(p) = port_override {
        cmd.arg("-p").arg(p.to_string());
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = cmd.spawn();
}

fn main() {
    install_crash_logger();
    let args: Vec<String> = std::env::args().collect();
    let mut headless = false;
    let mut config_path = AppConfig::default_path();
    let mut port_override: Option<u16> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--headless" | "--daemon" | "--background" => headless = true,
            "-c" | "--config" => {
                if let Some(p) = args.get(i + 1) {
                    config_path = PathBuf::from(p);
                    i += 1;
                }
            }
            "-p" | "--port" => {
                if let Some(p) = args.get(i + 1).and_then(|s| s.parse::<u16>().ok()) {
                    port_override = Some(p);
                    i += 1;
                }
            }
            "-h" | "--help" => {
                println!(
                    "LAN Flow — Software KVM (Mouse, Keyboard & Clipboard over LAN)\n\n\
                     Usage: lan-flow [OPTIONS]\n\n\
                     Options:\n\
                       --headless, --daemon    Run ultra-light in background (no GPU/GUI window)\n\
                       -p, --port <PORT>       Override TCP listen port (default: 24800)\n\
                       -c, --config <PATH>     Custom config.toml path\n\
                       -h, --help              Show this help"
                );
                return;
            }
            _ => {}
        }
        i += 1;
    }

    // Seamlessly take over if an earlier background instance is already running.
    stop_existing_background_instance(&config_path);

    let mut cfg = AppConfig::load_from(&config_path);
    if let Some(p) = port_override {
        cfg.port = p;
    }

    // Keep runtime ultra-lean: 2 worker threads & 512 KiB stacks are plenty for LAN KVM traffic.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(2)
        .thread_stack_size(512 * 1024)
        .enable_all()
        .build()
        .expect("failed to start tokio runtime");

    let engine = engine::spawn_engine(rt.handle(), config_path.clone(), cfg);

    if headless {
        #[cfg(target_os = "windows")]
        {
            let reason = platform::windows::tray::run_tray_loop(engine.action_tx.clone());
            let _ = engine.action_tx.send(engine::UiAction::Shutdown);
            std::thread::sleep(Duration::from_millis(120));
            rt.shutdown_timeout(Duration::from_millis(250));
            if reason == platform::windows::tray::TrayExitReason::OpenGui {
                spawn_detached_self(false, &config_path, port_override);
            }
        }
        #[cfg(target_os = "linux")]
        {
            let pid_path = pid_file_path(&config_path);
            if let Some(parent) = pid_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&pid_path, format!("{}\n", std::process::id()));

            let interactive = unsafe { libc::isatty(1) != 0 };
            if interactive {
                println!("LAN Flow running in background mode (~6 MB RAM). Press Ctrl+C to stop.");
            }
            let snap = engine.snapshot.clone();
            let tx = engine.action_tx.clone();
            rt.block_on(async move {
                let mut sigterm =
                    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
                let mut next_seq = 0u64;
                let mut tick = tokio::time::interval(Duration::from_millis(500));
                loop {
                    tokio::select! {
                        _ = tokio::signal::ctrl_c() => {
                            let _ = tx.send(engine::UiAction::Shutdown);
                            tokio::time::sleep(Duration::from_millis(120)).await;
                            break;
                        }
                        _ = async {
                            match sigterm.as_mut() {
                                Some(s) => { s.recv().await; }
                                None => std::future::pending::<()>().await,
                            }
                        } => {
                            let _ = tx.send(engine::UiAction::Shutdown);
                            tokio::time::sleep(Duration::from_millis(120)).await;
                            break;
                        }
                        _ = tick.tick(), if interactive => {
                            let logs: Vec<(u64, String)> = {
                                let s = snap.lock().unwrap();
                                s.logs
                                    .iter()
                                    .filter(|(seq, _)| *seq >= next_seq)
                                    .cloned()
                                    .collect()
                            };
                            for (seq, line) in logs {
                                println!("{line}");
                                next_seq = seq + 1;
                            }
                        }
                    }
                }
            });
            rt.shutdown_timeout(Duration::from_millis(200));
            let _ = std::fs::remove_file(&pid_path);
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            let tx = engine.action_tx.clone();
            rt.block_on(async move {
                let _ = tokio::signal::ctrl_c().await;
                let _ = tx.send(engine::UiAction::Shutdown);
                tokio::time::sleep(Duration::from_millis(120)).await;
            });
        }
    } else {
        match ui::run_gui(engine) {
            Ok(ui::GuiExitAction::SwitchToBackground) => {
                std::thread::sleep(Duration::from_millis(120));
                rt.shutdown_timeout(Duration::from_millis(250));
                spawn_detached_self(true, &config_path, port_override);
            }
            Ok(ui::GuiExitAction::Quit) => {
                rt.shutdown_timeout(Duration::from_millis(250));
            }
            Err(e) => {
                eprintln!("Failed to open GUI window: {e}");
                rt.shutdown_timeout(Duration::from_millis(250));
            }
        }
    }
}
