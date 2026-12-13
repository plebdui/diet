# Replays the fixture against llama-server and records per-turn timings.
# usage: run_bench.py <out.csv> <cache_prompt 0|1> [iterations]
import csv, json, sys, time, urllib.request, pathlib

FIX = pathlib.Path(__file__).resolve().parent / "fixtures/baseline_10turn.jsonl"
API = "http://127.0.0.1:8080/v1/chat/completions"
MODEL = "qwen3.5-9b"

def call(messages, cache_prompt):
    body = json.dumps({"model": MODEL, "messages": messages, "max_tokens": 32,
                       "temperature": 0, "stream": False, "cache_prompt": bool(cache_prompt)}).encode()
    req = urllib.request.Request(API, data=body, headers={"Content-Type": "application/json"})
    t0 = time.time()
    with urllib.request.urlopen(req, timeout=600) as r:
        resp = json.loads(r.read())
    total_ms = (time.time() - t0) * 1000
    tm = resp.get("timings", {})
    return tm, total_ms

def main():
    out, cache = sys.argv[1], int(sys.argv[2])
    iters = int(sys.argv[3]) if len(sys.argv) > 3 else 5
    turns = [json.loads(l) for l in FIX.open()]
    with open(out, "w", newline="") as f:
        w = csv.writer(f)
        w.writerow(["iter", "turn", "prompt_tokens", "prefill_ms", "gen_ms", "gen_tps", "total_ms"])
        for it in range(iters):
            for t in turns:
                tm, total = call(t["messages"], cache)
                w.writerow([it, t["turn"], tm.get("prompt_n", 0), round(tm.get("prompt_ms", 0), 1),
                            round(tm.get("predicted_ms", 0), 1), round(tm.get("predicted_per_second", 0), 2),
                            round(total, 1)])
                f.flush()
    print(f"wrote {out}")

if __name__ == "__main__":
    main()
