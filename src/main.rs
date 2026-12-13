mod agent;
mod card;
mod config;
mod constraints;
mod eviction;
mod executor;
mod history;
mod quarantine;
mod memory;
mod toolgrammar;
mod tools;
mod tui;
mod verify;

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
    PathBuf::from(format!("{}/.local/share/diet", home()))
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

fn server_model(cfg: &Config) -> Option<String> {
    let models_url = format!("{}/models", cfg.api.trim_end_matches('/'));
    Config::client()
        .get(models_url)
        .timeout(Duration::from_secs(2))
        .send().ok()?
        .json::<serde_json::Value>().ok()?["data"][0]["id"].as_str().map(str::to_string)
}

fn stop_tracked_server() -> bool {
    let pid_path = pidfile();
    let tracked = fs::read_to_string(&pid_path).ok().and_then(|s| s.trim().parse::<u32>().ok());
    let pid = tracked.filter(|pid| *pid > 1 && is_our_server(*pid)).or_else(|| {
        let _ = fs::remove_file(&pid_path);
        find_local_server()
    });
    let Some(pid) = pid else { return false; };
    let stopped = Command::new("kill").args(["-9", &pid.to_string()]).status().map(|s| s.success()).unwrap_or(false);
    let _ = fs::remove_file(pid_path);
    stopped
}

fn is_our_server(pid: u32) -> bool {
    let args = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let args: Vec<String> = args.split(|b| *b == 0).map(|b| String::from_utf8_lossy(b).into_owned()).collect();
    args.iter().any(|a| a.ends_with("llama-server")) && args.windows(2).any(|w| w[0] == "--port" && w[1] == "8080")
}

fn find_local_server() -> Option<u32> {
    fs::read_dir("/proc").ok()?.flatten().find_map(|entry| {
        let pid = entry.file_name().to_string_lossy().parse::<u32>().ok()?;
        is_our_server(pid).then_some(pid)
    })
}

fn ensure_local_server(cfg: &Config) -> bool {
    if health(cfg) {
        match server_model(cfg) {
            Some(loaded) if loaded == cfg.model => return true,
            Some(loaded) => {
                eprintln!("Diet server has {loaded} loaded; switching it to {}.", cfg.model);
                if !stop_tracked_server() {
                    eprintln!("That server has no valid Diet PID record, so I can't safely stop it. Close the old llama-server and launch Diet again.");
                    return false;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            None => {
                eprintln!("Diet couldn't identify the model currently loaded by the local server.");
                return false;
            }
        }
    }
    match spawn_server(cfg) {
        Ok(pid) => {
            let source = if cfg.model_file.starts_with("hf:") { "downloads the model from Hugging Face on first load" } else { "loads the local model file" };
            eprintln!("Starting {} (pid {pid}); this {source}.", cfg.model);
            wait_health(cfg, 180) && server_model(cfg).as_deref() == Some(cfg.model.as_str())
        }
        Err(e) => {
            eprintln!("failed to start llama-server: {e}");
            false
        }
    }
}

fn spawn_server(_cfg: &Config) -> std::io::Result<u32> {
    let _ = fs::create_dir_all(state_dir());
    let server = format!("{}/llama.cpp/build/bin/llama-server", home());
    let model = if _cfg.model_file.is_empty() { format!("{}/models/qwen3-coder-30b/Qwen3-Coder-30B-A3B-Instruct-IQ4_XS.gguf", home()) } else { _cfg.model_file.clone() };
    let host = env_or("DIET_HOST", "127.0.0.1");
    let port = env_or("DIET_PORT", "8080");
    let cpu_moe = env_or("DIET_CPU_MOE", "40");
    let ctx = _cfg.ctx.to_string();
    let threads = env_or("DIET_THREADS", "8");
    // P4.2: keep the first N prompt tokens on a context shift. Off by default: Qwen3.5 can't
    // shift its KV cache in this llama.cpp build, so the setting has no effect (docs/attention-sinks.md).
    let keep = env_or("DIET_KEEP", "0");
    let log = fs::File::create(logfile())?;
    let log_err = log.try_clone()?;
    // setsid: run llama-server in a new session (survives terminal close); its pid == server pid
    let mut command = Command::new("setsid");
    command.arg(&server);
    if let Some(repo) = model.strip_prefix("hf:") {
        command.args(["-hf", repo]);
    } else {
        command.args(["-m", &model]);
    }
    let child = command
        .args(["--host", &host, "--port", &port, "-a", &_cfg.model, "--jinja",
               "-ngl", "99", "--n-cpu-moe", &cpu_moe, "-c", &ctx, "--parallel", "1", "-fa", "on",
               "--cache-type-k", "q8_0", "--cache-type-v", "q8_0", "-t", &threads, "--keep", &keep])
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err))
        .spawn()?;
    let pid = child.id();
    let _ = fs::write(pidfile(), pid.to_string());
    Ok(pid)
}

fn model_setup() {
    use std::io::{self, Write};
    let cfg = Config::load();
    println!("Choose how Diet loads its model:");
    println!("  1) Recommended: Qwen3-30B-A3B-abliterated (local)");
    println!("  2) Another Hugging Face GGUF repo (local)");
    println!("  3) A downloaded GGUF file (local)");
    println!("  4) An already-running OpenAI-compatible API (LM Studio, Ollama, etc.)");
    print!("Choice [1]: "); let _ = io::stdout().flush();
    let mut choice = String::new();
    if io::stdin().read_line(&mut choice).is_err() { return; }
    let choice = choice.trim();
    let ask = |label: &str, current: &str| -> String {
        print!("{label} [{current}]: "); let _ = io::stdout().flush();
        let mut value = String::new();
        if io::stdin().read_line(&mut value).is_err() { return current.to_string(); }
        let value = value.trim(); if value.is_empty() { current.to_string() } else { value.to_string() }
    };
    let (api, model, model_file) = match choice {
        "" | "1" => (
            "http://127.0.0.1:8080/v1".to_string(),
            "huihui-ai/Qwen3-30B-A3B-abliterated".to_string(),
            "hf:Sowkwndms/Qwen3-30B-A3B-abliterated-Q4_K_M-GGUF:Q4_K_M".to_string(),
        ),
        "2" => {
            let input = ask("Hugging Face GGUF repo or URL", "owner/repo");
            let repo = input.trim_start_matches("https://huggingface.co/").trim_end_matches('/');
            if repo == "huihui-ai/Qwen3-30B-A3B-abliterated" {
                (
                    "http://127.0.0.1:8080/v1".to_string(),
                    "huihui-ai/Qwen3-30B-A3B-abliterated".to_string(),
                    "hf:Sowkwndms/Qwen3-30B-A3B-abliterated-Q4_K_M-GGUF:Q4_K_M".to_string(),
                )
            } else {
                let quant = ask("Quantization", "Q4_K_M");
                let model = format!("{repo}:{quant}");
                ("http://127.0.0.1:8080/v1".to_string(), model.clone(), format!("hf:{model}"))
            }
        }
        "3" => {
            let path = ask("Path to downloaded .gguf file", "");
            let model = ask("Model ID sent to the server", &cfg.model);
            ("http://127.0.0.1:8080/v1".to_string(), model, path)
        }
        "4" => {
            let api = ask("OpenAI-compatible API base URL (ending in /v1)", "http://127.0.0.1:11434/v1");
            if api.contains("huggingface.co") {
                eprintln!("That is a Hugging Face model page, not an API endpoint. Choose option 1 or 2 for a Hugging Face model.");
                return;
            }
            let model = ask("Model ID from that server", &cfg.model);
            (api, model, String::new())
        }
        _ => {
            eprintln!("Choose 1, 2, 3, or 4.");
            return;
        }
    };
    match Config::save_model_settings(&api, &model, &model_file) {
        Ok(()) => println!("Saved model {model}. Run `diet` to launch it."),
        Err(e) => eprintln!("Could not save settings: {e}"),
    }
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
    if std::env::var("DIET_INWIN").is_ok() || std::env::var("DIET_NO_WINDOW").is_ok() {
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
        .args(["-f", "kitty", "--title", "diet",
               "-o", &format!("background_image={}", bg.display()),
               "-o", "background_image_layout=scaled",
               "-e", "env", "DIET_INWIN=1"])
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
        "model" | "models" => model_setup(),
        "help" | "--help" | "-h" => println!("diet [chat]\n  diet model   choose API URL, model ID, or local GGUF\n  diet serve   start the built-in llama.cpp server\n  diet status | stop | logs"),
        "status" => {
            if cfg.uses_builtin_server() {
                if health(&cfg) {
                    println!("up on :8080; model: {}", server_model(&cfg).unwrap_or_else(|| "unknown".into()));
                } else {
                    println!("down; configured model: {}", cfg.model);
                }
            } else {
                println!("external endpoint: {} (status not probed)", cfg.api);
            }
        }
        "stop" => stop_server(&cfg),
        "run" => {
            let prompt = std::env::args().skip(2).collect::<Vec<_>>().join(" ");
            if prompt.trim().is_empty() {
                eprintln!("usage: diet run \"<prompt>\"");
                std::process::exit(2);
            }
            if cfg.uses_builtin_server() && !ensure_local_server(&cfg) {
                eprintln!("server not up — start it with `diet serve`");
                std::process::exit(1);
            }
            memory::write_index(&cfg);
            std::process::exit(agent::run_once(&cfg, &prompt));
        }
        "logs" => {
            let _ = Command::new("tail").arg("-f").arg(logfile()).status();
        }
        "serve" | "server" => {
            if !cfg.uses_builtin_server() {
                eprintln!("Using external model server at {}; start it in its own app, then run `diet`", cfg.api);
                return;
            }
            if ensure_local_server(&cfg) {
                println!("ready on :8080 with {}", cfg.model);
            }
        }
        _ => {
            // default: ensure the server, open our own window, run the TUI
            if cfg.uses_builtin_server() {
                ensure_local_server(&cfg);
            }
            if maybe_open_window() {
                return;
            }
            memory::write_index(&cfg);
            if let Err(e) = tui::run(cfg) {
                eprintln!("diet error: {e}");
            }
        }
    }
}
