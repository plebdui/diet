# diet

A terminal coding agent for a local llama.cpp server. It runs on an 8 GB GPU with a 27,648-token context window, and it keeps long sessions usable through structured compaction, tool-output eviction, and a pinned set of your own requests.

## Requirements

- Rust (stable) to build
- A llama.cpp build with `llama-server` at `~/llama.cpp/build/bin/llama-server`
- A GGUF model. The default is Qwen3.5-9B Q4_K_M, set in `~/.config/diet/config`

## Build and install

```
cargo build --release
install -m 755 target/release/diet ~/.local/bin/diet
```

## Usage

```
diet              # full-screen chat
diet run "task"   # one turn, prints the reply (for scripts and tests)
diet status       # is the model server up, and which model is loaded
diet serve        # start the server
diet stop         # stop the server
diet logs         # follow the server log
diet model        # choose the endpoint or model
```

## How context is kept small

- **Budget:** compaction starts at 70% of the window (`DIET_CTX`, default 27648). Requests reserve room for the reply.
- **Eviction first:** superseded tool results are dropped, then old directory listings, then long outputs are cut to their head and tail, then the oldest are stubbed. The last two user turns are never touched (`DIET_EVICTION=0` turns this off).
- **Card:** when eviction isn't enough, the middle of the conversation becomes a code-built state card. It holds the file table, the goal, the coded ops with status, and any constraints. No model call is involved. The card is checked against the workspace and the real tool history, and repaired where it can be.
- **Pinned requests:** your own messages are kept verbatim. Rules and constraints are kept ahead of other requests.
- **Stable prefix:** the system prompt, pinned requests, and card are kept byte-identical between turns, so llama.cpp reuses its cache. Recalled notes are moved out of the prefix.

## Speed

- Prefix cache reuse (`cache_prompt`): prefill fell 83% on the benchmark, and total time per call fell 70%.
- Keep-alive connections by default (`DIET_KEEPALIVE=0` turns it off).
- Read-only tool calls in one round run in parallel (up to four at a time).
- Only the tool schemas likely to be needed are sent each round. Set `DIET_SCHEMA_DIET=0` to send them all.
- Per-turn response budgets: 300 tokens after a successful tool result, 500 after an error, 1000 for a first reply, 600 otherwise.

## Memory

Notes are plain text, not Obsidian:

- `~/.local/share/diet/notes/memory/`: long-term notes. `System.txt` is the system prompt, `Rules.txt` the rules.
- `~/.local/share/diet/notes/short-term/`: working log, rotated at 200 KB.

The model can search, read, save, append to, and delete notes with the `memory_*` tools. Automatic per-message recall is off; set `DIET_RECALL=1` to turn it on.

## Environment variables

| Variable | Default | Effect |
|---|---|---|
| `DIET_CTX` | 27648 | Context window in tokens |
| `DIET_DEBUG` | off | Writes per-call timings and compaction events to `~/.local/share/diet/debug.log` |
| `DIET_EVICTION` | on | `0` disables tool-output eviction |
| `DIET_RECALL` | off | `1` enables automatic note recall |
| `DIET_KEEPALIVE` | on | `0` opens a new connection per request |
| `DIET_THINK` | off | `1` turns on the model's thinking mode |
| `DIET_SCHEMA_DIET` | on | `0` sends every tool schema every round |
| `DIET_TOOLGRAMMAR` | off | `1` writes tool calls as `<<CALL name {json}>>`, constrained by `grammars/toolcall.gbnf` |

## Tests

```
cargo test --release
```

## Measured (live, 30-turn sessions unless noted)

- Prefix cache: prefill 3,683 ms to 619 ms per call; re-processed tokens down 87%.
- Compaction: eviction freed 450 to 3,000 tokens per event. The card path freed about 11,500 tokens in one forced run.
- Stable prefix: 1,547 tokens, unchanged across a 30-turn run.
- Recall of a turn-1 rule at turn 30: correct, after the pinned-request fix.
- Latency: generation is about two-thirds of call time. Connection overhead is 18 ms median with keep-alive.
- Thinking off: no runs ended without an answer (0 of 10), down from 7 of 20.

Not yet measured: tool-call failure rate on real work, the tool-call grammar mode, and the parallel executor on slow tools.

## Layout

- `src/agent.rs`: the turn loop, compaction, batching
- `src/card.rs`, `src/verify.rs`: the card format, parser, and checks
- `src/eviction.rs`, `src/history.rs`: tool-output eviction and supersession
- `src/constraints.rs`: extraction of user constraints
- `src/tools.rs`: tool schemas and dispatch
- `src/memory.rs`: notes
- `src/tui.rs`: the terminal interface
- `docs/card-spec.md`: the card format
- `grammars/`: GBNF grammars for the card and for tool calls
- `bench/`: the benchmark harness and results
