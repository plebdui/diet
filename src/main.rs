mod agent;
mod config;
mod memory;
mod tools;
mod tui;

use config::Config;
use std::fs;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

fn env_or(k: &str, d: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| d.to_string())
}
fn home() -> String {
    std::env::var("HOME").unwrap_or_default()
}
fn state_dir() -> PathBuf {
    PathBuf::from(format!("{}/.local/share/orplecode", home()))
}
fn pidfile() -> PathBuf {
    state_dir().join("server.pid")
}
fn logfile() -> PathBuf {
    state_dir().join("server.log")
}

fn health(cfg: &Config) -> bool {
    reqwest::blocking::Client::new()
        .get(cfg.health_url())
        .timeout(Duration::from_secs(2))
        .send()
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}

fn spawn_server(_cfg: &Config) -> std::io::Result<u32> {
    let _ = fs::create_dir_all(state_dir());
    let server = format!("{}/llama.cpp/build/bin/llama-server", home());
    let model = format!(
        "{}/models/qwen3-coder-30b/Qwen3-Coder-30B-A3B-Instruct-IQ4_XS.gguf",
        home()
    );
    let host = env_or("ORPLECODE_HOST", "127.0.0.1");
    let port = env_or("ORPLECODE_PORT", "8080");
    let cpu_moe = env_or("ORPLECODE_CPU_MOE", "40");
    let ctx = env_or("ORPLECODE_CTX", "24576");
    let threads = env_or("ORPLECODE_THREADS", "8");
    let log = fs::File::create(logfile())?;
    let log_err = log.try_clone()?;
    // setsid: run llama-server in a new session (survives terminal close); its pid == server pid
    let child = Command::new("setsid")
        .arg(&server)
        .args(["-m", &model, "--host", &host, "--port", &port, "-a", "qwen3-coder-30b", "--jinja",
               "-ngl", "99", "--n-cpu-moe", &cpu_moe, "-c", &ctx, "--parallel", "1", "-fa", "on",
               "--cache-type-k", "q8_0", "--cache-type-v", "q8_0", "-t", &threads])
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err))
        .spawn()?;
    let pid = child.id();
    let _ = fs::write(pidfile(), pid.to_string());
    Ok(pid)
}

fn stop_server(cfg: &Config) {
    if let Ok(pid) = fs::read_to_string(pidfile()) {
        let pid = pid.trim();
        if !pid.is_empty() {
            let _ = Command::new("kill").arg(pid).status();
            let _ = Command::new("kill").args(["-9", pid]).status();
            let _ = fs::remove_file(pidfile());
            println!("stopped");
            return;
        }
    }
    if health(cfg) {
        println!("running but no pidfile — kill it with: pkill -x llama-server");
    } else {
        println!("not running");
    }
}

fn wait_health(cfg: &Config, secs: u64) -> bool {
    for _ in 0..secs {
        if health(cfg) {
            return true;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    false
}

/// Re-launch in a dedicated kitty window with the shaded-purple background.
fn maybe_open_window() -> bool {
    if std::env::var("ORPLECODE_INWIN").is_ok() || std::env::var("ORPLECODE_NO_WINDOW").is_ok() {
        return false;
    }
    if !std::io::stdout().is_terminal() || env_or("TERM", "") != "xterm-kitty" {
        return false;
    }
    let bg = state_dir().join("background-purple.png");
    if !bg.exists() {
        return false;
    }
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(_) => return false,
    };
    let spawned = Command::new("setsid")
        .args(["-f", "kitty", "--title", "orplecode",
               "-o", &format!("background_image={}", bg.display()),
               "-o", "background_image_layout=scaled",
               "-e", "env", "ORPLECODE_INWIN=1"])
        .arg(exe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    spawned.is_ok()
}

fn main() {
    let cfg = Config::load();
    let arg = std::env::args().nth(1).unwrap_or_default();
    match arg.as_str() {
        "status" => {
            println!("{}", if health(&cfg) { "up on :8080" } else { "down" });
        }
        "stop" => stop_server(&cfg),
        "run" => {
            let prompt = std::env::args().skip(2).collect::<Vec<_>>().join(" ");
            if prompt.trim().is_empty() {
                eprintln!("usage: orplecode run \"<prompt>\"");
                std::process::exit(2);
            }
            if !health(&cfg) {
                eprintln!("server not up — start it with `orplecode serve`");
                std::process::exit(1);
            }
            memory::write_index(&cfg);
            std::process::exit(agent::run_once(&cfg, &prompt));
        }
        "logs" => {
            let _ = Command::new("tail").arg("-f").arg(logfile()).status();
        }
        "serve" | "server" => {
            if health(&cfg) {
                println!("up on :8080");
            } else {
                match spawn_server(&cfg) {
                    Ok(pid) => println!("server starting (pid {pid}) — model loads in ~1-2 min; check: orplecode status"),
                    Err(e) => eprintln!("failed to start server: {e}"),
                }
            }
        }
        _ => {
            // default: ensure the server, open our own window, run the TUI
            if !health(&cfg) {
                eprintln!("starting llama-server…");
                if spawn_server(&cfg).is_ok() {
                    wait_health(&cfg, 180);
                }
            }
            if maybe_open_window() {
                return;
            }
            memory::write_index(&cfg);
            if let Err(e) = tui::run(cfg) {
                eprintln!("orplecode error: {e}");
            }
        }
    }
}
