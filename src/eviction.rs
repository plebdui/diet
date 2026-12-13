// Tool-output eviction, run before the card is built. Order, most aggressive last:
//   1. superseded results   2. old bulk listings   3. long outputs cut to head + tail
//   4. remaining old outputs stubbed (the call/result pairing is kept so the API stays valid)
// Protected: everything at or after `protect_from` (last two user turns and the current
// turn), the system prompt, and user messages.
use crate::agent::est_tokens;
use crate::history::{annotate, ToolType};
use serde_json::{json, Value};

const HEAD_LINES: usize = 50;
const TAIL_LINES: usize = 10;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct EvictionReport {
    pub before: i64,
    pub after: i64,
    pub superseded: usize,
    pub bulk: usize,
    pub truncated: usize,
    pub stubbed: usize,
    pub evicted_ids: Vec<String>,
}

fn is_tool(m: &Value) -> bool {
    m["role"].as_str() == Some("tool")
}

fn set_content(m: &mut Value, text: String) {
    m["content"] = json!(text);
}

// A stub keeps the first 80 characters of the original result, so a failure marker
// near the start still reaches the card builder after eviction.
fn stub(original: &str, label: &str) -> String {
    let head: String = original.chars().take(80).collect::<String>().replace('\n', " / ");
    format!("{label} {head}")
}

fn truncate_lines(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= HEAD_LINES + TAIL_LINES {
        return None;
    }
    let omitted = lines.len() - HEAD_LINES - TAIL_LINES;
    Some(format!(
        "{}\n[... {omitted} lines omitted ...]\n{}",
        lines[..HEAD_LINES].join("\n"),
        lines[lines.len() - TAIL_LINES..].join("\n")
    ))
}

pub fn evict(history: &mut [Value], budget: i64, protect_from: usize) -> EvictionReport {
    let before = est_tokens(history);
    let mut report = EvictionReport { before, after: before, ..Default::default() };
    if before <= budget {
        return report;
    }
    let meta = annotate(history);
    // tool_call_id per message index, so the meta lookup stays cheap
    let id_of = |m: &Value| m["tool_call_id"].as_str().unwrap_or("").to_string();
    let done = |h: &[Value]| est_tokens(h) <= budget;

    // 1. superseded results
    for i in 0..protect_from.min(history.len()) {
        if !is_tool(&history[i]) {
            continue;
        }
        let id = id_of(&history[i]);
        if meta.get(&id).map(|m| m.superseded_by.is_some()).unwrap_or(false) {
            let orig = history[i]["content"].as_str().unwrap_or("").to_string();
            set_content(&mut history[i], stub(&orig, "[evicted: superseded]"));
            report.superseded += 1;
            report.evicted_ids.push(id);
        }
    }
    if done(history) {
        report.after = est_tokens(history);
        return report;
    }

    // 2. old bulk listings (directory listings / glob-style results)
    for i in 0..protect_from.min(history.len()) {
        if !is_tool(&history[i]) {
            continue;
        }
        let id = id_of(&history[i]);
        if meta.get(&id).map(|m| m.tool_type == ToolType::Glob).unwrap_or(false) {
            let orig = history[i]["content"].as_str().unwrap_or("").to_string();
            set_content(&mut history[i], stub(&orig, "[evicted: old listing]"));
            report.bulk += 1;
            report.evicted_ids.push(id);
        }
    }
    if done(history) {
        report.after = est_tokens(history);
        return report;
    }

    // 3. long outputs: head + tail
    for i in 0..protect_from.min(history.len()) {
        if !is_tool(&history[i]) {
            continue;
        }
        let text = history[i]["content"].as_str().unwrap_or("").to_string();
        if let Some(cut) = truncate_lines(&text) {
            set_content(&mut history[i], cut);
            report.truncated += 1;
        }
    }
    if done(history) {
        report.after = est_tokens(history);
        return report;
    }

    // 4. stub remaining old outputs, oldest first, until the budget is met
    for i in 0..protect_from.min(history.len()) {
        if !is_tool(&history[i]) {
            continue;
        }
        let id = id_of(&history[i]);
        let orig = history[i]["content"].as_str().unwrap_or("").to_string();
        set_content(&mut history[i], stub(&orig, "[evicted to fit budget]"));
        report.stubbed += 1;
        report.evicted_ids.push(id);
        if done(history) {
            break;
        }
    }
    report.after = est_tokens(history);
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: &str, name: &str, path: &str) -> Vec<Value> {
        vec![
            json!({"role": "assistant", "content": null, "tool_calls": [
                {"id": id, "type": "function", "function": {"name": name, "arguments": json!({"path": path}).to_string()}}]}),
            json!({"role": "tool", "tool_call_id": id, "content": "x".repeat(4000)}),
        ]
    }

    #[test]
    fn drops_superseded_first_and_reaches_budget() {
        let mut h = vec![json!({"role": "system", "content": "sys"})];
        for i in 0..10 {
            h.extend(call(&format!("r{i}"), "read_file", "same.rs"));
        }
        h.extend(call("final", "read_file", "other.rs"));
        h.push(json!({"role": "user", "content": "protected"}));
        let protect = h.len() - 1;
        let before = est_tokens(&h);
        let report = evict(&mut h, before - 2000, protect);
        assert!(report.superseded > 0);
        assert!(report.after <= before - 2000);
        assert_eq!(h[0]["content"], "sys");
        assert_eq!(h.last().unwrap()["content"], "protected");
    }

    #[test]
    fn never_touches_protected_range() {
        // sys, old user, [protected from here:] user, call, tool result
        let mut h = vec![json!({"role": "system", "content": "sys"}), json!({"role": "user", "content": "old"})];
        let protect = h.len();
        h.push(json!({"role": "user", "content": "now"}));
        h.extend(call("current", "read_file", "a.rs"));
        let report = evict(&mut h, 10, protect);
        assert!(report.evicted_ids.is_empty());
        assert!(h.last().unwrap()["content"].as_str().unwrap().starts_with("xxxx"));
    }

    #[test]
    fn truncates_long_output_to_head_and_tail() {
        let long = (0..200).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        let cut = truncate_lines(&long).unwrap();
        assert!(cut.contains("line 0"));
        assert!(cut.contains("line 199"));
        assert!(cut.contains("[... 140 lines omitted ...]"));
        assert!(!cut.contains("line 100"));
    }

    #[test]
    fn under_budget_changes_nothing() {
        let mut h = vec![json!({"role": "system", "content": "sys"})];
        let report = evict(&mut h, 100_000, 0);
        assert_eq!(report.before, report.after);
        assert!(report.evicted_ids.is_empty());
    }
}
