use std::path::PathBuf;

#[derive(Clone)]
pub struct Config {
    pub api: String,     // e.g. http://127.0.0.1:8080/v1
    pub model: String,
    pub vault: PathBuf,
    pub share: PathBuf,
    pub model_file: String,
    pub ctx: usize, // total context window in tokens; the server's -c and the compaction budget
}

pub const DEFAULT_CTX: usize = 27648; // 27k: sized for an 8 GB RTX 2070 with q8_0 KV cache

impl Config {
    pub fn load() -> Self {
        let home = std::env::var("HOME").unwrap_or_default();
        let saved = read_settings(&home);
        let api = std::env::var("DIET_API").ok().or_else(|| saved.get("api").cloned())
            .unwrap_or_else(|| "http://127.0.0.1:8080/v1".to_string());
        let model = std::env::var("DIET_MODEL").ok().or_else(|| saved.get("model").cloned())
            .unwrap_or_else(|| "huihui-ai/Qwen3-30B-A3B-abliterated".to_string());
        let model_file = std::env::var("DIET_MODEL_FILE").ok().or_else(|| saved.get("model_file").cloned())
            .unwrap_or_else(|| "hf:Sowkwndms/Qwen3-30B-A3B-abliterated-Q4_K_M-GGUF:Q4_K_M".to_string());
        let vault = std::env::var("DIET_VAULT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(format!("{home}/.local/share/diet/notes")));
        let share = PathBuf::from(format!("{home}/.local/share/diet"));
        let ctx = std::env::var("DIET_CTX").ok().or_else(|| saved.get("ctx").cloned())
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_CTX);
        Config { api, model, vault, share, model_file, ctx }
    }

    pub fn ctx_window(&self) -> usize {
        self.ctx
    }

    pub fn save_model_settings(api: &str, model: &str, model_file: &str) -> std::io::Result<()> {
        let home = std::env::var("HOME").unwrap_or_default();
        let path = PathBuf::from(home).join(".config/diet/config");
        if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
        let content = format!("api={api}\nmodel={model}\nmodel_file={model_file}\n");
        std::fs::write(path, content)
    }

    // long-term vault: curated durable notes, auto-recalled at each turn
    pub fn mem_dir(&self) -> PathBuf {
        self.vault.join("memory")
    }
    // short-term vault: session/working memory and offloaded context, read on demand
    pub fn st_dir(&self) -> PathBuf {
        self.vault.join("short-term")
    }
    pub fn health_url(&self) -> String {
        format!("{}/health", self.api.trim_end_matches("/v1"))
    }
    pub fn chat_url(&self) -> String {
        format!("{}/chat/completions", self.api)
    }

    pub fn uses_builtin_server(&self) -> bool {
        self.api == "http://127.0.0.1:8080/v1"
    }

    // P7.4: connections are reused by default (DIET_KEEPALIVE=0 turns it off). llama.cpp can close
    // an idle socket and the next request then fails; the retry loop covers that case.
    pub fn client() -> reqwest::blocking::Client {
        let keep = std::env::var("DIET_KEEPALIVE").map(|v| v != "0").unwrap_or(true);
        let builder = reqwest::blocking::Client::builder().connect_timeout(std::time::Duration::from_secs(5));
        let builder = if keep { builder } else { builder.pool_max_idle_per_host(0) };
        builder.build().unwrap_or_else(|_| reqwest::blocking::Client::new())
    }
}

fn read_settings(home: &str) -> std::collections::HashMap<String, String> {
    let path = PathBuf::from(home).join(".config/diet/config");
    std::fs::read_to_string(path).unwrap_or_default().lines().filter_map(|line| {
        let (k, v) = line.split_once('=')?;
        Some((k.trim().to_string(), v.trim().to_string()))
    }).collect()
}
