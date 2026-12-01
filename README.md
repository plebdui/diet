# orplecode

A native terminal coding agent for a **local** llama.cpp server, with **Obsidian long-term memory**. Rust rewrite of the original Python/curses tool — one static binary, no runtime deps.

It talks straight to an OpenAI-compatible endpoint (llama.cpp `llama-server`), drives real work through tools (shell, file read/write/edit), and uses an Obsidian vault as a persistent brain.

## Features

- **Full-screen TUI** (crossterm): title bar, scrolling message pane, bordered input, status bar, purple theme, transparent background.
- **Streaming + tool-calling** agent loop: `bash`, `read_file`, `write_file`, `edit_file`, `list_dir`.
- **Obsidian long-term memory** as Markdown notes under `<vault>/orplecode-memory/`:
  - `memory_search / memory_read / memory_list / memory_save / memory_append / memory_delete`
  - near-duplicate detection (updates instead of duplicating), mtime-cached reads
  - a linked **Memory Map** hub + per-category grouping
- **Automatic retrieval** — every message auto-searches the vault and injects the relevant notes into context, so memory is always consulted.
- **Context compaction** — when the conversation nears the context limit, the oldest turns are summarized into in-session working memory (never written to the vault).
- **Live stats** — memory count, tokens/sec, context used, current action, and an inline memory-activity log.

## Build

```
cargo build --release
```

## Run

```
orplecode serve      # start the llama-server backend
orplecode            # launch the TUI (also starts the server if down)
orplecode status | stop | logs
```

### Config (env)

| var | default |
| --- | --- |
| `ORPLECODE_API` | `http://127.0.0.1:8080/v1` |
| `ORPLECODE_MODEL` | `qwen3-coder-30b` |
| `ORPLECODE_VAULT` | `~/Documents/Obsidian Vault` |
| `ORPLECODE_HOST` / `ORPLECODE_PORT` | `127.0.0.1` / `8080` |
| `ORPLECODE_CPU_MOE` / `ORPLECODE_CTX` / `ORPLECODE_THREADS` | `40` / `32768` / `8` |

The vault's `Rules.md` (if present) is always loaded as hard rules; `memory-guide.md` and the generated `catalog.md` in `~/.local/share/orplecode/` steer memory behavior.

## License

MIT
