# redox-assist

`redox-assist` produces Copilot-style inline suggestions for Redox from a code
model running on your own machine. It has no terminal or UI code; `redox-tui`
decides when to ask for a suggestion and how to draw it.

The model runs in a separate [`llama-server`](https://github.com/ggml-org/llama.cpp)
process rather than inside the editor. Redox can start and stop that server
itself, or connect to one you run. Requests go over plain HTTP to localhost.

## What the crate does

- **Models.** A small built-in list: Qwen2.5-Coder 1.5B (the default, fast)
  and Qwen3-Coder 30B-A3B (heavy, smarter). A local `.gguf` file works too.
- **Server.** Starts `llama-server` with settings tuned for completion (a fixed
  context window, one slot, KV-cache reuse), watches `/health`, and stops it.
- **Context.** Builds the text before and after the cursor, plus a ring of
  chunks from other files you've visited, keeping the prompt stable so the
  server's prompt cache stays warm.
- **Requests.** Sends fill-in-the-middle requests to llama-server's `/infill`,
  or to `/completion` / OpenAI-style `/v1/completions` with a prompt Redox
  formats itself. A background worker answers only the latest request and
  cancels the rest.
- **Cleanup.** Trims what the model returns so a suggestion never repeats the
  code after the cursor or runs past the end of the block.
- **Suggestions.** Accept all, a word or a line, and keep a suggestion alive
  while you type the characters it predicted.

## Usage

```rust,no_run
use redox_assist::{Assist, AssistConfig, Snapshot};

let mut assist = Assist::new(AssistConfig { enabled: true, ..AssistConfig::default() })?;
assist.start()?;

// On each pause in typing:
// assist.request(&Snapshot { buffer_key, version, path, buffer, cursor });
// Each frame:
// if let Some(suggestion) = assist.poll() { /* draw suggestion.first_line() */ }
# Ok::<(), redox_assist::AssistError>(())
```
