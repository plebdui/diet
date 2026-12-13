// Supersession metadata for tool results. Which earlier results a newer result makes stale.
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolType {
    FileRead,
    FileWrite,
    FileEdit,
    BashRun,
    Glob,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolMeta {
    pub tool_id: usize,
    pub tool_type: ToolType,
    pub target: Option<String>,
    pub superseded_by: Option<usize>,
}

pub fn tool_type(name: &str) -> ToolType {
    match name {
        "read_file" => ToolType::FileRead,
        "write_file" => ToolType::FileWrite,
        "edit_file" => ToolType::FileEdit,
        "bash" | "self_build" | "self_rollback" => ToolType::BashRun,
        "list_dir" => ToolType::Glob,
        _ => ToolType::Other,
    }
}

// Metadata for every tool result in `history`, keyed by tool_call_id.
pub fn annotate(history: &[Value]) -> HashMap<String, ToolMeta> {
    let mut calls: Vec<(String, ToolType, Option<String>)> = Vec::new();
    for m in history {
        if let Some(arr) = m["tool_calls"].as_array() {
            for tc in arr {
                let id = tc["id"].as_str().unwrap_or("").to_string();
                let name = tc["function"]["name"].as_str().unwrap_or("");
                let args: Value = serde_json::from_str(tc["function"]["arguments"].as_str().unwrap_or("{}")).unwrap_or(Value::Null);
                let target = args["path"].as_str().or_else(|| args["cmd"].as_str()).map(|s| s.to_string());
                calls.push((id, tool_type(name), target));
            }
        }
    }
    let mut out: HashMap<String, ToolMeta> = HashMap::new();
    for (i, (id, ty, target)) in calls.iter().enumerate() {
        out.insert(id.clone(), ToolMeta { tool_id: i, tool_type: *ty, target: target.clone(), superseded_by: None });
    }
    // a later call supersedes an earlier one by these rules
    for j in 0..calls.len() {
        let (ref id_j, ty_j, ref tgt_j) = calls[j];
        for i in 0..j {
            let (ref id_i, ty_i, ref tgt_i) = calls[i];
            if out[id_i].superseded_by.is_some() || tgt_i.is_none() || tgt_i != tgt_j {
                continue;
            }
            let supersedes = match (ty_i, ty_j) {
                (ToolType::FileRead, ToolType::FileRead) => true,
                (ToolType::FileRead, ToolType::FileWrite | ToolType::FileEdit) => true,
                (ToolType::FileWrite | ToolType::FileEdit, ToolType::FileWrite | ToolType::FileEdit) => true,
                (ToolType::Glob, ToolType::Glob) => true,
                _ => false,
            };
            if supersedes {
                let new_id = out[id_j].tool_id;
                out.get_mut(id_i).unwrap().superseded_by = Some(new_id);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(id: &str, name: &str, args: Value) -> Value {
        json!({"role": "assistant", "content": null, "tool_calls": [
            {"id": id, "type": "function", "function": {"name": name, "arguments": args.to_string()}}]})
    }

    #[test]
    fn later_read_supersedes_earlier_read_of_same_path() {
        let h = vec![call("a", "read_file", json!({"path": "src/main.rs"})), call("b", "read_file", json!({"path": "src/main.rs"}))];
        let m = annotate(&h);
        assert_eq!(m["a"].superseded_by, Some(1));
        assert_eq!(m["b"].superseded_by, None);
    }

    #[test]
    fn different_paths_do_not_supersede() {
        let h = vec![call("a", "read_file", json!({"path": "a.rs"})), call("b", "read_file", json!({"path": "b.rs"}))];
        let m = annotate(&h);
        assert_eq!(m["a"].superseded_by, None);
    }

    #[test]
    fn edit_supersedes_earlier_read_and_write() {
        let h = vec![
            call("r", "read_file", json!({"path": "x.rs"})),
            call("w", "write_file", json!({"path": "x.rs"})),
            call("e", "edit_file", json!({"path": "x.rs"})),
        ];
        let m = annotate(&h);
        assert_eq!(m["r"].superseded_by, Some(1));
        assert_eq!(m["w"].superseded_by, Some(2));
        assert_eq!(m["e"].superseded_by, None);
    }

    #[test]
    fn bash_never_auto_supersedes() {
        let h = vec![call("a", "bash", json!({"cmd": "ls"})), call("b", "bash", json!({"cmd": "ls"}))];
        let m = annotate(&h);
        assert_eq!(m["a"].superseded_by, None);
        assert_eq!(m["a"].tool_type, ToolType::BashRun);
    }

    #[test]
    fn glob_with_same_pattern_supersedes() {
        let h = vec![call("a", "list_dir", json!({"path": "src"})), call("b", "list_dir", json!({"path": "src"})), call("c", "list_dir", json!({"path": "docs"}))];
        let m = annotate(&h);
        assert_eq!(m["a"].superseded_by, Some(1));
        assert_eq!(m["c"].superseded_by, None);
    }
}
