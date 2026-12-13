// Filesystem check of a compaction card against the real workspace and the raw
// tool history it was built from. Detection only: issues are logged, the card is unchanged.
use crate::agent::looks_failed;
use crate::card::{Card, Status, Target};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
pub enum Issue {
    MissingFile { id: usize, path: String },
    StatusMismatch { id: usize, path: String, card_ok: bool },
    StaleGoal,
}

// Last tool result per path in the raw history, true = failed.
fn last_failure_by_path(history: &[Value]) -> HashMap<String, bool> {
    let mut path_of_call: HashMap<String, String> = HashMap::new();
    for m in history {
        if let Some(calls) = m["tool_calls"].as_array() {
            for tc in calls {
                let args: Value = serde_json::from_str(tc["function"]["arguments"].as_str().unwrap_or("{}")).unwrap_or(Value::Null);
                if let Some(p) = args["path"].as_str() {
                    path_of_call.insert(tc["id"].as_str().unwrap_or("").to_string(), p.to_string());
                }
            }
        }
    }
    let mut out = HashMap::new();
    for m in history {
        if m["role"].as_str() == Some("tool") {
            let id = m["tool_call_id"].as_str().unwrap_or("");
            if let Some(p) = path_of_call.get(id) {
                let failed = looks_failed(m["content"].as_str().unwrap_or(""));
                out.insert(p.clone(), failed);
            }
        }
    }
    out
}

pub fn verify(card: &Card, workspace: &Path, history: &[Value]) -> Vec<Issue> {
    let mut issues = Vec::new();
    if card.goal.trim().is_empty() {
        issues.push(Issue::StaleGoal);
    }
    let failures = last_failure_by_path(history);
    for (i, path) in card.files.iter().enumerate() {
        let id = i + 1;
        let full = if Path::new(path).is_absolute() { Path::new(path).to_path_buf() } else { workspace.join(path) };
        if !full.exists() {
            issues.push(Issue::MissingFile { id, path: path.clone() });
        }
        // last op recorded for this file in the card
        let last = card.ops.iter().rev().find(|op| op.target == Target::File(id));
        if let (Some(op), Some(&failed)) = (last, failures.get(path)) {
            let card_ok = op.status == Status::Ok;
            if card_ok == failed {
                issues.push(Issue::StatusMismatch { id, path: path.clone(), card_ok });
            }
        }
    }
    issues
}

// Repair: flip mismatched statuses to what the history says, drop ops on deleted files,
// remove those files from the table and renumber the rest.
pub fn repair(card: &Card, history: &[Value], issues: &[Issue]) -> Card {
    let failures = last_failure_by_path(history);
    let mut out = card.clone();
    for op in out.ops.iter_mut() {
        if let Target::File(id) = op.target {
            if let Some(path) = card.files.get(id - 1) {
                if let Some(&failed) = failures.get(path) {
                    let ok = op.status == Status::Ok;
                    if ok == failed {
                        op.status = if failed { Status::Err("tool result failed".into()) } else { Status::Ok };
                    }
                }
            }
        }
    }
    let missing: Vec<usize> = issues
        .iter()
        .filter_map(|i| match i {
            Issue::MissingFile { id, .. } => Some(*id),
            _ => None,
        })
        .collect();
    out.ops.retain(|op| !matches!(op.target, Target::File(n) if missing.contains(&n)));
    for op in out.ops.iter_mut() {
        if let Target::File(n) = op.target {
            op.target = Target::File(n - missing.iter().filter(|&&m| m < n).count());
        }
    }
    out.files = card
        .files
        .iter()
        .enumerate()
        .filter(|(i, _)| !missing.contains(&(i + 1)))
        .map(|(_, f)| f.clone())
        .collect();
    out
}

// Returns the repaired card when it passes verification, None when it still has
// problems (the caller then keeps the previous card).
pub fn repair_and_check(card: &Card, workspace: &Path, history: &[Value]) -> Option<Card> {
    let issues = verify(card, workspace, history);
    if issues.is_empty() {
        return Some(card.clone());
    }
    let fixed = repair(card, history, &issues);
    let remaining = verify(&fixed, workspace, history);
    let blocking = remaining.iter().any(|i| !matches!(i, Issue::StaleGoal));
    if blocking {
        None
    } else {
        Some(fixed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::card::parse;
    use serde_json::json;

    fn call(id: &str, path: &str, result: &str) -> Vec<Value> {
        vec![
            json!({"role": "assistant", "content": null, "tool_calls": [
                {"id": id, "type": "function", "function": {"name": "edit_file", "arguments": json!({"path": path}).to_string()}}]}),
            json!({"role": "tool", "tool_call_id": id, "content": result}),
        ]
    }

    #[test]
    fn detects_missing_file() {
        let card = parse(&format!("{}\nF1 no_such_file_xyz.rs\nG work\nops E F1+\n", crate::agent::LEGEND)).unwrap();
        let issues = verify(&card, Path::new("/tmp"), &[]);
        assert!(issues.iter().any(|i| matches!(i, Issue::MissingFile { id: 1, .. })));
    }

    #[test]
    fn present_file_is_not_missing() {
        let card = parse(&format!("{}\nF1 Cargo.toml\nG work\nops R F1+\n", crate::agent::LEGEND)).unwrap();
        let ws = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(!verify(&card, ws, &[]).iter().any(|i| matches!(i, Issue::MissingFile { .. })));
    }

    #[test]
    fn detects_status_mismatch() {
        // card says the edit succeeded, but the real result was an error
        let card = parse(&format!("{}\nF1 Cargo.toml\nG work\nops E F1+\n", crate::agent::LEGEND)).unwrap();
        let history = call("c1", "Cargo.toml", "[error: old text not found]");
        let issues = verify(&card, Path::new(env!("CARGO_MANIFEST_DIR")), &history);
        assert!(issues.iter().any(|i| matches!(i, Issue::StatusMismatch { id: 1, card_ok: true, .. })));
    }

    #[test]
    fn matching_status_is_clean() {
        let card = parse(&format!("{}\nF1 Cargo.toml\nG work\nops E F1+\n", crate::agent::LEGEND)).unwrap();
        let history = call("c1", "Cargo.toml", "ok");
        let issues = verify(&card, Path::new(env!("CARGO_MANIFEST_DIR")), &history);
        assert!(!issues.iter().any(|i| matches!(i, Issue::StatusMismatch { .. })));
    }

    #[test]
    fn deleted_file_is_removed_and_refs_renumbered() {
        let dir = std::env::temp_dir().join("diet_verify_repair");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.rs"), "x").unwrap();
        let _ = std::fs::remove_file(dir.join("b.rs"));
        let card = parse(&format!("{}\nF1 a.rs\nF2 b.rs\nG work\nops R F1+ | R F2+ | E F2+ | E F1+\n", crate::agent::LEGEND)).unwrap();
        let fixed = repair_and_check(&card, &dir, &[]).expect("repair should succeed");
        assert_eq!(fixed.files, vec!["a.rs"]);
        assert_eq!(fixed.ops.len(), 2);
        assert!(fixed.ops.iter().all(|op| op.target == Target::File(1)));
    }

    #[test]
    fn status_mismatch_is_repaired_from_history() {
        let card = parse(&format!("{}\nF1 Cargo.toml\nG work\nops E F1+\n", crate::agent::LEGEND)).unwrap();
        let history = call("c9", "Cargo.toml", "[error: no match]");
        let fixed = repair_and_check(&card, Path::new(env!("CARGO_MANIFEST_DIR")), &history).expect("repair");
        assert!(matches!(fixed.ops[0].status, Status::Err(_)));
    }

    #[test]
    fn render_then_parse_round_trips() {
        let text = format!("{}\nF1 a.rs\nG work\nC don't touch tests\nops R F1+ | B `ls`!no\nN next\n", crate::agent::LEGEND);
        let card = parse(&text).unwrap();
        assert_eq!(crate::card::render(&card), text);
    }

    #[test]
    fn empty_goal_is_stale() {
        let card = parse(&format!("{}\nG \nops \n", crate::agent::LEGEND)).unwrap();
        assert!(verify(&card, Path::new("/tmp"), &[]).contains(&Issue::StaleGoal));
    }
}
