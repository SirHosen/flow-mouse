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
use std::path::PathBuf;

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

fn main() {
    install_crash_logger();
    let args: Vec<String> = std::env::args().collect();
    let mut headless = false;
    let mut config_path = AppConfig::default_path();
    let mut port_override: Option<u16> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--headless" | "--daemon" => headless = true,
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
                       --headless, --daemon    Run without GUI window\n\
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

    let mut cfg = AppConfig::load_from(&config_path);
    if let Some(p) = port_override {
        cfg.port = p;
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start tokio runtime");

    let engine = engine::spawn_engine(rt.handle(), config_path, cfg);

    if headless {
        println!("LAN Flow running in headless mode. Press Ctrl+C to stop.");
        let snap = engine.snapshot.clone();
        let tx = engine.action_tx.clone();
        rt.block_on(async move {
            let mut next_seq = 0u64;
            let mut tick = tokio::time::interval(std::time::Duration::from_millis(300));
            loop {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {
                        let _ = tx.send(engine::UiAction::Shutdown);
                        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                        break;
                    }
                    _ = tick.tick() => {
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
    } else if let Err(e) = ui::run_gui(engine) {
        eprintln!("Failed to open GUI window: {e}");
    }
}
