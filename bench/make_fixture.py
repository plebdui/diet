# Builds a deterministic 10-turn conversation trace from real repo files.
# Assistant replies are fixed text so every run sends identical history.
import json, pathlib, sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
SYSTEM = (ROOT.parent / "Documents/Obsidian Vault/diet-memory/System.md").read_text(errors="ignore")[:8000]
FILES = ["src/agent.rs", "src/config.rs", "src/tools.rs", "src/memory.rs", "src/tui.rs",
         "src/main.rs", "README.md", "Cargo.toml", "src/agent.rs", "src/tools.rs"]

msgs = [{"role": "system", "content": SYSTEM}]
trace = []
for i, rel in enumerate(FILES, 1):
    body = (ROOT / rel).read_text(errors="ignore")[:2000]
    msgs.append({"role": "user", "content": f"Turn {i}: what does this file do? {rel}\n\n{body}"})
    trace.append({"turn": i, "messages": list(msgs)})
    msgs.append({"role": "assistant", "content": f"Turn {i} noted: {rel} reviewed."})

out = ROOT / "bench/fixtures/baseline_10turn.jsonl"
with out.open("w") as f:
    for t in trace:
        f.write(json.dumps(t) + "\n")
print(f"wrote {out} ({len(trace)} turns)")
