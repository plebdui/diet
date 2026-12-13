// Parser for the compaction card written by agent::build_card. Format: docs/card-spec.md.
use std::fmt;

use crate::agent::LEGEND;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpCode {
    Read,
    Write,
    Edit,
    Bash,
    List,
    Memory,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    None,
    File(usize),
    Cmd(String),
    Title(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Ok,
    Err(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    pub code: OpCode,
    pub target: Target,
    pub status: Status,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub files: Vec<String>,
    pub goal: String,
    pub constraints: Vec<String>,
    pub ops: Vec<Op>,
    pub note: Option<String>,
    pub next: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ParseError {
    MissingLegend,
    BadLegend,
    BadFileLine { line: usize },
    FileOutOfOrder { line: usize, expected: usize, got: usize },
    MissingGoal { line: usize },
    MissingOps { line: usize },
    BadOp { index: usize, reason: &'static str },
    FileRefOutOfRange { index: usize, id: usize },
    LineAfterNote { line: usize },
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

fn op_code(c: char) -> Option<OpCode> {
    Some(match c {
        'R' => OpCode::Read,
        'W' => OpCode::Write,
        'E' => OpCode::Edit,
        'B' => OpCode::Bash,
        'S' => OpCode::List,
        'M' => OpCode::Memory,
        '?' => OpCode::Other,
        _ => return None,
    })
}

fn parse_op(entry: &str, index: usize) -> Result<Op, ParseError> {
    let bad = |reason| ParseError::BadOp { index, reason };
    let mut chars = entry.chars();
    let code = chars.next().and_then(op_code).ok_or(bad("unknown op code"))?;
    let rest = chars.as_str();

    let (target, after) = if let Some(r) = rest.strip_prefix(" F") {
        let digits = r.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 {
            return Err(bad("file reference without a number"));
        }
        let n: usize = r[..digits].parse().map_err(|_| bad("file number out of range"))?;
        (Target::File(n), &r[digits..])
    } else if let Some(r) = rest.strip_prefix(" `") {
        let end = r.find('`').ok_or(bad("unclosed command quote"))?;
        (Target::Cmd(r[..end].to_string()), &r[end + 1..])
    } else if let Some(r) = rest.strip_prefix(" \"") {
        let end = r.find('"').ok_or(bad("unclosed title quote"))?;
        (Target::Title(r[..end].to_string()), &r[end + 1..])
    } else {
        (Target::None, rest)
    };

    let status = if after == "+" {
        Status::Ok
    } else if let Some(msg) = after.strip_prefix('!') {
        Status::Err(msg.to_string())
    } else {
        return Err(bad("missing status (+ or !)"));
    };
    Ok(Op { code, target, status })
}

fn op_code_char(code: OpCode) -> char {
    match code {
        OpCode::Read => 'R',
        OpCode::Write => 'W',
        OpCode::Edit => 'E',
        OpCode::Bash => 'B',
        OpCode::List => 'S',
        OpCode::Memory => 'M',
        OpCode::Other => '?',
    }
}

fn op_str(op: &Op) -> String {
    let target = match &op.target {
        Target::None => String::new(),
        Target::File(n) => format!(" F{n}"),
        Target::Cmd(c) => format!(" `{c}`"),
        Target::Title(t) => format!(" \"{t}\""),
    };
    let status = match &op.status {
        Status::Ok => "+".to_string(),
        Status::Err(m) => format!("!{m}"),
    };
    format!("{}{}{}", op_code_char(op.code), target, status)
}

// Inverse of parse: writes the same format agent::build_card writes.
pub fn render(card: &Card) -> String {
    let mut out = format!("{LEGEND}\n");
    for (i, f) in card.files.iter().enumerate() {
        out.push_str(&format!("F{} {}\n", i + 1, f));
    }
    out.push_str(&format!("G {}\n", card.goal));
    if !card.constraints.is_empty() {
        out.push_str(&format!("C {}\n", card.constraints.join(" | ")));
    }
    let ops: Vec<String> = card.ops.iter().map(op_str).collect();
    out.push_str(&format!("ops {}\n", ops.join(" | ")));
    if let Some(n) = &card.note {
        out.push_str(&format!("N {n}\n"));
    }
    if let Some(x) = &card.next {
        out.push_str(&format!("X {x}\n"));
    }
    out
}

pub fn parse(text: &str) -> Result<Card, ParseError> {
    let lines: Vec<&str> = text.lines().collect();
    let legend = lines.first().ok_or(ParseError::MissingLegend)?;
    if !legend.starts_with("L ") {
        return Err(ParseError::MissingLegend);
    }
    if *legend != LEGEND {
        return Err(ParseError::BadLegend);
    }

    let mut i = 1;
    let mut files: Vec<String> = Vec::new();
    while i < lines.len() && lines[i].starts_with('F') && lines[i][1..].starts_with(|c: char| c.is_ascii_digit()) {
        let (id, path) = lines[i][1..].split_once(' ').ok_or(ParseError::BadFileLine { line: i + 1 })?;
        let got: usize = id.parse().map_err(|_| ParseError::BadFileLine { line: i + 1 })?;
        if got != files.len() + 1 {
            return Err(ParseError::FileOutOfOrder { line: i + 1, expected: files.len() + 1, got });
        }
        files.push(path.to_string());
        i += 1;
    }

    let goal = match lines.get(i).and_then(|l| l.strip_prefix("G ")) {
        Some(g) => g.to_string(),
        None => return Err(ParseError::MissingGoal { line: i + 1 }),
    };
    i += 1;

    let mut constraints = Vec::new();
    if let Some(c) = lines.get(i).and_then(|l| l.strip_prefix("C ")) {
        constraints = c.split(" | ").map(|s| s.to_string()).collect();
        i += 1;
    }

    // P10.3: optional snapshot line "H F1=hash ..." (see agent::build_card)
    if lines.get(i).map(|l| l.starts_with("H ")).unwrap_or(false) {
        i += 1;
    }

    let ops_line = lines.get(i).ok_or(ParseError::MissingOps { line: i + 1 })?;
    let ops_text = ops_line.strip_prefix("ops ").ok_or(ParseError::MissingOps { line: i + 1 })?;
    i += 1;
    let mut ops = Vec::new();
    if !ops_text.is_empty() {
        for (index, entry) in ops_text.split(" | ").enumerate() {
            // P9.3: "N*op" stands for N identical ops.
            let (repeat, entry) = match entry.split_once('*') {
                Some((n, rest)) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => (n.parse::<usize>().unwrap_or(1).max(1), rest),
                _ => (1, entry),
            };
            let op = parse_op(entry, index)?;
            if let Target::File(id) = op.target {
                if id == 0 || id > files.len() {
                    return Err(ParseError::FileRefOutOfRange { index, id });
                }
            }
            for _ in 0..repeat {
                ops.push(op.clone());
            }
        }
    }

    let mut note = None;
    if let Some(line) = lines.get(i) {
        note = Some(line.strip_prefix("N ").ok_or(ParseError::LineAfterNote { line: i + 1 })?.to_string());
        i += 1;
    }
    let mut next = None;
    if let Some(line) = lines.get(i) {
        if let Some(x) = line.strip_prefix("X ") {
            next = Some(x.to_string());
            i += 1;
        }
    }
    if i < lines.len() {
        return Err(ParseError::LineAfterNote { line: i + 1 });
    }

    Ok(Card { files, goal, constraints, ops, note, next })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::build_card;
    use serde_json::{json, Value};

    fn user(c: &str) -> Value {
        json!({"role": "user", "content": c})
    }

    fn call(id: &str, name: &str, args: Value, result: &str) -> Vec<Value> {
        vec![
            json!({"role": "assistant", "content": null, "tool_calls": [
                {"id": id, "type": "function", "function": {"name": name, "arguments": args.to_string()}}]}),
            json!({"role": "tool", "tool_call_id": id, "content": result}),
        ]
    }

    // Ten varied synthetic histories; each is built into a card by the real builder.
    fn fixture_histories() -> Vec<(String, Vec<Value>)> {
        let mut out = Vec::new();
        for n in 1..=10usize {
            let mut h = vec![user(&format!("fixture {n}: work on the parser"))];
            for k in 0..n {
                let path = format!("src/file{}.rs", k % 4);
                h.extend(call(&format!("r{k}"), "read_file", json!({"path": path}), "fn main() {}"));
                if k % 3 == 1 {
                    h.extend(call(&format!("e{k}"), "edit_file", json!({"path": path, "old": "a", "new": "b"}),
                        if k % 2 == 0 { "ok" } else { "[error: old text not found]" }));
                }
                if k % 4 == 2 {
                    h.extend(call(&format!("b{k}"), "bash", json!({"cmd": "cargo test | tail"}), "test result: ok"));
                }
            }
            out.push((format!("card_{n:02}"), h));
        }
        out
    }

    #[test]
    fn built_cards_round_trip_through_parser() {
        let write = std::env::var("WRITE_FIXTURES").is_ok();
        for (name, history) in fixture_histories() {
            let text = build_card("", &history);
            if write {
                let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("test/fixtures/cards");
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join(format!("{name}.txt")), &text).unwrap();
            }
            let card = parse(&text).unwrap_or_else(|e| panic!("{name} failed to parse: {e}\n{text}"));
            assert_eq!(card.goal, format!("{}", history[0]["content"].as_str().unwrap()));
            assert!(!card.ops.is_empty());
        }
    }

    // Parses every card file in $CHECK_CARDS_DIR (e.g. grammar-generated cards). Skipped when unset.
    #[test]
    fn check_card_files() {
        let Ok(dir) = std::env::var("CHECK_CARDS_DIR") else { return };
        let mut failures = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let text = std::fs::read_to_string(&path).unwrap();
            if let Err(e) = parse(&text) {
                failures.push(format!("{}: {e}", path.display()));
            }
        }
        assert!(failures.is_empty(), "unparseable cards:\n{}", failures.join("\n"));
    }

    // Offline P2.6 check: 30 turns, a compaction every 10 turns (3 total). Every card must
    // parse and the constraint from turn 1 must survive. Prints card sizes.
    #[test]
    fn thirty_turn_session_cards_parse_and_keep_constraint() {
        let mut history: Vec<Value> = vec![user("Don't modify the tests. Work in src/card.rs.")];
        let mut card = String::new();
        let mut sizes = Vec::new();
        for turn in 1..=30usize {
            history.push(user(&format!("turn {turn}: keep going on the parser")));
            history.extend(call(&format!("r{turn}"), "read_file", json!({"path": format!("src/mod{}.rs", turn % 6)}), "fn x() {}"));
            history.push(json!({"role": "assistant", "content": format!("turn {turn} done")}));
            if turn % 10 == 0 {
                card = build_card(&card, &history);
                parse(&card).unwrap_or_else(|e| panic!("turn {turn} card failed: {e}\n{card}"));
                sizes.push(card.len());
                history.clear();
            }
        }
        assert!(card.contains("C Don't modify the tests"), "constraint lost:\n{card}");
        println!("P2.6 offline: card chars per compaction = {sizes:?}");
    }

    #[test]
    fn carried_card_keeps_files_and_ops_and_parses() {
        let (_, h1) = fixture_histories().remove(4);
        let first = build_card("", &h1);
        let (_, h2) = fixture_histories().remove(6);
        let second = build_card(&first, &h2);
        let card = parse(&second).unwrap();
        assert!(card.files.len() >= 4);
    }

    #[test]
    fn parses_hand_written_valid_card() {
        let text = format!("{LEGEND}\nF1 src/a.rs\nG fix build\nops R F1+ | E F1!old text | B `cargo test`+\nN run tests next\n");
        let card = parse(&text).unwrap();
        assert_eq!(card.files, vec!["src/a.rs"]);
        assert_eq!(card.ops.len(), 3);
        assert_eq!(card.ops[0].code, OpCode::Read);
        assert_eq!(card.ops[1].status, Status::Err("old text".to_string()));
        assert_eq!(card.ops[2].target, Target::Cmd("cargo test".to_string()));
        assert_eq!(card.note.as_deref(), Some("run tests next"));
    }

    #[test]
    fn rejects_bad_cards() {
        let legend = LEGEND;
        assert_eq!(parse("no legend here").unwrap_err(), ParseError::MissingLegend);
        assert_eq!(parse("L wrong legend\nG x\nops ").unwrap_err(), ParseError::BadLegend);
        assert!(matches!(parse(&format!("{legend}\nG x\nops Z F1+")), Err(ParseError::BadOp { .. })));
        assert!(matches!(parse(&format!("{legend}\nF1 a\nops R F1+")), Err(ParseError::MissingGoal { .. })));
        assert!(matches!(parse(&format!("{legend}\nF2 a\nG x\nops ")), Err(ParseError::FileOutOfOrder { .. })));
        assert!(matches!(parse(&format!("{legend}\nG x\nops R F3+")), Err(ParseError::FileRefOutOfRange { .. })));
        assert!(matches!(parse(&format!("{legend}\nF1 a\nG x\nops R F1+\nN a\nG again")), Err(ParseError::LineAfterNote { .. })));
        assert!(matches!(parse(&format!("{legend}\nG x\nops R F1")), Err(ParseError::BadOp { .. })));
    }
}

#[cfg(test)]
mod packing_tests {
    use super::*;

    #[test]
    fn packed_run_expands_to_the_same_ops() {
        let packed = format!("{}\nF1 a.rs\nG work\nops 3*R F1+ | E F1+\n", crate::agent::LEGEND);
        let raw = format!("{}\nF1 a.rs\nG work\nops R F1+ | R F1+ | R F1+ | E F1+\n", crate::agent::LEGEND);
        assert_eq!(parse(&packed).unwrap().ops, parse(&raw).unwrap().ops);
    }

    #[test]
    fn builder_packs_repeats_and_round_trips() {
        use serde_json::json;
        let mut h = vec![json!({"role": "user", "content": "read it"})];
        for i in 0..3 {
            h.push(json!({"role": "assistant", "content": null, "tool_calls": [{"id": format!("c{i}"), "type": "function", "function": {"name": "read_file", "arguments": "{\"path\": \"a.rs\"}"}}]}));
            h.push(json!({"role": "tool", "tool_call_id": format!("c{i}"), "content": "fn x() {}"}));
        }
        let card = crate::agent::build_card("", &h);
        assert!(card.contains("3*R F1+"), "{card}");
        assert_eq!(parse(&card).unwrap().ops.len(), 3);
    }
}
