use crate::config::Config;
use crate::memory;
use crate::tools;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

pub type Shared = Arc<Mutex<Vec<Value>>>;

const MAX_TOOL_ROUNDS: usize = 12;
const TRIGGER_PCT: i64 = 70;
const KEEP_RECENT_TOOLS: usize = 4;
const PIN_PREFIX: &str = "⟪pinned requests⟫";
const STATE_PREFIX: &str = "⟪working memory⟫";
const PIN_CAP_CHARS: usize = 3000;
const PIN_ITEM_CHARS: usize = 400;
const TOOL_OUT_CHARS: usize = 240;
const TEXT_CHARS: usize = 1200;
const OPS_CAP: usize = 2400;
const MIN_FREED_TOKENS: i64 = 1000;
pub(crate) const LEGEND: &str ="L R read W write E edit B bash S list M memory ?other; +ok !err; Fn file; G goal; N note";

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

// Code and JSON tokenize denser than prose, so 3 chars/token keeps the estimate on the safe side.
pub fn est_tokens(messages: &[Value]) -> i64 {
    serde_json::to_string(messages).map(|s| (s.len() / 3) as i64).unwrap_or(0)
}

pub fn est_value(v: &Value) -> i64 {
    (v.to_string().len() / 3) as i64
}

fn trigger(cfg: &Config) -> i64 {
    cfg.ctx_window() as i64 * TRIGGER_PCT / 100
}

fn content_of(m: &Value) -> &str {
    m["content"].as_str().unwrap_or("")
}

fn is_marker(m: &Value, prefix: &str) -> bool {
    m["role"].as_str() == Some("system") && content_of(m).starts_with(prefix)
}

fn head_chars(s: &str, n: usize) -> String {
    let mut out: String = s.chars().take(n).collect();
    if s.chars().count() > n {
        out.push('…');
    }
    out
}

fn one_line(s: &str, n: usize) -> String {
    head_chars(&s.replace('\n', " / "), n)
}

// One definition of "this tool result failed", shared by the card builder and the verifier.
// Tools mark failures with a bracketed prefix, e.g. "[error: old string not found]" or
// "[build ok, but install failed: …]". Successful output is raw file or command text and can
// contain the word "error" anywhere, so only the bracketed head is checked.
pub(crate) fn looks_failed(res: &str) -> bool {
    let head: String = res.chars().take(100).collect();
    let h = head.to_lowercase();
    h.starts_with('[') && (h.contains("error") || h.contains("failed") || h.contains("not found") || h.contains("unknown tool"))
}

#[cfg(test)]
mod failure_tests {
    use super::looks_failed;

    #[test]
    fn source_text_mentioning_error_is_not_a_failure() {
        assert!(!looks_failed("use crate::config::Config;\nlet e = Error::new();"));
        assert!(!looks_failed("fn main() { println!(\"error\"); }"));
    }

    #[test]
    fn bracketed_tool_errors_are_failures() {
        assert!(looks_failed("[error: old string not found]"));
        assert!(looks_failed("[build ok, but install failed: disk full]"));
        assert!(looks_failed("[unknown tool nope]"));
    }
}

// Text inside a card op entry must not contain the entry separator or the quote
// characters that delimit targets, or the card stops parsing.
fn op_text(s: &str, n: usize) -> String {
    one_line(s, n).replace(['|', '`', '"'], "'")
}

// Within a single turn the tool loop keeps appending tool outputs (file reads,
// command output) and never compacts, so a big file read twice can overflow the
// context -> server 500. Stub out the OLDEST tool outputs, keeping the most recent
// ones full (the current file view) and preserving tool_call/result pairing.
fn trim_history(cfg: &Config, msgs: &Shared, fixed: i64) {
    let limit = trigger(cfg) - fixed;
    let mut g = msgs.lock().unwrap();
    if est_tokens(&g) < limit {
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
        if est_tokens(&g) < limit {
            break;
        }
    }
}

// P9.2 response budgeting. Budget by what the last message was. Safety valve: after three
// replies in a row cut off at the budget, budgeting is off for the rest of the process.
static TRUNCATED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static TRUNC_STREAK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static BUDGET_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn response_budget(messages: &[Value]) -> u32 {
    if BUDGET_OFF.load(std::sync::atomic::Ordering::Relaxed) || std::env::var("DIET_BUDGET").map(|v| v == "0").unwrap_or(false) {
        return 4096;
    }
    let last = messages.last();
    match last.map(|m| m["role"].as_str().unwrap_or("")) {
        Some("tool") => {
            if crate::agent::looks_failed(content_of(last.unwrap())) {
                500
            } else {
                300
            }
        }
        Some("user") => 1000,
        _ => 600,
    }
}

// Called after each reply: tracks cut-off replies for the safety valve.
fn note_reply_end() {
    use std::sync::atomic::Ordering::Relaxed;
    if TRUNCATED.swap(false, Relaxed) {
        if TRUNC_STREAK.fetch_add(1, Relaxed) + 1 >= 3 {
            BUDGET_OFF.store(true, Relaxed);
        }
    } else {
        TRUNC_STREAK.store(0, Relaxed);
    }
}

// Some chat templates (Qwen3.5) accept exactly one system message, at the start.
// Diet keeps system blocks where they were added; fold them into one leading
// message for the request only, so the stored history is unchanged.
// Zone A+B (system prompt, pinned requests, state card) is the stable prefix that
// llama.cpp can reuse across turns (cache_prompt). Per-turn recall blocks are moved
// out of the prefix into the latest user message so they can't break reuse.
const RECALL_PREFIX: &str = "⟪relevant memory⟫";

fn for_server(messages: &[Value]) -> Vec<Value> {
    let mut stable: Vec<&str> = Vec::new();
    let mut recall: Vec<&str> = Vec::new();
    let mut rest: Vec<Value> = Vec::new();
    for m in messages {
        if m["role"].as_str() == Some("system") {
            let c = content_of(m);
            if c.starts_with(RECALL_PREFIX) {
                recall.push(c);
            } else {
                stable.push(c);
            }
        } else {
            rest.push(m.clone());
        }
    }
    if !recall.is_empty() {
        if let Some(u) = rest.iter_mut().rev().find(|m| m["role"].as_str() == Some("user")) {
            let text = format!("{}\n\n{}", recall.join("\n\n"), content_of(u));
            u["content"] = json!(text);
        }
    }
    let mut out = vec![json!({"role":"system","content": stable.join("\n\n---\n\n")})];
    out.extend(rest);
    out
}

// Debug lines go to a file, never stdout, because the TUI owns the terminal.
fn debug_line(msg: &str) {
    if std::env::var("DIET_DEBUG").is_err() {
        return;
    }
    let path = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join(".local/share/diet/debug.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        use std::io::Write;
        let _ = writeln!(f, "{msg}");
    }
}

// Debug aid: the prefix size llama.cpp can reuse. Written to a file, never stdout,
// because the TUI owns the terminal.
fn log_prefix(messages: &[Value]) {
    if std::env::var("DIET_DEBUG").is_err() {
        return;
    }
    let stable_chars: usize = messages
        .iter()
        .take_while(|m| m["role"].as_str() == Some("system"))
        .map(|m| content_of(m).len())
        .sum();
    let path = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join(".local/share/diet/debug.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        use std::io::Write;
        let _ = writeln!(f, "prefix_stable_tokens: {}", stable_chars / 3);
    }
}

// One round with the tool-call grammar (DIET_TOOLGRAMMAR=1). No native tool schemas are sent;
// calls are read from <<CALL name {json}>> in the reply.
fn grammar_turn(cfg: &Config, client: &reqwest::blocking::Client, messages: &[Value]) -> Result<(String, Vec<Call>), String> {
    let payload = json!({
        "model": cfg.model,
        "messages": for_server(messages),
        "stream": false,
        "temperature": 0.2,
        "cache_prompt": true,
        "max_tokens": response_budget(messages).min(400),
        "grammar": crate::toolgrammar::GRAMMAR,
        "chat_template_kwargs": {"enable_thinking": false}
    });
    let resp = client.post(cfg.chat_url()).json(&payload).send().map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("server returned {}", resp.status()));
    }
    let v: Value = resp.json().map_err(|e| e.to_string())?;
    let text = v["choices"][0]["message"]["content"].as_str().unwrap_or("").to_string();
    debug_line(&format!("llm grammar predicted_n={}", v["usage"]["completion_tokens"].as_i64().unwrap_or(0)));
    let parsed = crate::toolgrammar::parse(&text);
    let calls = parsed
        .calls
        .into_iter()
        .enumerate()
        .map(|(i, (name, arguments))| Call { id: format!("gcall_{i}"), name, arguments })
        .collect();
    Ok((parsed.text, calls))
}

fn stream_turn(
    cfg: &Config,
    client: &reqwest::blocking::Client,
    messages: &[Value],
    tools: &Value,
    tx: &Sender<Ev>,
) -> Result<(String, Vec<Call>), String> {
    let t_build = std::time::Instant::now();
    let server_messages = for_server(messages);
    log_prefix(&server_messages);
    let payload = json!({
        "model": cfg.model,
        "messages": server_messages,
        "tools": tools,
        "tool_choice": "auto",
        "stream": true,
        "temperature": 0.2,
        "cache_prompt": true,
        "max_tokens": response_budget(messages),
        // Qwen3.5 thinking can use the whole budget and leave no visible answer after tool
        // results (7 of 20 runs). DIET_THINK=1 turns thinking back on.
        "chat_template_kwargs": {"enable_thinking": std::env::var("DIET_THINK").map(|v| v == "1").unwrap_or(false)}
    });
    let build_ms = t_build.elapsed().as_millis();
    let t_send = std::time::Instant::now();
    let mut first_ms: Option<u128> = None;
    let mut last_timings: Option<Value> = None;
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
        if data.contains("\"finish_reason\":\"length\"") || data.contains("\"finish_reason\": \"length\"") {
            TRUNCATED.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if data == "[DONE]" {
            break;
        }
        let obj: Value = match serde_json::from_str(data) {
            Ok(o) => o,
            Err(_) => continue,
        };
        if first_ms.is_none() {
            first_ms = Some(t_send.elapsed().as_millis());
        }
        if obj.get("timings").is_some() {
            last_timings = obj.get("timings").cloned();
        }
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
    note_reply_end();
    let tm = |k: &str| last_timings.as_ref().and_then(|t| t[k].as_f64()).unwrap_or(0.0);
    debug_line(&format!(
        "llm build_ms={build_ms} first_ms={} prompt_ms={:.0} prompt_n={} predicted_ms={:.0} predicted_n={} total_ms={}",
        first_ms.unwrap_or(0),
        tm("prompt_ms"),
        tm("prompt_n") as i64,
        tm("predicted_ms"),
        tm("predicted_n") as i64,
        t_send.elapsed().as_millis()
    ));
    let out: Vec<Call> = calls
        .into_values()
        .map(|(id, name, arguments)| Call { id, name, arguments })
        .collect();
    Ok((content, out))
}

// Readable transcript, written to short-term memory when compacting so nothing is lost.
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
        } else if role == "tool" {
            head_chars(content_of(m), TOOL_OUT_CHARS)
        } else {
            head_chars(content_of(m), TEXT_CHARS)
        };
        transcript.push_str(&format!("{role}: {c}\n"));
    }
    transcript
}

// The user's own words survive compaction verbatim. They are never reduced to a
// card, since that is where constraints get dropped.
fn merge_pins(prior: &str, rest: &[Value]) -> Option<String> {
    let mut items: Vec<String> = prior
        .lines()
        .filter_map(|l| l.strip_prefix("- ").map(|s| s.to_string()))
        .collect();
    for m in rest {
        if m["role"].as_str() != Some("user") {
            continue;
        }
        let item = one_line(content_of(m), PIN_ITEM_CHARS);
        if !item.is_empty() && !items.contains(&item) {
            items.push(item);
        }
    }
    if items.is_empty() {
        return None;
    }
    // Stated rules are always kept; other requests fill the cap, newest first.
    let mut keep = vec![false; items.len()];
    let mut total = 0;
    for i in (0..items.len()).rev() {
        if crate::constraints::is_priority(&items[i]) {
            keep[i] = true;
        }
    }
    for i in (0..items.len()).rev() {
        if keep[i] {
            continue;
        }
        total += items[i].chars().count() + 3;
        if total > PIN_CAP_CHARS {
            break;
        }
        keep[i] = true;
    }
    let kept: Vec<String> = items.iter().enumerate().filter(|(i, _)| keep[*i]).map(|(_, s)| s.clone()).collect();
    let mut out = format!("{PIN_PREFIX} the user's own earlier messages, verbatim. Their rules and constraints still apply:\n");
    for item in kept {
        out.push_str(&format!("- {item}\n"));
    }
    Some(out)
}

fn op_code(name: &str) -> char {
    match name {
        "read_file" => 'R',
        "write_file" => 'W',
        "edit_file" => 'E',
        "bash" | "self_build" | "self_rollback" => 'B',
        "list_dir" => 'S',
        n if n.starts_with("memory_") => 'M',
        _ => '?',
    }
}

// Code-built state card: no model call, so nothing in it can be misreported.
// Format: legend line, "Fn path" lines, "G" goal, "ops" as "op target status | ...",
// "N" last assistant note. Prior card is parsed and carried forward.
pub(crate) fn build_card(prior: &str, rest: &[Value]) -> String {
    let mut files: Vec<String> = Vec::new();
    let mut goal = String::new();
    let mut note = String::new();
    let mut next = String::new();
    let mut prior_hashes = String::new();
    let mut touched: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut ops: Vec<String> = Vec::new();
    let mut constraints: Vec<String> = Vec::new();
    for l in prior.lines() {
        if let Some(r) = l.strip_prefix('F') {
            if let Some((_, p)) = r.split_once(' ') {
                files.push(p.to_string());
            }
        } else if let Some(h) = l.strip_prefix("H ") {
            prior_hashes = h.to_string();
        } else if let Some(x) = l.strip_prefix("X ") {
            next = x.to_string();
        } else if let Some(c) = l.strip_prefix("C ") {
            constraints = c.split(" | ").filter(|s| !s.is_empty()).map(|s| s.to_string()).collect();
        } else if let Some(g) = l.strip_prefix("G ") {
            goal = g.to_string();
        } else if let Some(n) = l.strip_prefix("N ") {
            note = n.to_string();
        } else if let Some(o) = l.strip_prefix("ops ") {
            ops = o.split(" | ").filter(|s| !s.is_empty()).map(|s| s.to_string()).collect();
        }
    }

    let mut results: HashMap<String, String> = HashMap::new();
    for m in rest {
        if m["role"].as_str() == Some("tool") {
            let id = m["tool_call_id"].as_str().unwrap_or("").to_string();
            results.insert(id, content_of(m).to_string());
        }
    }
    for m in rest {
        match m["role"].as_str() {
            Some("user") => {
                goal = one_line(content_of(m), 120);
                for c in crate::constraints::extract(content_of(m)) {
                    let k = crate::constraints::key(&c);
                    if !constraints.iter().any(|x| crate::constraints::key(x) == k) {
                        constraints.push(c);
                    }
                }
            }
            Some("assistant") => {
                if let Some(calls) = m["tool_calls"].as_array() {
                    for tc in calls {
                        let id = tc["id"].as_str().unwrap_or("");
                        let name = tc["function"]["name"].as_str().unwrap_or("?");
                        let args: Value = serde_json::from_str(tc["function"]["arguments"].as_str().unwrap_or("{}")).unwrap_or(Value::Null);
                        let target = if let Some(p) = args["path"].as_str() {
                            let idx = match files.iter().position(|f| f == p) {
                                Some(i) => i,
                                None => {
                                    files.push(p.to_string());
                                    files.len() - 1
                                }
                            };
                            touched.insert(idx + 1);
                            format!(" F{}", idx + 1)
                        } else if let Some(c) = args["cmd"].as_str() {
                            format!(" `{}`", op_text(c, 40))
                        } else if let Some(t) = args["title"].as_str() {
                            format!(" \"{}\"", op_text(t, 40))
                        } else {
                            String::new()
                        };
                        let res = results.get(id).map(|s| s.as_str()).unwrap_or("");
                        let status = if looks_failed(res) { format!("!{}", op_text(res, 60)) } else { "+".to_string() };
                        ops.push(format!("{}{}{}", op_code(name), target, status));
                    }
                } else if !content_of(m).is_empty() {
                    note = one_line(content_of(m), 120);
                    if let Some(plan) = plan_sentence(content_of(m)) {
                        next = plan;
                    }
                }
            }
            _ => {}
        }
    }

    let mut kept: Vec<String> = Vec::new();
    let mut total = 0;
    for o in ops.iter().rev() {
        total += o.chars().count() + 3;
        if total > OPS_CAP {
            break;
        }
        kept.push(o.clone());
    }
    kept.reverse();
    // P10.3 snapshot delta: drop ops on files that are unchanged since the last snapshot and
    // were not touched in the new range. The file table still lists them.
    let now: Vec<String> = files.iter().map(|f| file_hash(f)).collect();
    let before: std::collections::HashMap<usize, String> = prior_hashes
        .split(' ')
        .filter_map(|t| {
            let (id, h) = t.split_once('=')?;
            Some((id.trim_start_matches('F').parse::<usize>().ok()?, h.to_string()))
        })
        .collect();
    let unchanged: Vec<usize> = (1..=files.len())
        .filter(|id| before.get(id).map(|h| h == &now[id - 1]).unwrap_or(false) && !touched.contains(id))
        .collect();
    kept.retain(|op| {
        !unchanged.iter().any(|id| {
            op.match_indices(&format!(" F{id}")).any(|(i, m)| {
                op[i + m.len()..].chars().next().map(|c| !c.is_ascii_digit()).unwrap_or(true)
            })
        })
    });

    let mut out = format!("{LEGEND}\n");
    for (i, f) in files.iter().enumerate() {
        out.push_str(&format!("F{} {}\n", i + 1, f));
    }
    out.push_str(&format!("G {goal}\n"));
    let (kept_c, dropped_c) = crate::constraints::cap(constraints);
    if !dropped_c.is_empty() {
        let path = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
            .join(".local/share/diet/card-errors.log");
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            use std::io::Write;
            let _ = writeln!(f, "constraints over cap, dropped: {dropped_c:?}");
        }
    }
    if !kept_c.is_empty() {
        out.push_str(&format!("C {}\n", kept_c.join(" | ")));
    }
    let hashes: Vec<String> = now.iter().enumerate().map(|(i, h)| format!("F{}={}", i + 1, h)).collect();
    if !hashes.is_empty() {
        out.push_str(&format!("H {}\n", hashes.join(" ")));
    }
    // P9.3: runs of the same op are written as "N*op" (e.g. 3*R F1+). The parser expands them.
    let mut packed: Vec<String> = Vec::new();
    let mut i = 0;
    while i < kept.len() {
        let mut j = i;
        while j < kept.len() && kept[j] == kept[i] {
            j += 1;
        }
        packed.push(if j - i > 1 { format!("{}*{}", j - i, kept[i]) } else { kept[i].clone() });
        i = j;
    }
    out.push_str(&format!("ops {}\n", packed.join(" | ")));
    if !note.is_empty() {
        out.push_str(&format!("N {note}\n"));
    }
    if !next.is_empty() {
        out.push_str(&format!("X {next}\n"));
    }
    out
}

// P9.1: the model's stated next step, taken from its last reply by pattern. A wrong NEXT is
// better than none; an empty NEXT is better than a made-up one.
pub(crate) fn plan_sentence(text: &str) -> Option<String> {
    const LEADS: &[&str] = &["I'll ", "I will ", "Next, ", "Next I ", "Now I'll ", "Now I will ", "Let me "];
    // Split at sentence ends (dot then space, or newline) so file names like main.rs stay whole.
    for sentence in text.replace(". ", "\n").split('\n') {
        let t = sentence.trim().trim_end_matches('.').trim();
        if LEADS.iter().any(|l| t.starts_with(l)) {
            return Some(t.chars().take(200).collect::<String>());
        }
    }
    None
}

// Safety net: a card that doesn't parse is logged and the previous card is kept.
// The card is code-built, so this should never fire; it guards against builder bugs.
pub(crate) fn checked_card(prior: &str, candidate: String) -> String {
    match crate::card::parse(&candidate) {
        Ok(_) => candidate,
        Err(e) => {
            let path = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
                .join(".local/share/diet/card-errors.log");
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                use std::io::Write;
                let _ = writeln!(f, "invalid card ({e}); kept previous card\n{candidate}\n---");
            }
            prior.to_string()
        }
    }
}

// Cooldown: after a compaction that frees little, compacting again on every round just churns
// (the next tool result refills the space). Stay off until the context nears the hard limit.
// Cleared at the start of each turn.
static COMPACT_COOLDOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const MIN_USEFUL_FREE: i64 = 2000;

fn maybe_compact(cfg: &Config, msgs: &Shared, tx: &Sender<Ev>, fixed: i64) {
    let (before, cut, middle) = {
        let mut g = msgs.lock().unwrap();
        let before = est_tokens(&g) + fixed;
        if before < trigger(cfg) {
            return;
        }
        let hard = cfg.ctx_window() as i64 - 4096;
        if COMPACT_COOLDOWN.load(std::sync::atomic::Ordering::Relaxed) && before < hard {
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
        // Keep the last two user turns verbatim; everything before them is compacted.
        let cut = user_idx[user_idx.len() - 3];
        if cut <= 1 {
            return;
        }
        // Eviction first (DIET_EVICTION=0 disables it): stale and bulky tool outputs
        // before the protected turns. If that alone brings the context under the trigger,
        // no card is built.
        if std::env::var("DIET_EVICTION").map(|v| v != "0").unwrap_or(true) {
            let report = crate::eviction::evict(&mut g[..], trigger(cfg) - fixed, cut);
            if report.after + fixed < trigger(cfg) {
                let freed = (before - report.after - fixed).max(0);
                COMPACT_COOLDOWN.store(freed < MIN_USEFUL_FREE, std::sync::atomic::Ordering::Relaxed);
                debug_line(&format!("compact path=eviction freed={}", (before - report.after - fixed).max(0)));
                let _ = tx.send(Ev::Compacted((before - report.after - fixed).max(0)));
                return;
            }
        }
        (before, cut, g[1..cut].to_vec())
    };
    let prior_pins = middle.iter().find(|m| is_marker(m, PIN_PREFIX)).map(|m| content_of(m).to_string()).unwrap_or_default();
    let prior_state = middle.iter().find(|m| is_marker(m, STATE_PREFIX)).map(|m| content_of(m).to_string()).unwrap_or_default();
    let rest: Vec<Value> = middle
        .iter()
        .filter(|m| !is_marker(m, PIN_PREFIX) && !is_marker(m, STATE_PREFIX))
        .cloned()
        .collect();

    let state = checked_card(&prior_state, build_card(&prior_state, &rest));
    // Verify against the workspace and the raw history; repair what can be repaired,
    // otherwise keep the previous card. Every event is logged.
    let state = match crate::card::parse(&state) {
        Ok(parsed) => {
            let ws = std::env::current_dir().unwrap_or_default();
            let issues = crate::verify::verify(&parsed, &ws, &rest);
            if issues.is_empty() {
                state
            } else {
                let log_path = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
                    .join(".local/share/diet/card-errors.log");
                let fixed = crate::verify::repair_and_check(&parsed, &ws, &rest);
                let line = match &fixed {
                    Some(_) => format!("card issues repaired: {issues:?}"),
                    None => format!("card issues not repairable, kept previous card: {issues:?}"),
                };
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(log_path) {
                    use std::io::Write;
                    let _ = writeln!(f, "{line}");
                }
                match fixed {
                    Some(c) => crate::card::render(&c),
                    None => prior_state.clone(),
                }
            }
        }
        Err(_) => state,
    };
    let pins = merge_pins(&prior_pins, &rest);
    // Skip when the card would not actually free space (e.g. the compacted middle is
    // tiny because the growth is inside the current turn). Otherwise every round
    // would rewrite the card and gain nothing.
    let kept = est_tokens(&[json!({"role":"system","content": state.clone()})])
        + pins.as_ref().map_or(0, |p| (p.len() / 3) as i64);
    if est_tokens(&rest) - kept < MIN_FREED_TOKENS {
        return;
    }
    let _ = tx.send(Ev::Compacting);
    // Full transcript goes to short-term memory before it is discarded.
    let title = memory::offload_working(cfg, &format_transcript(&rest));

    let mut g = msgs.lock().unwrap();
    if cut >= g.len() {
        return;
    }
    let mut rebuilt = vec![g[0].clone()];
    if let Some(p) = pins {
        rebuilt.push(json!({"role":"system","content": p}));
    }
    rebuilt.push(json!({"role":"system","content": format!(
        "{STATE_PREFIX} earlier work (transcript in memory \"{title}\"); pinned lines are the user's own words:\n{state}"
    )}));
    rebuilt.extend_from_slice(&g[cut..]);
    let after = est_tokens(&rebuilt) + fixed;
    *g = rebuilt;
    COMPACT_COOLDOWN.store((before - after).max(0) < MIN_USEFUL_FREE, std::sync::atomic::Ordering::Relaxed);
    debug_line(&format!("compact path=card freed={}", (before - after).max(0)));
    debug_line(&format!("card dump:\n{state}\n--- end card"));
    let _ = tx.send(Ev::Compacted((before - after).max(0)));
}

pub fn run_agent(cfg: Config, msgs: Shared, tools: Value, tx: Sender<Ev>) {
    let client = Config::client();
    let tools = if tools::merged_enabled() { tools::merged_tools() } else { tools };
    let fixed = est_value(&tools);
    COMPACT_COOLDOWN.store(false, std::sync::atomic::Ordering::Relaxed);
    let mut escalated = false;
    for _ in 0..MAX_TOOL_ROUNDS {
        maybe_compact(&cfg, &msgs, &tx, fixed);
        trim_history(&cfg, &msgs, fixed);
        let snapshot = msgs.lock().unwrap().clone();
        let round_tools = tools::select_tools(&tools, &snapshot, escalated);
        let offered = tools::offered_names(&round_tools);
        debug_line(&format!("schemas offered={} of {} tokens={} of {}", offered.len(), tools::offered_names(&tools).len(), est_value(&round_tools), est_value(&tools)));
        let turn = if std::env::var("DIET_TOOLGRAMMAR").map(|v| v == "1").unwrap_or(false) {
            grammar_turn(&cfg, &client, &snapshot).map(|(c, calls)| {
                if !c.is_empty() {
                    let _ = tx.send(Ev::Text(c.clone()));
                }
                (c, calls)
            })
        } else {
            stream_turn(&cfg, &client, &snapshot, &round_tools, &tx)
        };
        let (content, calls) = match turn {
            Ok(r) => r,
            Err(e) => {
                let _ = tx.send(Ev::Error(e));
                let _ = tx.send(Ev::TurnDone);
                return;
            }
        };
        // Fallback: a call to a tool that wasn't offered escalates the rest of the turn to the full set.
        if !escalated && calls.iter().any(|c| !offered.contains(&c.name)) {
            escalated = true;
            debug_line("schema escalation: unoffered tool called");
        }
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

        // Malformed JSON from the model: don't run the tool with empty arguments; tell the
        // model to resend. Everything else runs as one batch (parallel when read-only).
        let mut results: Vec<Option<String>> = vec![None; calls.len()];
        let mut batch: Vec<(String, Value)> = Vec::new();
        let mut batch_idx: Vec<usize> = Vec::new();
        for (i, tc) in calls.iter().enumerate() {
            match serde_json::from_str::<Value>(&tc.arguments) {
                Ok(v) => {
                    let (tname, v) = if tools::merged_enabled() { tools::translate_merged(&tc.name, &v) } else { (tc.name.clone(), v) };
                    let hint = v["cmd"].as_str().or_else(|| v["path"].as_str()).or_else(|| v["title"].as_str()).unwrap_or("");
                    let label = if hint.is_empty() { tc.name.clone() } else { format!("{}  {}", tc.name, hint) };
                    let _ = tx.send(Ev::Tool(label));
                    batch.push((tname, v));
                    batch_idx.push(i);
                }
                Err(_) => {
                    results[i] = Some(format!("[error: arguments for {} were not valid JSON; resend the call with one complete JSON object]", tc.name));
                }
            }
        }
        let read_only = batch.iter().all(|(n, _)| crate::executor::is_read_only(n));
        let t0 = std::time::Instant::now();
        let outs = crate::executor::run_batch(&batch, |name, args| tools::dispatch(&cfg, name, args));
        debug_line(&format!("round calls={} batch={} read_only={} tool_ms={}", calls.len(), batch.len(), read_only, t0.elapsed().as_millis()));
        for (i, out) in batch_idx.into_iter().zip(outs) {
            results[i] = Some(out);
        }
        for (i, tc) in calls.iter().enumerate() {
            let id = if tc.id.is_empty() { format!("call_{i}") } else { tc.id.clone() };
            let result = results[i].take().unwrap_or_default();
            let _ = tx.send(Ev::ToolResult(tc.name.clone(), result.clone()));
            msgs.lock().unwrap().push(json!({"role":"tool","tool_call_id": id, "content": result}));
        }
        let _ = tx.send(Ev::NewAssistant);
    }
    let _ = tx.send(Ev::Error("stopped: too many tool rounds".into()));
    let _ = tx.send(Ev::TurnDone);
}

// Non-interactive single turn: `diet run "<prompt>"`. Prints the reply to
// stdout and tool/error activity to stderr; exit code 1 if the turn errored.
pub fn run_once(cfg: &Config, prompt: &str) -> i32 {
    use std::io::Write;
    let sys = tools::system_prompt(cfg);
    let mut init = vec![json!({"role":"system","content":sys})];
    let hits = memory::auto_recall(cfg, prompt, 2);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sys(c: &str) -> Value {
        json!({"role": "system", "content": c})
    }

    fn user(c: &str) -> Value {
        json!({"role": "user", "content": c})
    }

    #[test]
    fn invalid_card_falls_back_to_previous_card() {
        let good = format!("{}\nG goal\nops \n", crate::agent::LEGEND);
        let kept = checked_card(&good, "not a card".to_string());
        assert_eq!(kept, good);
        assert_eq!(checked_card(&good, good.clone()), good);
    }

    #[test]
    fn stable_prefix_identical_across_different_user_turns() {
        let a = for_server(&[sys("SYSTEM"), sys("⟪relevant memory⟫ note A"), user("first question")]);
        let b = for_server(&[sys("SYSTEM"), sys("⟪relevant memory⟫ note B"), user("second question")]);
        assert_eq!(a[0]["content"], b[0]["content"]);
    }

    #[test]
    fn recall_is_moved_into_latest_user_message() {
        let s = for_server(&[sys("SYSTEM"), sys("⟪relevant memory⟫ X"), user("hello")]);
        assert_eq!(s[0]["content"], "SYSTEM");
        assert!(s.last().unwrap()["content"].as_str().unwrap().starts_with("⟪relevant memory⟫ X"));
    }

    #[test]
    fn state_card_stays_in_stable_prefix() {
        let s = for_server(&[sys("SYSTEM"), sys("⟪working memory⟫ card"), user("hi")]);
        assert!(s[0]["content"].as_str().unwrap().contains("⟪working memory⟫ card"));
    }
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    #[test]
    fn budget_follows_last_message_type() {
        let user = json!({"role": "user", "content": "hi"});
        let ok_tool = json!({"role": "tool", "content": "fn main() {}"});
        let err_tool = json!({"role": "tool", "content": "[error: no such file]"});
        assert_eq!(response_budget(&[user.clone()]), 1000);
        assert_eq!(response_budget(&[user.clone(), ok_tool]), 300);
        assert_eq!(response_budget(&[user, err_tool]), 500);
        assert_eq!(response_budget(&[json!({"role": "assistant", "content": "x"})]), 600);
    }
}

#[cfg(test)]
mod next_tests {
    use super::*;

    #[test]
    fn plan_sentence_finds_stated_next_step() {
        assert_eq!(plan_sentence("Done reading. I'll now edit main.rs to fix the import.").as_deref(), Some("I'll now edit main.rs to fix the import"));
        assert_eq!(plan_sentence("Here is the answer."), None);
    }

    #[test]
    fn next_is_carried_forward_and_round_trips() {
        let first = build_card("", &[json!({"role": "user", "content": "fix it"}), json!({"role": "assistant", "content": "I'll edit main.rs next."})]);
        assert!(first.contains("\nX I'll edit main.rs next"), "{first}");
        let second = build_card(&first, &[json!({"role": "user", "content": "more"}), json!({"role": "assistant", "content": "thanks"})]);
        assert!(second.contains("X I'll edit main.rs next"));
        assert!(crate::card::parse(&second).unwrap().next.is_some());
    }
}

// P10.3: a cheap content fingerprint for the snapshot delta. Not cryptographic; only used to
// notice that a file changed since the last compaction.
pub(crate) fn file_hash(path: &str) -> String {
    use std::hash::{Hash, Hasher};
    match std::fs::read(path) {
        Ok(bytes) => {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            bytes.hash(&mut h);
            format!("{:x}", h.finish())
        }
        Err(_) => "missing".to_string(),
    }
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;
    use serde_json::json;

    fn read_call(i: usize, path: &str) -> Vec<Value> {
        vec![
            json!({"role": "assistant", "content": null, "tool_calls": [{"id": format!("r{i}"), "type": "function", "function": {"name": "read_file", "arguments": json!({"path": path}).to_string()}}]}),
            json!({"role": "tool", "tool_call_id": format!("r{i}"), "content": "fn x() {}"}),
        ]
    }

    #[test]
    fn unchanged_files_drop_their_ops_on_the_next_compaction() {
        let dir = std::env::temp_dir().join("diet_snapshot_test");
        let _ = std::fs::create_dir_all(&dir);
        let paths: Vec<String> = (0..15).map(|i| { let p = dir.join(format!("f{i}.rs")); std::fs::write(&p, format!("fn f{i}() {{}}\n")).unwrap(); p.display().to_string() }).collect();
        // first compaction: every file read
        let mut first_hist = vec![json!({"role": "user", "content": "work"})];
        for (i, p) in paths.iter().enumerate() { first_hist.extend(read_call(i, p)); }
        let first = build_card("", &first_hist);
        // second compaction: only files 0-2 are touched; 3-14 are unchanged
        let mut second_hist = vec![json!({"role": "user", "content": "more"})];
        for i in 0..3 { second_hist.extend(read_call(100 + i, &paths[i])); }
        let second = build_card(&first, &second_hist);
        let ops_line = second.lines().find(|l| l.starts_with("ops ")).unwrap();
        for i in 3..15 {
            assert!(!ops_line.contains(&format!(" F{} ", i + 1)) && !ops_line.contains(&format!("R F{}+", i + 1)), "unchanged F{} kept: {ops_line}", i + 1);
        }
        assert!(crate::card::parse(&second).is_ok(), "{second}");
    }
}
