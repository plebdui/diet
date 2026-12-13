# Generates cards from the server with grammars/card.gbnf applied, one file per prompt.
# usage: grammar_test.py <outdir>
import json, pathlib, sys, urllib.request

GRAMMAR = (pathlib.Path(__file__).resolve().parent.parent / "grammars/card.gbnf").read_text()
API = "http://127.0.0.1:8080/completion"
LEGEND = "L R read W write E edit B bash S list M memory ?other; +ok !err; Fn file; G goal; N note"
PROMPTS = [
    "Session: user asked to fix a build error in src/agent.rs. Agent read src/agent.rs, edited it, ran cargo test, which failed. Write the state card.",
    "Session: agent listed src, read main.rs and tui.rs, then wrote a new file docs/notes.md. Write the state card.",
    "Session: agent searched memory for 'compaction', saved a note, then read config.rs with no errors. Write the state card.",
    "Session: agent ran a bash command that printed a long error about missing module, then read Cargo.toml. Write the state card.",
    "Session: agent edited src/tools.rs and src/card.rs and both edits succeeded, then ran the tests. Write the state card.",
]

def generate(prompt):
    body = json.dumps({
        "prompt": prompt + "\nCard:\n",
        "grammar": GRAMMAR, "n_predict": 900, "temperature": 0, "stream": False,
        "cache_prompt": True,
    }).encode()
    req = urllib.request.Request(API, data=body, headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=600) as r:
        return json.loads(r.read())["content"]

def main():
    out = pathlib.Path(sys.argv[1]); out.mkdir(parents=True, exist_ok=True)
    for i, p in enumerate(PROMPTS, 1):
        text = generate(p)
        (out / f"gen_{i:02d}.txt").write_text(text if text.endswith("\n") else text + "\n")
        print(f"wrote gen_{i:02d}.txt")

if __name__ == "__main__":
    main()
