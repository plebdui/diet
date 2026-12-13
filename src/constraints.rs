// Pattern-based extraction of user constraints for the card's C line. No model call.
// False negatives are acceptable; false positives only cost tokens.
pub const CONSTRAINT_CAP: usize = 600; // ~200 tokens across all constraints
const ITEM_CHARS: usize = 200;

const NEGATIONS: &[&str] = &["don't", "dont", "do not", "never", "without", "must not", "shouldn't", "should not", "cannot", "can't"];
const REQUIRE: &[&str] = &["must", "should", "needs to", "need to", "only", "make sure", "always"];
const PATH_EXT: &[&str] = &[".rs", ".md", ".toml", ".py", ".json", ".ts", ".js", ".html", ".css"];

pub fn extract(text: &str) -> Vec<String> {
    // Sentence breaks without splitting on the dot inside file names like main.rs.
    let split = text.replace(". ", "\n").replace("! ", "\n").replace("? ", "\n");
    let mut out = Vec::new();
    for raw in split.split('\n') {
        let s = raw.trim().trim_end_matches(['.', '!', '?']).trim();
        if s.is_empty() {
            continue;
        }
        let low = s.to_lowercase();
        let negated = NEGATIONS.iter().any(|n| low.contains(n));
        let required = REQUIRE.iter().any(|n| low.contains(n));
        let pathy = s.contains('/') || PATH_EXT.iter().any(|e| low.contains(e));
        if negated || required || pathy {
            out.push(s.chars().take(ITEM_CHARS).collect::<String>().replace('|', "/"));
        }
    }
    out
}

// Rules the user stated outright. These are kept ahead of ordinary constraints.
pub fn is_priority(item: &str) -> bool {
    let l = item.to_lowercase();
    l.contains("rule") || l.contains("constraint") || l.contains("never") || l.contains("don't") || l.contains("must not")
}

// Dedupe key: ignores digits, so "Turn 3: ..." and "Turn 4: ..." with the same wording match.
pub fn key(item: &str) -> String {
    item.to_lowercase().chars().filter(|c| !c.is_ascii_digit()).take(60).collect()
}

// Priority items first (newest first), then the rest with what budget is left (newest first).
// Returns (kept in original order, dropped).
pub fn cap(items: Vec<String>) -> (Vec<String>, Vec<String>) {
    let mut keep = vec![false; items.len()];
    let mut used = 0;
    for pass in [true, false] {
        for i in (0..items.len()).rev() {
            if is_priority(&items[i]) != pass {
                continue;
            }
            let cost = items[i].chars().count() + 3;
            if used + cost <= CONSTRAINT_CAP {
                used += cost;
                keep[i] = true;
            }
        }
    }
    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    for (i, item) in items.into_iter().enumerate() {
        if keep[i] {
            kept.push(item);
        } else {
            dropped.push(item);
        }
    }
    (kept, dropped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_negations_requirements_and_paths() {
        let got = extract("Don't modify the tests. Edit src/main.rs next. Thanks a lot");
        assert_eq!(got, vec!["Don't modify the tests", "Edit src/main.rs next"]);
    }

    #[test]
    fn ignores_plain_chatter() {
        assert!(extract("hello there, how are you").is_empty());
    }

    #[test]
    fn constraint_survives_five_compactions() {
        use crate::agent::build_card;
        use serde_json::json;
        let mut card = build_card("", &[json!({"role": "user", "content": "Don't modify the tests."})]);
        for i in 0..5 {
            let rest = vec![
                json!({"role": "user", "content": format!("unrelated step {i}")}),
                json!({"role": "assistant", "content": "ok"}),
            ];
            card = build_card(&card, &rest);
        }
        assert!(card.contains("C Don't modify the tests"));
        assert!(crate::card::parse(&card).unwrap().constraints.iter().any(|c| c == "Don't modify the tests"));
    }

    #[test]
    fn stated_rule_survives_a_flood_of_later_constraints() {
        let mut items = vec!["RULE: don't modify the tests".to_string()];
        items.extend((0..60).map(|i| format!("Turn {i}: call read_file once on a.rs, do not use bash")));
        let (kept, _) = cap(items);
        assert!(kept.iter().any(|c| c.starts_with("RULE")));
    }

    #[test]
    fn dedupe_key_matches_same_wording_with_different_turn_numbers() {
        assert_eq!(key("Turn 3: do not use bash"), key("Turn 9: do not use bash"));
    }

    #[test]
    fn cap_drops_oldest_first() {
        let items: Vec<String> = (0..40).map(|i| format!("must do item {i:02} with some extra words")).collect();
        let (kept, dropped) = cap(items);
        assert!(!dropped.is_empty());
        assert!(kept.last().unwrap().contains("item 39"));
        assert!(kept.iter().map(|s| s.len() + 3).sum::<usize>() <= CONSTRAINT_CAP);
    }
}
