use crate::config::Config;
use crate::memory;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_OUT: usize = 2500; // Reduced to 2500 as requested

// Circuit breaker tracking
static CIRCUIT_BREAKER: OnceLock<Mutex<CircuitBreaker>> = OnceLock::new();

struct CircuitBreaker {
    calls: Vec<(String, String)>, // (tool_name, args_hash)
    consecutive_errors: u32,
}

impl CircuitBreaker {
    fn new() -> Self {
        Self {
            calls: Vec::with_capacity(6),
            consecutive_errors: 0,
        }
    }

    fn record_call(&mut self, tool_name: &str, args_hash: &str) {
        // Remove oldest call if we're at capacity
        if self.calls.len() >= 6 {
            self.calls.remove(0);
        }
        self.calls.push((tool_name.to_string(), args_hash.to_string()));
    }

    fn is_duplicate_call(&self, tool_name: &str, args_hash: &str) -> bool {
        self.calls.iter().any(|(name, hash)| name == tool_name && hash == args_hash)
    }

    fn increment_errors(&mut self) {
        self.consecutive_errors += 1;
    }

    fn reset_errors(&mut self) {
        self.consecutive_errors = 0;
    }
}

fn get_circuit_breaker() -> &'static Mutex<CircuitBreaker> {
    CIRCUIT_BREAKER.get_or_init(|| Mutex::new(CircuitBreaker::new()))
}

fn hash_args(args: &str) -> String {
    use std::hash::{Hash, Hasher};
    use std::collections::hash_map::DefaultHasher;

    let mut hasher = DefaultHasher::new();
    args.hash(&mut hasher);
    hasher.finish().to_string()
}

fn trunc(s: String) -> String {
    let total = s.chars().count();
    if total <= MAX_OUT {
        return s;
    }
    // Keep head and tail, each cut back to a line break when one is close, and say how to see the rest.
    let half = MAX_OUT / 2;
    let head: String = s.chars().take(half).collect();
    let head = match head.rfind('\n') {
        Some(i) if i > head.len() / 2 => head[..i].to_string(),
        _ => head,
    };
    let tail: String = s.chars().skip(total - half).collect();
    let tail = match tail.find('\n') {
        Some(i) if i < tail.len() / 2 => tail[i + 1..].to_string(),
        _ => tail,
    };
    let omitted = total - head.chars().count() - tail.chars().count();
    format!("{head}\n...[{omitted} chars omitted — narrow the request (read_file offset/limit, or grep) to see them]...\n{tail}")
}

pub fn expanduser(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(p)
}

// Runs `cmd` to completion (or kills it after `timeout`), returning
// (success, combined stdout+stderr). Shared by the bash tool and self_build.
fn run_with_timeout(mut cmd: Command, timeout: Duration) -> (bool, String) {
    use std::io::Read;
    use std::sync::{Arc, Mutex};
    let mut child = match cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => return (false, format!("[error spawning: {e}]")),
    };
    // Drain both pipes on their own threads, so a background child holding them open can't block us.
    let out_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let err_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let mut readers = Vec::new();
    for (pipe, buf) in [
        child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
        child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .zip([out_buf.clone(), err_buf.clone()])
    {
        if let Some(mut pipe) = pipe {
            readers.push(std::thread::spawn(move || {
                let mut tmp = [0u8; 4096];
                loop {
                    match pipe.read(&mut tmp) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.lock().unwrap().extend_from_slice(&tmp[..n]),
                    }
                }
            }));
        }
    }
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return (false, format!("[timed out after {}s]", timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return (false, format!("[error: {e}]")),
        }
    };
    // The shell has exited. Give the pipes two seconds to close; a background process
    // (e.g. `server &`) may keep them open, and we return what we have rather than wait.
    let drain = Instant::now();
    while readers.iter().any(|r| !r.is_finished()) && drain.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut s = String::from_utf8_lossy(&out_buf.lock().unwrap()).to_string();
    let err = err_buf.lock().unwrap().clone();
    if !err.is_empty() {
        s.push_str("\n[stderr]\n");
        s.push_str(&String::from_utf8_lossy(&err));
    }
    let ok = status.success();
    if !ok {
        s = format!("[exit {}]\n{s}", status.code().unwrap_or(-1));
    }
    (ok, if s.trim().is_empty() { "[no output]".into() } else { s })
}

fn tool_bash(cmd: &str) -> String {
    let mut c = Command::new("sh");
    c.arg("-c").arg(cmd);
    let (_, out) = run_with_timeout(c, Duration::from_secs(180));
    trunc(out)
}

// ---------- self-modification (guarded) ----------
// diet may edit its own source with the normal file tools, but the only
// way a change actually reaches the running program is through self_build:
// it compiles first and refuses to touch the installed binary on failure, so
// a bad edit can't brick the agent. self_rollback restores the last good
// binary if a build that did install turns out to misbehave.
fn self_src_dir() -> PathBuf {
    expanduser("~/diet")
}
fn self_bin_path() -> PathBuf {
    expanduser("~/.local/bin/diet")
}
fn self_bak_path() -> PathBuf {
    expanduser("~/.local/bin/diet.bak")
}

fn tool_self_build() -> String {
    let src = self_src_dir();
    if !src.join("Cargo.toml").exists() {
        return format!("[error: no Cargo.toml at {} — can't self-build]", src.display());
    }
    let mut c = Command::new("cargo");
    c.args(["build", "--release"]).current_dir(&src);
    let (ok, out) = run_with_timeout(c, Duration::from_secs(300));
    if !ok {
        return format!(
            "✗ BUILD FAILED — installed binary untouched, still running the old version.\n{}",
            trunc(out)
        );
    }
    let built = src.join("target/release/diet");
    let bin = self_bin_path();
    let bak = self_bak_path();
    if bin.exists() {
        if let Err(e) = fs::copy(&bin, &bak) {
            return format!("[build ok, but failed to back up current binary: {e} — aborted install]");
        }
    }
    // --remove-destination: unlink first so this works even while the old
    // binary is still running (open fds keep working on the deleted inode).
    match fs::remove_file(&bin).or(Ok(())).and_then(|_| fs::copy(&built, &bin).map(|_| ())) {
        Ok(_) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = fs::metadata(&bin) {
                    let mut perm = meta.permissions();
                    perm.set_mode(0o755);
                    let _ = fs::set_permissions(&bin, perm);
                }
            }
            "✓ build passed, installed to ~/.local/bin/diet. Any already-running diet session \
             keeps using the old code until it's restarted. If the new version misbehaves, call \
             self_rollback."
                .to_string()
        }
        Err(e) => format!("[build ok, but install failed: {e}]"),
    }
}

fn tool_self_rollback() -> String {
    let bak = self_bak_path();
    if !bak.exists() {
        return "[error: no backup at ~/.local/bin/diet.bak — nothing to roll back to]".into();
    }
    let bin = self_bin_path();
    match fs::remove_file(&bin).or(Ok(())).and_then(|_| fs::copy(&bak, &bin).map(|_| ())) {
        Ok(_) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = fs::metadata(&bin) {
                    let mut perm = meta.permissions();
                    perm.set_mode(0o755);
                    let _ = fs::set_permissions(&bin, perm);
                }
            }
            "✓ restored the previous binary. Restart diet to use it.".to_string()
        }
        Err(e) => format!("[error restoring backup: {e}]"),
    }
}

// P10.1: the last content read per path. A re-read of a changed file returns only the changed
// block when that is clearly smaller than the file; otherwise the whole file as before.
static READ_CACHE: std::sync::Mutex<Option<std::collections::HashMap<String, String>>> = std::sync::Mutex::new(None);

pub(crate) fn diff_block(old: &str, new: &str) -> Option<(usize, usize, Vec<String>)> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let prefix = a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count();
    let max_suffix = a.len().min(b.len()) - prefix;
    let suffix = (0..max_suffix).take_while(|&i| a[a.len() - 1 - i] == b[b.len() - 1 - i]).count();
    if prefix + suffix == a.len() && prefix + suffix == b.len() {
        return None; // identical
    }
    let new_mid: Vec<String> = b[prefix..b.len() - suffix].iter().map(|l| l.to_string()).collect();
    Some((prefix + 1, a.len() - suffix, new_mid))
}

fn tool_read(path: &str) -> String {
    let full_path = expanduser(path);
    let content = match fs::read_to_string(&full_path) {
        Ok(s) => s,
        Err(e) => return format!("[error: {e}]"),
    };
    let key = full_path.display().to_string();
    let mut guard = READ_CACHE.lock().unwrap();
    let cache = guard.get_or_insert_with(std::collections::HashMap::new);
    let previous = cache.insert(key.clone(), content.clone());
    if let Some(old) = previous {
        if old != content {
            if let Some((start, end, new_mid)) = diff_block(&old, &content) {
                let block = format!("[changed since your last read of {path}: lines {start}-{end} now read]\n{}", new_mid.join("\n"));
                // Use the diff only when it is well under the full file (below 60%).
                if block.len() * 10 < content.len() * 6 {
                    return block;
                }
            }
        }
    }
    trunc(content)
}

// Syntax-check a freshly written file so errors come straight back to the model.
// Only languages whose single-file check can't throw false errors from missing
// deps/headers — python, shell, js, json. Compiled langs are left to `bash` builds.
fn verify_file(path: &str) -> Option<String> {
    let p = expanduser(path);
    let ps = p.to_string_lossy().to_string();
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    let (prog, args): (&str, Vec<String>) = match ext.as_str() {
        "py" => ("python3", vec!["-c".into(), "import ast,sys; ast.parse(open(sys.argv[1]).read())".into(), ps]),
        "sh" | "bash" => ("bash", vec!["-n".into(), ps]),
        "js" | "mjs" | "cjs" => ("node", vec!["--check".into(), ps]),
        "json" => ("python3", vec!["-c".into(), "import json,sys; json.load(open(sys.argv[1]))".into(), ps]),
        _ => return None,
    };
    let out = Command::new(prog).args(&args).stdout(Stdio::piped()).stderr(Stdio::piped()).output().ok()?;
    if out.status.success() {
        Some("✓ syntax check passed".to_string())
    } else {
        let mut err = String::from_utf8_lossy(&out.stderr).to_string();
        if err.trim().is_empty() {
            err = String::from_utf8_lossy(&out.stdout).to_string();
        }
        let err: String = err.trim().chars().take(1500).collect();
        Some(format!("✗ SYNTAX ERROR — you must fix this before finishing:\n{err}"))
    }
}

fn with_check(msg: String, path: &str) -> String {
    match verify_file(path) {
        Some(v) => format!("{msg}\n{v}"),
        None => msg,
    }
}

fn tool_write(path: &str, content: &str) -> String {
    let p = expanduser(path);
    if let Some(parent) = p.parent() {
        let _ = fs::create_dir_all(parent);
    }
    match fs::write(&p, content) {
        Ok(_) => with_check(format!("wrote {} ({} bytes)", p.display(), content.len()), path),
        Err(e) => format!("[error: {e}]"),
    }
}

fn tool_edit(path: &str, old: &str, new: &str, all: bool) -> String {
    let p = expanduser(path);
    let txt = match fs::read_to_string(&p) {
        Ok(t) => t,
        Err(e) => return format!("[error: {e}]"),
    };
    let n = txt.matches(old).count();
    if n == 0 {
        return "[error: old string not found]".into();
    }
    if n > 1 && !all {
        return format!("[error: old string appears {n} times; pass all=true or add context]");
    }
    let replaced = txt.replace(old, new);
    match fs::write(&p, replaced) {
        Ok(_) => with_check(format!("edited {}", p.display()), path),
        Err(e) => format!("[error: {e}]"),
    }
}

fn tool_ls(path: &str) -> String {
    let p = expanduser(path);
    match fs::read_dir(&p) {
        Ok(rd) => {
            let mut names: Vec<String> = rd
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect();
            names.sort();
            if names.is_empty() {
                "[empty]".into()
            } else {
                names.join("\n")
            }
        }
        Err(e) => format!("[error: {e}]"),
    }
}

pub fn build_tools() -> Value {
    json!([
        {"type":"function","function":{"name":"bash","description":"Run a shell command and return its output.",
          "parameters":{"type":"object","properties":{"cmd":{"type":"string"}},"required":["cmd"]}}},
        {"type":"function","function":{"name":"read_file","description":"Read a text file.",
          "parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}}},
        {"type":"function","function":{"name":"write_file","description":"Write (create/overwrite) a text file.",
          "parameters":{"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"}},"required":["path","content"]}}},
        {"type":"function","function":{"name":"edit_file","description":"Replace an exact substring in a file.",
          "parameters":{"type":"object","properties":{"path":{"type":"string"},"old":{"type":"string"},"new":{"type":"string"},"all":{"type":"boolean"}},"required":["path","old","new"]}}},
        {"type":"function","function":{"name":"list_dir","description":"List a directory.",
          "parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":[]}}},
        {"type":"function","function":{"name":"memory_search","description":"Search long-term memory for words relevant to the current task; returns the best-matching notes.",
          "parameters":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}}},
        {"type":"function","function":{"name":"memory_read","description":"Read one memory note in full by its title.",
          "parameters":{"type":"object","properties":{"title":{"type":"string"}},"required":["title"]}}},
        {"type":"function","function":{"name":"memory_list","description":"List every memory (titles + categories).",
          "parameters":{"type":"object","properties":{},"required":[]}}},
        {"type":"function","function":{"name":"memory_save","description":"Save a durable fact to long-term memory. Before saving, memory_search first; reuses a near-duplicate instead of making a second note. Set category and related to build the graph.",
          "parameters":{"type":"object","properties":{"title":{"type":"string"},"content":{"type":"string"},"category":{"type":"string"},"related":{"type":"string"},"tags":{"type":"string"}},"required":["title","content"]}}},
        {"type":"function","function":{"name":"memory_append","description":"Append a dated note to an existing memory (creates it if missing).",
          "parameters":{"type":"object","properties":{"title":{"type":"string"},"content":{"type":"string"}},"required":["title","content"]}}},
        {"type":"function","function":{"name":"memory_delete","description":"Delete a memory note that is wrong or stale.",
          "parameters":{"type":"object","properties":{"title":{"type":"string"}},"required":["title"]}}},
        {"type":"function","function":{"name":"tool_find","description":"Find a tool file by part of its name. Lists path, size and hash. Does not run it.",
          "parameters":{"type":"object","properties":{"query":{"type":"string"}},"required":["query"]}}},
        {"type":"function","function":{"name":"tool_stage","description":"Copy a tool file into quarantine (not executable) and record its hash, so it can be inspected before use.",
          "parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}}},
        {"type":"function","function":{"name":"self_build","description":"Compile your own source (~/diet) and, only if the build succeeds, install it to ~/.local/bin/diet, backing up the previous binary first. If the build fails, the installed binary is left untouched and the compiler error is returned. This is the ONLY way to deploy a change you made to your own source — never install a self-built binary by hand with bash.",
          "parameters":{"type":"object","properties":{},"required":[]}}},
        {"type":"function","function":{"name":"self_rollback","description":"Restore the previous diet binary from backup, undoing the last self_build install. Use this if a self-modification you just shipped turns out to be broken or behaves worse.",
          "parameters":{"type":"object","properties":{},"required":[]}}}
    ])
}

fn s<'a>(args: &'a Value, k: &str) -> &'a str {
    args.get(k).and_then(|v| v.as_str()).unwrap_or("")
}

pub fn dispatch(cfg: &Config, name: &str, args: &Value) -> String {
    match name {
        "bash" => tool_bash(s(args, "cmd")),
        "read_file" => tool_read(s(args, "path")),
        "write_file" => tool_write(s(args, "path"), s(args, "content")),
        "edit_file" => tool_edit(
            s(args, "path"),
            s(args, "old"),
            s(args, "new"),
            args.get("all").and_then(|v| v.as_bool()).unwrap_or(false),
        ),
        "list_dir" => tool_ls(if s(args, "path").is_empty() { "." } else { s(args, "path") }),
        "tool_find" => crate::quarantine::find_in(&crate::quarantine::default_search_dirs(), s(args, "query")),
        "tool_stage" => crate::quarantine::stage(s(args, "path")),
        "memory_search" => memory::t_search(cfg, s(args, "query")),
        "memory_read" => memory::t_read(cfg, s(args, "title")),
        "memory_list" => memory::t_list(cfg),
        "memory_save" => memory::t_save(cfg, s(args, "title"), s(args, "content"), s(args, "category"), s(args, "related"), s(args, "tags")),
        "memory_append" => memory::t_append(cfg, s(args, "title"), s(args, "content")),
        "memory_delete" => memory::t_delete(cfg, s(args, "title")),
        "self_build" => tool_self_build(),
        "self_rollback" => tool_self_rollback(),
        other => format!("[unknown tool {other}]"),
    }
}

pub fn is_mem_write(name: &str) -> bool {
    matches!(name, "memory_save" | "memory_append" | "memory_delete")
}
pub fn is_mem_read(name: &str) -> bool {
    matches!(name, "memory_search" | "memory_read" | "memory_list")
}

// The prompt lives in the vault note diet-memory/System.txt so it can be
// edited in Obsidian. Frontmatter is stripped to save context tokens.
fn strip_frontmatter(s: &str) -> &str {
    let t = s.trim_start();
    match t.strip_prefix("---").and_then(|r| r.find("\n---").map(|i| &r[i + 4..])) {
        Some(body) => body.trim(),
        None => t.trim(),
    }
}

pub fn system_prompt(cfg: &Config) -> String {
    let mut parts: Vec<String> = Vec::new();

    if let Ok(content) = fs::read_to_string(cfg.mem_dir().join("System.txt")) {
        parts.push(strip_frontmatter(&content).chars().take(8000).collect());
    }
    for cand in [cfg.vault.join("Rules.txt"), cfg.mem_dir().join("Rules.txt")] {
        if let Ok(t) = fs::read_to_string(&cand) {
            parts.push(format!("# RULES — always follow these, in every task and reply\n\n{}", t.trim()));
            break;
        }
    }
    if let Ok(t) = fs::read_to_string(cfg.share.join("catalog.txt")) {
        parts.push(t.trim().to_string());
    }
    parts.push(format!("Configured model ID: `{}`.", cfg.model));
    if std::env::var("DIET_TOOLGRAMMAR").map(|v| v == "1").unwrap_or(false) {
        parts.push("To call a tool, write <<CALL name {json}>> with a JSON object of arguments. Keys are always quoted, e.g. <<CALL read_file {\"path\": \"/home/you/notes.txt\"}>>. Close every call with >>. Several calls in one reply run together. Tools: read_file {path}; write_file {path, content}; edit_file {path, old, new, all?}; bash {cmd}; list_dir {path}; memory_search {query}; memory_read {title}; memory_list {}; memory_save {title, content, category?, related?, tags?}; memory_append {title, content}; memory_delete {title}; self_build {}; self_rollback {}. Write plain text for answers.".to_string());
    }
    // P5.3: batching instruction. Independent reads in one turn run in parallel.
    parts.push("This is a terminal tool. Reply tersely: no greetings, no sign-offs, no restating the request, no explanations unless asked. Output the answer, then stop.".to_string());
    parts.push("When you need several independent reads (e.g. three files), request them all in one turn, not one per turn. The harness runs read-only calls in parallel.".to_string());
    parts.join("\n\n---\n\n")
}

#[cfg(test)]
mod schema_size {
    #[test]
    fn schema_tokens_baseline() {
        let v = super::build_tools();
        let chars = v.to_string().len();
        println!("P8.1 schema baseline: {} tools, {} chars, ~{} tokens (chars/3)", v.as_array().map(|a| a.len()).unwrap_or(0), chars, chars / 3);
    }
}

// P8.2/P8.3: send only the schemas likely to be needed this round. Core tools always;
// others when recently used (last six messages) or when the last user message points at them.
const CORE_TOOLS: &[&str] = &["read_file", "write_file", "edit_file", "bash", "list_dir", "file", "search"];

pub fn select_tools(all: &Value, messages: &[Value], escalated: bool) -> Value {
    if escalated || std::env::var("DIET_SCHEMA_DIET").map(|v| v == "0").unwrap_or(false) {
        return all.clone();
    }
    let mut want: std::collections::HashSet<String> = CORE_TOOLS.iter().map(|s| s.to_string()).collect();
    for m in messages.iter().rev().take(6) {
        if let Some(arr) = m["tool_calls"].as_array() {
            for tc in arr {
                if let Some(n) = tc["function"]["name"].as_str() {
                    want.insert(n.to_string());
                }
            }
        }
    }
    let last_user = messages
        .iter()
        .rev()
        .find(|m| m["role"].as_str() == Some("user"))
        .and_then(|m| m["content"].as_str())
        .unwrap_or("")
        .to_lowercase();
    // Ignore path-like words, so "memory.rs" or "src/tools" don't count as asking about memory.
    let prose: String = last_user
        .split_whitespace()
        .filter(|w| !w.contains('/') && !w.contains('.'))
        .collect::<Vec<_>>()
        .join(" ");
    if ["memory", "note", "remember", "recall", "save"].iter().any(|k| prose.contains(k)) {
        for n in ["memory_search", "memory_read", "memory_list", "memory_save", "memory_append", "memory_delete"] {
            want.insert(n.to_string());
        }
    }
    if ["tool", "stage", "quarantine", "find"].iter().any(|k| last_user.contains(k)) {
        want.insert("tool_find".to_string());
        want.insert("tool_stage".to_string());
    }
    if ["build", "rollback", "self"].iter().any(|k| last_user.contains(k)) {
        want.insert("self_build".to_string());
        want.insert("self_rollback".to_string());
    }
    let kept: Vec<Value> = all
        .as_array()
        .map(|a| a.iter().filter(|t| t["function"]["name"].as_str().map(|n| want.contains(n)).unwrap_or(false)).cloned().collect())
        .unwrap_or_default();
    json!(kept)
}

pub fn offered_names(tools: &Value) -> Vec<String> {
    tools.as_array().map(|a| a.iter().filter_map(|t| t["function"]["name"].as_str().map(|s| s.to_string())).collect()).unwrap_or_default()
}

#[cfg(test)]
mod schema_diet_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn core_only_for_plain_question_and_memory_for_memory_question() {
        let all = build_tools();
        let plain = select_tools(&all, &[json!({"role": "user", "content": "what does this do"})], false);
        let names = offered_names(&plain);
        assert!(names.contains(&"read_file".to_string()));
        assert!(!names.contains(&"memory_save".to_string()));
        let mem = select_tools(&all, &[json!({"role": "user", "content": "save a note about this"})], false);
        assert!(offered_names(&mem).contains(&"memory_save".to_string()));
    }

    #[test]
    fn recently_used_tool_stays_offered() {
        let all = build_tools();
        let h = vec![json!({"role": "assistant", "content": null, "tool_calls": [{"id": "x", "type": "function", "function": {"name": "self_build", "arguments": "{}"}}]})];
        assert!(offered_names(&select_tools(&all, &h, false)).contains(&"self_build".to_string()));
    }

    #[test]
    fn escalation_offers_everything() {
        let all = build_tools();
        assert_eq!(offered_names(&select_tools(&all, &[], true)).len(), offered_names(&all).len());
    }
}

#[cfg(test)]
mod background_tests {
    use super::*;

    #[test]
    fn background_child_does_not_hang_the_tool() {
        let t0 = Instant::now();
        let mut cmd = Command::new("bash");
        cmd.args(["-c", "sleep 60 & echo started"]);
        let (ok, out) = run_with_timeout(cmd, Duration::from_secs(30));
        assert!(ok, "{out}");
        assert!(out.contains("started"));
        assert!(t0.elapsed() < Duration::from_secs(10), "took {:?}", t0.elapsed());
    }
}


// P8.4: merged layout (DIET_MERGED=1). `file` covers read/edit/write; `search` covers glob and grep.
// Calls are translated back to the separate tools before dispatch.
pub fn merged_tools() -> Value {
    json!([
        {"type":"function","function":{"name":"file","description":"Work with a file on this machine. Use mode read to get a file's contents, mode edit to replace old text with new text in it, or mode write to write content into it.",
          "parameters":{"type":"object","properties":{"mode":{"type":"string","enum":["read","edit","write"]},"path":{"type":"string"},"old":{"type":"string"},"new":{"type":"string"},"content":{"type":"string"},"all":{"type":"boolean"}},"required":["mode","path"]}}},
        {"type":"function","function":{"name":"search","description":"Find files by name (type=glob, pattern like *.rs) or text (type=grep, pattern) under path.",
          "parameters":{"type":"object","properties":{"type":{"type":"string","enum":["glob","grep"]},"pattern":{"type":"string"},"path":{"type":"string"}},"required":["type","pattern","path"]}}},
        {"type":"function","function":{"name":"bash","description":"Run a shell command and return its output.",
          "parameters":{"type":"object","properties":{"cmd":{"type":"string"}},"required":["cmd"]}}},
        {"type":"function","function":{"name":"list_dir","description":"List a directory.",
          "parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}}}
    ])
}

pub fn merged_enabled() -> bool {
    std::env::var("DIET_MERGED").map(|v| v == "1").unwrap_or(false)
}

// Translate a merged call into the separate tool it stands for.
pub fn translate_merged(name: &str, args: &Value) -> (String, Value) {
    match name {
        "file" => match args["mode"].as_str().unwrap_or("read") {
            "edit" => ("edit_file".into(), json!({"path": args["path"], "old": args["old"], "new": args["new"], "all": args["all"]})),
            "write" => ("write_file".into(), json!({"path": args["path"], "content": args["content"]})),
            _ => ("read_file".into(), json!({"path": args["path"]})),
        },
        "search" => {
            let pat = args["pattern"].as_str().unwrap_or("");
            let path = args["path"].as_str().filter(|p| !p.is_empty()).unwrap_or(".");
            let cmd = match args["type"].as_str().unwrap_or("grep") {
                "glob" => format!("find {path} -name '{pat}' -not -path '*/.git/*'"),
                _ => format!("grep -rn -- '{pat}' {path}"),
            };
            ("bash".into(), json!({"cmd": cmd}))
        }
        other => (other.to_string(), args.clone()),
    }
}

#[cfg(test)]
mod read_diff_tests {
    use super::*;

    #[test]
    fn diff_block_finds_the_changed_lines() {
        let old = "a\nb\nc\nd\n";
        let new = "a\nB\nc\nd\n";
        let (s, e, mid) = diff_block(old, new).unwrap();
        assert_eq!((s, e), (2, 2));
        assert_eq!(mid, vec!["B".to_string()]);
    }

    #[test]
    fn identical_text_gives_no_block() {
        assert!(diff_block("x\ny\n", "x\ny\n").is_none());
    }

    #[test]
    fn reread_after_small_edit_returns_only_the_change() {
        let dir = std::env::temp_dir().join("diet_readdiff");
        let _ = fs::create_dir_all(&dir);
        let f = dir.join("big.txt");
        let body: String = (0..200).map(|i| format!("line {i} some text here\n")).collect();
        fs::write(&f, &body).unwrap();
        let first = tool_read(f.to_str().unwrap());
        assert!(first.contains("line 150"));
        fs::write(&f, body.replace("line 150 some text here", "line 150 CHANGED")).unwrap();
        let second = tool_read(f.to_str().unwrap());
        assert!(second.starts_with("[changed since"), "{second}");
        assert!(second.contains("CHANGED"));
        assert!(second.len() < first.len() / 5);
    }
}
