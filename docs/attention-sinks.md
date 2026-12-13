# P4.1 — Attention sink support evaluation

Build: llama.cpp `f74e2fa` (version 0.7.0-dev), as used by `llama-server` on this machine.

## Findings

| Question | Answer |
|---|---|
| Mainline sink / keep support | **Yes, partial.** `--keep N` (`params.n_keep`) keeps the first N prompt tokens when the context shifts. `-1` keeps everything. |
| How it works | On overflow, `server-context.cpp` (~line 3396) removes the middle of the KV cache with `seq_rm` and shifts the tail with `seq_add`. The kept prefix is never evicted. |
| Full StreamingLLM sinks | **No.** Mainline does not keep a fixed set of sink tokens plus a sliding window. It keeps a prefix and discards the middle. |
| Fork `troed/llama.cpp-adaptive-kv-streaming` | Not evaluated. The fork is not needed, because mainline already covers the prefix-keep case. |
| q8_0 KV compatibility | Shift uses `seq_rm`/`seq_add`, which work on the cache regardless of type. **Not yet tested** with `--cache-type-k q8_0 --cache-type-v q8_0` on this server. |
| Qwen3.5-9B compatibility | **Not yet tested.** The shift has to run on a live session that overflows the 27,648-token window. |

## Fit with diet

- `cache_prompt` (Phase 1) and context shift both touch the prefix. The prefix is the stable zone (system prompt, pinned requests, card, about 1,547 tokens measured). Keeping it with `--keep` means the prefix survives a shift, so the cache stays valid.
- Setting `--keep` to the stable-zone token count is P4.2. That needs a server restart and a live overflow test.

## Decision

- P4.1 result: **sink-like prefix keep is available in mainline.** Full StreamingLLM sinks are not.
- P4.2 is worth doing as a prefix keep, not a full sink. It should be tested after the live run finishes, since the server restart would interrupt it.
