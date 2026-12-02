use std::path::PathBuf;

#[derive(Clone)]
pub struct Config {
    pub api: String,     // e.g. http://127.0.0.1:8080/v1
    pub model: String,
    pub vault: PathBuf,
    pub share: PathBuf,
}

impl Config {
    pub fn load() -> Self {
        let home = std::env::var("HOME").unwrap_or_default();
        let api = std::env::var("ORPLECODE_API")
            .unwrap_or_else(|_| "http://127.0.0.1:8080/v1".to_string());
        let model = std::env::var("ORPLECODE_MODEL")
            .unwrap_or_else(|_| "qwen3-coder-30b".to_string());
        let vault = std::env::var("ORPLECODE_VAULT")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(format!("{home}/Documents/Obsidian Vault")));
        let share = PathBuf::from(format!("{home}/.local/share/orplecode"));
        Config { api, model, vault, share }
    }

    // long-term vault: curated durable notes, auto-recalled at each turn
    pub fn mem_dir(&self) -> PathBuf {
        self.vault.join("orplecode-memory")
    }
    // short-term vault: session/working memory and offloaded context, read on demand
    pub fn st_dir(&self) -> PathBuf {
        self.vault.join("orplecode-short-term")
    }
    pub fn health_url(&self) -> String {
        format!("{}/health", self.api.trim_end_matches("/v1"))
    }
    pub fn chat_url(&self) -> String {
        format!("{}/chat/completions", self.api)
    }

    // Fresh connection per request: llama.cpp closes idle keep-alive sockets,
    // and reusing a dead one throws "error sending request for url".
    pub fn client() -> reqwest::blocking::Client {
        reqwest::blocking::Client::builder()
            .pool_max_idle_per_host(0)
            .connect_timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap_or_else(|_| reqwest::blocking::Client::new())
    }
}
