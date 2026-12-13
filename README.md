# Diet

Diet is a Rust terminal coding agent. It sends chat-completion requests to an OpenAI-compatible server, streams replies, and lets the model use shell, file, and Obsidian memory tools. The default setup runs a local llama.cpp server.

## Project map

The source is intentionally kept as a standard Cargo project: `Cargo.toml`, `Cargo.lock`, and focused modules in `src/`. The linked Obsidian notes provide the visual project map: open **Diet Project** in `~/Documents/Obsidian Vault/diet-memory/` and follow its links to the agent, model setup, tools, memory, and TUI notes.

## Build

```sh
cargo build --release
```

## Run

```sh
diet                 # open the TUI; starts the built-in local server if needed
diet model           # interactively change the API URL, model ID, or local model
diet serve            # start the built-in llama.cpp server only
diet run "prompt"    # send one prompt without opening the TUI
diet status
diet stop
diet logs
```

The default model is [Qwen3-30B-A3B-abliterated](https://huggingface.co/huihui-ai/Qwen3-30B-A3B-abliterated), loaded as a Q4_K_M GGUF from [this compatible repository](https://huggingface.co/Sowkwndms/Qwen3-30B-A3B-abliterated-Q4_K_M-GGUF). Diet keeps the requested model ID while llama.cpp loads the quantized weights. It downloads them on first launch. The local server must be available at `~/llama.cpp/build/bin/llama-server`.

`diet model` presents four choices: the recommended model, another Hugging Face GGUF repo, a downloaded GGUF file, or an already-running API server. It saves settings in `~/.config/diet/config`. External endpoints must be started separately. The current wizard does not configure API-key authentication, and tool calling depends on the selected server and model.

## Settings

Environment variables override saved settings.

| Variable | Default |
| --- | --- |
| `DIET_API` | `http://127.0.0.1:8080/v1` |
| `DIET_MODEL` | `huihui-ai/Qwen3-30B-A3B-abliterated` |
| `DIET_MODEL_FILE` | `hf:Sowkwndms/Qwen3-30B-A3B-abliterated-Q4_K_M-GGUF:Q4_K_M` |
| `DIET_VAULT` | `~/Documents/Obsidian Vault` |
| `DIET_HOST` / `DIET_PORT` | `127.0.0.1` / `8080` |
| `DIET_CPU_MOE` / `DIET_CTX` / `DIET_THREADS` | `40` / `24576` / `8` |

## Obsidian files

- `diet-memory/` stores durable notes, `System.md`, `Rules.md`, the `Memory Map`, and generated category pages for graph navigation.
- `diet-short-term/` stores context saved during conversation compaction. These notes are retrieved on demand, not automatically injected.
- `~/.local/share/diet/catalog.md` is a compact list of memory titles loaded into the model context.

Durable notes link to the Memory Map and to their category page. The Obsidian graph can show how project subsystems and remembered facts connect.

## License

MIT
