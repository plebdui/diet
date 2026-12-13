// Tool calls written inline as <<CALL name {json}>>, constrained by grammars/toolcall.gbnf.
// Used when DIET_TOOLGRAMMAR=1; the server's native tool parser is not used in that mode.
pub const GRAMMAR: &str = include_str!("../grammars/toolcall.gbnf");

pub struct Parsed {
    pub text: String,
    pub calls: Vec<(String, String)>, // (tool name, JSON args text)
}

pub fn parse(s: &str) -> Parsed {
    let mut text = String::new();
    let mut calls = Vec::new();
    let mut rest = s;
    while let Some(start) = rest.find("<<CALL ") {
        text.push_str(&rest[..start]);
        let after = &rest[start + "<<CALL ".len()..];
        let Some(space) = after.find(' ') else { break };
        let name = after[..space].to_string();
        let body = &after[space + 1..];
        let Some(end) = body.find(">>") else { break };
        calls.push((name, body[..end].to_string()));
        rest = &body[end + 2..];
    }
    text.push_str(rest);
    Parsed { text: text.trim().to_string(), calls }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_text_and_calls() {
        let p = parse("Reading now. <<CALL read_file {\"path\": \"a.rs\"}>> Then done.");
        assert_eq!(p.calls, vec![("read_file".to_string(), "{\"path\": \"a.rs\"}".to_string())]);
        assert_eq!(p.text, "Reading now.  Then done.");
    }

    #[test]
    fn plain_text_has_no_calls() {
        let p = parse("Just an answer.");
        assert!(p.calls.is_empty());
        assert_eq!(p.text, "Just an answer.");
    }

    #[test]
    fn two_calls_in_one_reply() {
        let p = parse("<<CALL read_file {\"path\": \"a\"}>><<CALL read_file {\"path\": \"b\"}>>");
        assert_eq!(p.calls.len(), 2);
    }
}
