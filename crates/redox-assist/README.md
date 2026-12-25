# redox-assist

**Experimental.** Inline suggestions and fixes are off by default in Redox.

`redox-assist` produces Copilot-style inline suggestions for Redox from a code
model running on your own machine. It has no terminal or UI code; `redox-tui`
decides when to ask for a suggestion and how to draw it.

The model runs in a separate [`llama-server`](https://github.com/ggml-org/llama.cpp)
process rather than inside the editor. Redox can start and stop that server
itself, or connect to one you run. Requests go over plain HTTP to localhost.

## What the crate does

- **Models.** A small built-in list: Qwen2.5-Coder 1.5B (the default, fast),
  Qwen2.5-Coder 7B, and Qwen3-Coder 30B-A3B (heavy, smarter). A local `.gguf`
  file works too, and the model can change while the editor runs.
- **Server.** Starts `llama-server` with settings tuned for completion (a fixed
  context window, one slot, KV-cache reuse), watches `/health`, and stops it.
- **Context.** Builds the text before and after the cursor, plus a ring of
  chunks from other files you've visited, keeping the prompt stable so the
  server's prompt cache stays warm.
- **Requests.** Sends fill-in-the-middle requests to llama-server's `/infill`,
  or to `/completion` / OpenAI-style `/v1/completions` with a prompt Redox
  formats itself. A background worker answers only the latest request and
  cancels the rest. Multi-line completions stream on all three routes.
  The worker stops reading when the suggestion is complete. Warm-ups
  cache the prompt before you start typing. Prefetching asks for the next
  suggestion while you review the current one.
- **Cleanup.** Trims what the model returns so a suggestion never repeats the
  code after the cursor or runs past the end of the block.
- **Suggestions.** Accept all, a word or a line, and keep a suggestion alive
  while you type the characters it predicted. Auto-paired brackets can
  close on a later line without duplicating the closer on acceptance.
- **Fixes.** Asks the model to write an existing line again, with the old
  line, or a diagnostic's message, in a comment above the gap. For a
  diagnostic its answer replaces the line. Otherwise Redox keeps the old line
  and proposes small word and spacing changes between matching tokens.
  When a possible typo resembles a word elsewhere in the file, a second
  request checks whether the model writes that word without seeing the
  original line. Typo checks skip files over 512 KiB.
  Long lines can wrap inside their brackets without the model. Lines over
  1,024 characters are never replaced from a clipped preview.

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

## Measuring suggestions

`examples/eval.rs` hides code from a project, asks a running llama-server for
it through this crate's own context building and cleanup, and reports how
often the answer matches and how long it took:

```text
llama-server -hf ggml-org/Qwen2.5-Coder-1.5B-Q8_0-GGUF:Q8_0 --port 8099 \
    -c 16384 -np 1 -b 1024 -ub 1024 --cache-reuse 256 --cache-ram 0
cargo run -p redox-assist --release --example eval -- --repo . --keystroke
```

`--task block` hides block bodies instead of the rest of a line. `--keystroke`
times a request just after the one before it, the cost of a keystroke once
the server has the file cached; without it, every spot starts cold.
`--cache-ram 0` stops the server answering repeat runs from memory.

`--task fix` measures fixes. A third of its lines go in as written, where any
fix is a false alarm; the rest have two letters swapped in a word, or a space
dropped or doubled. It reports how often the fix restores the original line.
On 60 lines of this repository the default model made no false alarms,
restored 70% of the typos and 75% of the spacing slips, and offered nothing
for most of the rest. `--no-model` leaves the model out, which measures the
checks made without it. It also reports how many planted typos the file
vocabulary could restore if the confirmation were perfect. This is a
candidate coverage measure, separate from model accuracy.
