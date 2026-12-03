use crate::config::Config;
use crate::memory;
use crate::tools;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

pub type Shared = Arc<Mutex<Vec<Value>>>;

const MAX_TOOL_ROUNDS: usize = 40;
const CTX_WINDOW: usize = 24576;
const COMPACT_AT: usize = (0.75 * CTX_WINDOW as f64) as usize;
const KEEP_RECENT_TOOLS: usize = 4; // newest tool outputs kept full; older ones stubbed

pub enum Ev {
    Text(String),
    Tool(String),
    ToolResult(String, String),
    NewAssistant,
    Error(String),
    Compacting,
    Compacted(i64),
    TurnDone,
}

struct Call {
    id: String,
    name: String,
    arguments: String,
}

fn est_tokens(messages: &[Value]) -> i64 {
    serde_json::to_string(messages).map(|s| (s.len() / 4) as i64).unwrap_or(0)
}

// Within a single turn the tool loop keeps appending tool outputs (file reads,
// command output) and never compacts, so a big file read twice can overflow the
// context -> server 500. Stub out the OLDEST tool outputs, keeping the most recent
// ones full (the current file view) and preserving tool_call/result pairing.
fn trim_history(cfg: &Config, msgs: &Shared) {
    let mut g = msgs.lock().unwrap();
    if est_tokens(&g) < COMPACT_AT as i64 {
        return;
    }
    let tool_idx: Vec<usize> = g
        .iter()
        .enumerate()
        .filter(|(_, m)| m["role"].as_str() == Some("tool"))
        .map(|(i, _)| i)
        .collect();
    if tool_idx.len() <= KEEP_RECENT_TOOLS {
        return;
    }
    for &i in &tool_idx[..tool_idx.len() - KEEP_RECENT_TOOLS] {
        let content = match g[i]["content"].as_str() {
            Some(c) if c.len() > 80 && !c.starts_with('[') => c.to_string(),
            _ => continue,
        };
        let title = memory::offload_working(cfg, &content);
        g[i]["content"] = json!(format!(
            "[earlier output saved to memory \"{title}\" to keep context small — memory_read it if you need it again]"
        ));
        if est_tokens(&g) < COMPACT_AT as i64 {
            break;
        }
    }
}

fn stream_turn(
    cfg: &Config,
    client: &reqwest::blocking::Client,
    messages: &[Value],
    tools: &Value,
    tx: &Sender<Ev>,
) -> Result<(String, Vec<Call>), String> {
    let payload = json!({
        "model": cfg.model,
        "messages": messages,
        "tools": tools,
        "tool_choice": "auto",
        "stream": true,
        "temperature": 0.2
    });
    // Retry transient transport errors (stale/closed keep-alive, server busy).
    let mut attempt = 0;
    let resp = loop {
        match client.post(cfg.chat_url()).json(&payload).send() {
            Ok(r) => break r,
            // Another client may be holding the single llama.cpp slot; wait it out
            // (up to ~20s of backoff) instead of surfacing a transport error.
            Err(_) if attempt < 8 => {
                let ms = std::cmp::min(3000u64, 250u64 << attempt);
                std::thread::sleep(std::time::Duration::from_millis(ms));
                attempt += 1;
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    if !resp.status().is_success() {
        return Err(format!("server returned {}", resp.status()));
    }
    let mut content = String::new();
    let mut calls: BTreeMap<i64, (String, String, String)> = BTreeMap::new();
    let reader = BufReader::new(resp);
    for line in reader.lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => break,
        };
        let data = match line.strip_prefix("data: ") {
            Some(d) => d,
            None => continue,
        };
        if data == "[DONE]" {
            break;
        }
        let obj: Value = match serde_json::from_str(data) {
            Ok(o) => o,
            Err(_) => continue,
        };
        let delta = &obj["choices"][0]["delta"];
        if let Some(c) = delta["content"].as_str() {
            if !c.is_empty() {
                content.push_str(c);
                let _ = tx.send(Ev::Text(c.to_string()));
            }
        }
        if let Some(tcs) = delta["tool_calls"].as_array() {
            for tc in tcs {
                let idx = tc["index"].as_i64().unwrap_or(0);
                let e = calls.entry(idx).or_insert((String::new(), String::new(), String::new()));
                if let Some(id) = tc["id"].as_str() {
                    e.0 = id.to_string();
                }
                if let Some(n) = tc["function"]["name"].as_str() {
                    e.1.push_str(n);
                }
                if let Some(a) = tc["function"]["arguments"].as_str() {
                    e.2.push_str(a);
                }
            }
        }
    }
    let out: Vec<Call> = calls
        .into_values()
        .map(|(id, name, arguments)| Call { id, name, arguments })
        .collect();
    Ok((content, out))
}

fn format_transcript(old: &[Value]) -> String {
    let mut transcript = String::new();
    for m in old {
        let role = m["role"].as_str().unwrap_or("?");
        let c = if let Some(arr) = m["tool_calls"].as_array() {
            let names: Vec<String> = arr
                .iter()
                .map(|tc| tc["function"]["name"].as_str().unwrap_or("?").to_string())
                .collect();
            format!("(ran tools: {})", names.join(", "))
        } else {
            m["content"].as_str().unwrap_or("").to_string()
        };
        transcript.push_str(&format!("{role}: {c}\n"));
    }
    transcript
}

fn summarize(cfg: &Config, client: &reqwest::blocking::Client, transcript: &str) -> Result<String, String> {
    let mut transcript = transcript.to_string();
    if transcript.len() > 12000 {
        transcript.truncate(12000);
    }
    let payload = json!({
        "model": cfg.model, "stream": false, "temperature": 0.2, "max_tokens": 500,
        "messages": [
            {"role":"system","content":"Summarize the conversation so far into tight notes: decisions made, facts established, what was done, files changed, and open threads. Bullet points, no fluff."},
            {"role":"user","content": transcript}
        ]
    });
    let resp = client.post(cfg.chat_url()).json(&payload).send().map_err(|e| e.to_string())?;
    let v: Value = resp.json().map_err(|e| e.to_string())?;
    Ok(v["choices"][0]["message"]["content"].as_str().unwrap_or("").trim().to_string())
}

fn maybe_compact(cfg: &Config, client: &reqwest::blocking::Client, msgs: &Shared, tx: &Sender<Ev>) {
    let (before, cut, middle) = {
        let g = msgs.lock().unwrap();
        if est_tokens(&g) < COMPACT_AT as i64 {
            return;
        }
        let user_idx: Vec<usize> = g
            .iter()
            .enumerate()
            .filter(|(_, m)| m["role"].as_str() == Some("user"))
            .map(|(i, _)| i)
            .collect();
        if user_idx.len() < 3 {
            return;
        }
        let cut = user_idx[user_idx.len() - 3];
        if cut <= 1 {
            return;
        }
        (est_tokens(&g), cut, g[1..cut].to_vec())
    };
    let _ = tx.send(Ev::Compacting);
    let transcript = format_transcript(&middle);
    // Save the full pre-summary transcript to short-term memory before it's
    // discarded, so compacting loses nothing permanently — memory_read it
    // back if the inline summary turns out not to be enough.
    let title = memory::offload_working(cfg, &transcript);
    let summ = match summarize(cfg, client, &transcript) {
        Ok(s) if !s.is_empty() => s,
        _ => return,
    };
    let mut g = msgs.lock().unwrap();
    if cut >= g.len() {
        return;
    }
    let mut rebuilt = vec![g[0].clone()];
    rebuilt.push(json!({"role":"system","content": format!(
        "⟪working memory⟫ conversation so far (full transcript saved to memory \"{title}\" if you need more detail):\n{summ}"
    )}));
    rebuilt.extend_from_slice(&g[cut..]);
    let after = est_tokens(&rebuilt);
    *g = rebuilt;
    let _ = tx.send(Ev::Compacted((before - after).max(0)));
}

pub fn run_agent(cfg: Config, msgs: Shared, tools: Value, tx: Sender<Ev>) {
    let client = Config::client();
    maybe_compact(&cfg, &client, &msgs, &tx);
    for _ in 0..MAX_TOOL_ROUNDS {
        trim_history(&cfg, &msgs);
        let snapshot = msgs.lock().unwrap().clone();
        let (content, calls) = match stream_turn(&cfg, &client, &snapshot, &tools, &tx) {
            Ok(r) => r,
            Err(e) => {
                let _ = tx.send(Ev::Error(e));
                let _ = tx.send(Ev::TurnDone);
                return;
            }
        };
        if calls.is_empty() {
            let _ = tx.send(Ev::TurnDone);
            return;
        }
        let tool_calls_json: Vec<Value> = calls
            .iter()
            .enumerate()
            .map(|(i, tc)| {
                let id = if tc.id.is_empty() { format!("call_{i}") } else { tc.id.clone() };
                let args = if tc.arguments.is_empty() { "{}".to_string() } else { tc.arguments.clone() };
                json!({"id": id, "type":"function","function":{"name": tc.name, "arguments": args}})
            })
            .collect();
        let content_val = if content.is_empty() { Value::Null } else { Value::String(content.clone()) };
        msgs.lock().unwrap().push(json!({"role":"assistant","content": content_val, "tool_calls": tool_calls_json}));

        for (i, tc) in calls.iter().enumerate() {
            let id = if tc.id.is_empty() { format!("call_{i}") } else { tc.id.clone() };
            let args: Value = serde_json::from_str(&tc.arguments).unwrap_or_else(|_| json!({}));
            let hint = args["cmd"].as_str().or_else(|| args["path"].as_str()).or_else(|| args["title"].as_str()).unwrap_or("");
            let label = if hint.is_empty() { tc.name.clone() } else { format!("{}  {}", tc.name, hint) };
            let _ = tx.send(Ev::Tool(label));
            let result = tools::dispatch(&cfg, &tc.name, &args);
            let _ = tx.send(Ev::ToolResult(tc.name.clone(), result.clone()));
            msgs.lock().unwrap().push(json!({"role":"tool","tool_call_id": id, "content": result}));
        }
        let _ = tx.send(Ev::NewAssistant);
    }
    let _ = tx.send(Ev::Error("stopped: too many tool rounds".into()));
    let _ = tx.send(Ev::TurnDone);
}

// Non-interactive single turn: `orplecode run "<prompt>"`. Prints the reply to
// stdout and tool/error activity to stderr; exit code 1 if the turn errored.
pub fn run_once(cfg: &Config, prompt: &str) -> i32 {
    use std::io::Write;
    let sys = tools::system_prompt(cfg);
    let mut init = vec![json!({"role":"system","content":sys})];
    let hits = memory::search_notes(cfg, prompt, 2);
    if !hits.is_empty() {
        let mut block = String::from("⟪relevant memory⟫ for this task:\n\n");
        for n in &hits {
            let b: String = n.body.chars().take(1500).collect();
            block.push_str(&format!("## {}\n{}\n\n", n.title, b));
        }
        init.push(json!({"role":"system","content":block}));
    }
    init.push(json!({"role":"user","content":prompt}));
    let msgs: Shared = Arc::new(Mutex::new(init));
    let tools_v = tools::build_tools();
    let (tx, rx) = channel();
    let cfg2 = cfg.clone();
    let worker = std::thread::spawn(move || run_agent(cfg2, msgs, tools_v, tx));
    let mut had_error = false;
    let mut out = std::io::stdout();
    for ev in rx {
        match ev {
            Ev::Text(t) => { print!("{t}"); let _ = out.flush(); }
            Ev::Tool(label) => eprintln!("\n⚙ {label}"),
            Ev::Error(e) => { eprintln!("\n! {e}"); had_error = true; }
            Ev::Compacting => eprintln!("\n⟳ compacting…"),
            Ev::TurnDone => break,
            _ => {}
        }
    }
    let _ = worker.join();
    println!();
    if had_error { 1 } else { 0 }
}
