use crate::config::Config;
use crate::tools;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

pub type Shared = Arc<Mutex<Vec<Value>>>;

const MAX_TOOL_ROUNDS: usize = 40;
const COMPACT_AT: usize = (0.75 * 32768.0) as usize;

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
    let resp = client
        .post(cfg.chat_url())
        .json(&payload)
        .send()
        .map_err(|e| e.to_string())?;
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

fn summarize(cfg: &Config, client: &reqwest::blocking::Client, old: &[Value]) -> Result<String, String> {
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
    let summ = match summarize(cfg, client, &middle) {
        Ok(s) if !s.is_empty() => s,
        _ => return,
    };
    let mut g = msgs.lock().unwrap();
    if cut >= g.len() {
        return;
    }
    let mut rebuilt = vec![g[0].clone()];
    rebuilt.push(json!({"role":"system","content": format!("⟪working memory⟫ conversation so far:\n{summ}")}));
    rebuilt.extend_from_slice(&g[cut..]);
    let after = est_tokens(&rebuilt);
    *g = rebuilt;
    let _ = tx.send(Ev::Compacted((before - after).max(0)));
}

pub fn run_agent(cfg: Config, msgs: Shared, tools: Value, tx: Sender<Ev>) {
    let client = reqwest::blocking::Client::new();
    maybe_compact(&cfg, &client, &msgs, &tx);
    for _ in 0..MAX_TOOL_ROUNDS {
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
