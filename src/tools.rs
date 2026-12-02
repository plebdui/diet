use crate::config::Config;
use crate::memory;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAX_OUT: usize = 6000;

fn trunc(s: String) -> String {
    if s.chars().count() <= MAX_OUT {
        s
    } else {
        let cut: String = s.chars().take(MAX_OUT).collect();
        format!("{cut}\n…[truncated]")
    }
}

pub fn expanduser(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(p)
}

fn tool_bash(cmd: &str) -> String {
    let mut child = match Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return format!("[error spawning: {e}]"),
    };
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if start.elapsed() > Duration::from_secs(180) {
                    let _ = child.kill();
                    return "[timed out after 180s]".into();
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return format!("[error: {e}]"),
        }
    }
    let out = child.wait_with_output().unwrap();
    let mut s = String::from_utf8_lossy(&out.stdout).to_string();
    if !out.stderr.is_empty() {
        s.push_str("\n[stderr]\n");
        s.push_str(&String::from_utf8_lossy(&out.stderr));
    }
    if !out.status.success() {
        s = format!("[exit {}]\n{s}", out.status.code().unwrap_or(-1));
    }
    if s.trim().is_empty() {
        "[no output]".into()
    } else {
        trunc(s)
    }
}

fn tool_read(path: &str) -> String {
    match fs::read_to_string(expanduser(path)) {
        Ok(s) => trunc(s),
        Err(e) => format!("[error: {e}]"),
    }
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
          "parameters":{"type":"object","properties":{"title":{"type":"string"}},"required":["title"]}}}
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
        "memory_search" => memory::t_search(cfg, s(args, "query")),
        "memory_read" => memory::t_read(cfg, s(args, "title")),
        "memory_list" => memory::t_list(cfg),
        "memory_save" => memory::t_save(cfg, s(args, "title"), s(args, "content"), s(args, "category"), s(args, "related"), s(args, "tags")),
        "memory_append" => memory::t_append(cfg, s(args, "title"), s(args, "content")),
        "memory_delete" => memory::t_delete(cfg, s(args, "title")),
        other => format!("[unknown tool {other}]"),
    }
}

pub fn is_mem_write(name: &str) -> bool {
    matches!(name, "memory_save" | "memory_append" | "memory_delete")
}
pub fn is_mem_read(name: &str) -> bool {
    matches!(name, "memory_search" | "memory_read" | "memory_list")
}

pub fn system_prompt(cfg: &Config) -> String {
    let mut parts: Vec<String> = Vec::new();
    for cand in [cfg.vault.join("Rules.md"), cfg.mem_dir().join("Rules.md")] {
        if let Ok(t) = fs::read_to_string(&cand) {
            parts.push(format!(
                "# RULES — always follow these, in every task and reply\n\n{}",
                t.trim()
            ));
            break;
        }
    }
    for f in [cfg.share.join("memory-guide.md"), cfg.share.join("catalog.md")] {
        if let Ok(t) = fs::read_to_string(&f) {
            parts.push(t.trim().to_string());
        }
    }
    parts.push(
        "You are orplecode, a terminal coding agent on the user's machine. Use the tools to \
         actually run commands and read/write/edit files — don't just describe. Work in the \
         current directory. Be terse.\n\n\
         VERIFY YOUR WORK. After write_file/edit_file, the tool reports a syntax check: '✓ \
         syntax check passed' or '✗ SYNTAX ERROR …'. If you see ✗, fix that file immediately \
         before doing anything else. For languages with no auto-check (Rust, C/C++, Go, etc.), \
         build or run the program yourself with bash (e.g. `cargo build`, `gcc … && ./a.out`, \
         `python3 file.py`) and fix every error it reports. Do NOT end your turn until the \
         program you were asked to write actually runs with no errors — a half-written or \
         erroring program is a failed task."
            .to_string(),
    );
    parts.join("\n\n---\n\n")
}
