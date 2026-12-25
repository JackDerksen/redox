# Redox user guide

[Back to README](README.md) · [Configuration reference](CONFIGURATION.md)

Commands and default keybindings for everyday editing. The leader key defaults
to `Space`; keybindings can be changed in your configuration.

- [Running Redox and restoring sessions](#running-redox)
- [Command mode](#command-mode)
- [Calculator and conversions](#calculator)
- [File navigation, finder, and pinboard](#file-navigation)
- [Language tools and diagnostics](#language-tools)
- [Editing and motion](#editing-and-motion)
- [Splits](#splits)
- [Integrated terminal](#integrated-terminal)
- [Repeating edits and macros](#repeating-edits-and-macros)
- [Visual modes](#visual-modes)
- [Search and text objects](#search-and-text-objects)
- [Updates](#updates)
- [Configuration, state, and logs](#configuration-state-and-logs)

## Running Redox

```bash
redox <file_path>
```

Use `redox --help` for launch options and `redox --version` to print the
installed version.

Run `redox` without a path to open the startup dashboard. Press a shortcut
directly, or move with `j`/`k` and press `Enter`:

| Key | Action |
| --- | --- |
| `r` | Restore the previous session for the current project. |
| `f` | Open Finder. |
| `e` | Open the file explorer. |
| `n` | Create an empty, unnamed file. |
| `c` | Open the configuration file. |
| `q` | Quit. |

Use `:dashboard` to reopen it while editing. Open buffers and unsaved edits are
preserved; `Escape` returns to the previous buffer.

Sessions remember saved files, their cursor positions, and the active file when
Redox exits. Each project keeps its own, in `.redox/session.json` (see
[project state](CONFIGURATION.md#project-state)). Exiting an empty dashboard
leaves the previous session intact. Unsaved contents and split layouts are not
restored.

Name a new buffer on its first write, for example `:w file.rs`. The extension
selects syntax highlighting and the existing formatting tools. A failed write
keeps the buffer's previous name and contents, and a different existing file is
never overwritten.

Example:

```bash
redox ./README.md
```

Open straight into the explorer for any specified directory (including `.`):

```bash
redox src
```

## Command mode

Enter command mode with `:`. This also stops rain mode and opens the command
line.

| Command | Behaviour |
| ------- | --------- |
| `:<number>` | Jump to that line's first non-blank character. Line numbers start at 1; out-of-range numbers clamp to the first or last line. |
| `:w [path]` | Write the current buffer, optionally saving under a new name. Explorer buffers apply pending filesystem edits. |
| `:q` / `:quit` | Quit when all buffers are clean, or close the active surface buffer. |
| `:q!` | Force quit. |
| `:wq [path]` | Write the current buffer, optionally saving under a new name, then quit when all buffers are clean. |
| `:wa` / `:wall` | Write every modified file buffer, including hidden buffers, using the usual formatting and save checks. Unnamed buffers need `:w <path>` first. |
| `:qa` / `:qall` | Quit the editor and all its panes when all buffers are clean. Use `:qa!` / `:qall!` to discard unsaved changes. |
| `:wqa` / `:wqall` | Write every modified file buffer, then quit when all buffers are clean. Failed writes or pending explorer edits keep the editor open. |
| `:e <path>` | Open or switch to a file buffer. |
| `:e!` / `:reload` | Reload the active file from disk. |
| `:split [path]` / `:sp [path]` | Open a horizontal split, optionally showing another file. |
| `:vsplit [path]` / `:vs [path]` / `:vsp [path]` | Open a vertical split, optionally showing another file. |
| `:close` / `:clo` | Close the active split, keeping its buffer and unsaved edits. The last split stays open. |
| `:only` / `:on` | Keep the active editor pane and close the other splits, keeping their buffers and unsaved edits. |
| `:zoom` | Toggle maximising the active pane while preserving the other panes and their layout. |
| `:whichkey [prefix]` / `:which-key [prefix]` | Show key hints immediately. With no prefix, show common motions and key groups; try `ctrl`, `ctrl-shift`, `g`, `d`, or `<leader>` for specific hints. `Esc` dismisses the popup. |
| `:config` | Open the active configuration file, creating its parent directory when needed. |
| `:config reload` | Reload configuration, themes, and keybindings without restarting. |
| `:log "What happened"` | Preserve the recent log with a note, when optional logging is enabled. |
| `:dashboard` | Open the dashboard, keeping existing buffers and unsaved edits. |
| `:s/pattern/replacement[/g]` | Preview and apply regex replacements in the whole file, or just the visual selection. |
| `:10,20s/pattern/replacement/g` | Substitute within an inclusive line range. A single line number is also supported; `%` explicitly selects the whole file. |
| `:s/pattern/replacement/gc` | Confirm each replacement: `y` accepts, `n` skips, `a` accepts all remaining matches, `l` accepts and stops, and `q` or `Escape` stops. Accepted replacements form one undo step. |
| `:convert <value> <source> to <target>` | Preview a base, unit or colour conversion. Press `Enter` to insert the result. |
| `:check-update` | Check GitHub for a newer stable release and show update instructions. |
| `:colorscheme <name>` | Apply a named theme for the current session. Bare `:colorscheme` shows the active theme. |
| `:bn` / `:bnext` | Switch to the next buffer in MRU order. |
| `:bp` / `:bprev` | Switch to the previous buffer in MRU order. |
| `:b <name/number>` / `:buffer <name/number>` | Show an existing buffer in the current pane using its ID from `:ls`, filename, full path, or unique partial name. Switching preserves unsaved edits. |
| `:bd [name/number]` / `:bdelete [name/number]` | Delete the current or specified buffer from the session and close its panes. The last pane switches to another buffer or a blank buffer. Files on disk are kept; unsaved buffers require `:bd!` to discard changes. |
| `:tab <number>` | With the tab bar enabled, switch to the tab at that position, counting from 1. |
| `:tab close [number]` | Close the current tab, or the one at that position, as `:bd` would. `:tab close!` also closes pinned tabs without asking and discards unsaved changes. |
| `:tab pin` | Pin the current tab to the start of the tab bar, or unpin it. Pins are saved with the project and reopen with it. Closing a pinned tab asks for `y` first; `:bd!` closes it without asking. |
| `:sidebar` | Toggle the sidebar file tree. |
| `:todos` / `:todo` | Open the todo list for the project. |
| `:enew` / `:ene` | Open a new unnamed buffer in the current pane, keeping the previous buffer and its unsaved edits. |
| `:ls` | List one row per buffer: `>` marks the current buffer, `[1,2]` lists its panes, `[hidden]` marks a hidden buffer, `+` marks unsaved edits, and `!` marks changes on disk. A fullscreen icon (or `^`) marks the zoomed pane; the other panes are minimised. File-type icons appear when icons are enabled. |
| `:delm {marks}` / `:delmarks {marks}` | Delete the current buffer's named marks, given as letters and ranges, e.g. `:delm a c-e`. `:delm!` deletes all of them. |
| `:macros` | List the current session's macro registers and recorded key sequences. |
| `:ex` / `:explorer` | Toggle the file explorer. |
| `:about` | Toggle the about popup. |
| `:rain` | Toggle rain mode. |
| `:zen` | Toggle zen mode. |
| `:perf` / `:perf popup` | Toggle the performance metrics popup. |
| `:undo-tree` | Open and focus the undo tree panel, focus it when it is open, or close it when it has focus. |
| `:lsp list` | Open the language tools marketplace. |
| `:lsp status` | Show the active buffer's detected language tools. |
| `:assist` / `:assist status` | Show the status, model, and latency of experimental inline suggestions. |
| `:assist on` / `:assist off` / `:assist toggle` | Turn inline suggestions on or off for this session, starting or stopping the model server. |
| `:assist restart` | Restart the model server, for example after it exits. |
| `:assist model` / `:assist model <id>` | List the models with their sizes and whether each is downloaded, or switch to one for this session. |
| `:assist multiline` / `:assist multiline on` / `:assist multiline off` | Switch between suggestions of several lines and of one line, for this session. |
| `:assist fix` | Look for a fix to the cursor line: its diagnostic if it has one, otherwise spacing, typos and length. |

Command and subcommand completions appear as ghost text at the end of the input,
regardless of cursor position. Press `Tab` from anywhere in the input to accept
and move the cursor to the end, `ctrl+n` / `ctrl+p` to cycle suggestions, or
`Shift+Tab` to cycle backwards. `Enter` runs only the text you have typed or
accepted. Use `Up` / `Down` for command history, `Left` / `Right` to move within
the command line, and `Escape` / `ctrl+c` to cancel.

Command, search, and Finder inputs accept `ctrl+v` to paste from the system
clipboard, as well as terminal paste. Text is inserted at the input cursor; line
breaks become spaces and pasting does not submit the input.

`:colorscheme` also completes theme names from your configuration, plus the
built-in `default`. Commands from `[[bind]]` entries with a `command` field are
included too. Suggestions refresh after `:config reload`.

The command line calculator supports arithmetic, base and unit conversions, and
RGB/hex colours, with live result previews. `Enter` pastes the result at the
buffer cursor as one undoable edit.

### Calculator

Type an arithmetic expression after `:`, or use `:convert` for base, unit and
colour conversions. The answer appears as ghost text and updates while you edit
anywhere in the input. `Enter` inserts the result at the buffer cursor; `Escape`
leaves the buffer untouched. Number and unit conversions insert just the
resulting number. Colour conversions insert `#rrggbb` or `rgb(r, g, b)`.

| Input | Result |
| ----- | ------ |
| `5+(2x3)` | `11` |
| `convert 100 binary to decimal` | `4` |
| `convert 255 decimal to hex` | `ff` |
| `convert FF hex to decimal` | `255` |
| `convert 5 kg to lbs` | `11.0231131092439` |
| `convert (5+2) kg to g` | `7000` |
| `convert 12 in to ft` | `1` |
| `convert 1 acre to m2` | `4046.8564224` |
| `convert 1 usgal to L` | `3.785411784` |
| `convert 100 km/h to mph` | `62.1371192237334` |
| `convert 90 min to h` | `1.5` |
| `convert 90 minutes to seconds` | `5400` |
| `convert 5 kilograms to pounds` | `11.0231131092439` |
| `convert 180 deg to rad` | `3.14159265358979` |
| `convert 0 C to F` | `32` |
| `convert 273.15 K to C` | `0` |
| `convert 1 MiB to B` | `1048576` |
| `convert 8 Mb to MB` | `1` |
| `convert rgb(255, 128, 0) to hex` | `#ff8000` |
| `convert 255,128,0 rgb to hex` | `#ff8000` |
| `convert #ff8000 to rgb` | `rgb(255, 128, 0)` |
| `convert FF8000 hex to rgb` | `rgb(255, 128, 0)` |
| `convert #abc to rgb` | `rgb(170, 187, 204)` |

Arithmetic supports `+`, `-`, `*` or `x`, `/`, `%`, `^`, parentheses, decimals
and scientific notation.

Conversions use `convert value source to target`, such as `convert 100 km/h to
mph`. All supported units accept spaces. Underscores remain accepted between the
value and source, and before the target, within the `convert` command. Unit
conversions can take an arithmetic expression as their value, such as `convert
(5 + 2) kg to g`.

Base conversions take signed integers. Use `binary` / `bin`, `octal` / `oct`,
`decimal` / `dec`, or `hexadecimal` / `hex`. Any base from 2 through 36 can also
be written as a number, such as `convert z 36 to decimal`. Hexadecimal numbers
and colours share the name `hex`; the other format makes the conversion clear,
as in `convert FF hex to decimal` and `convert FF8000 hex to rgb`.

Base conversions retain exact values within the signed 128-bit range, including
integers beyond the arithmetic calculator's safe literal range of
±9,007,199,254,740,991. Unit conversions use the calculator's floating-point
precision.

Unit symbols are case-sensitive and must measure the same quantity:

| Quantity | Units and aliases |
| -------- | ----------------- |
| Distance | `mm`, `cm`, `m`, `km`, `in`, `ft`, `yd`, `mi`, `nmi` |
| Mass | `mg`, `g`, `kg`, `t`, `oz`, `lb` / `lbs`, `st` |
| Area | `mm2`, `cm2`, `m2`, `km2`, `in2`, `ft2`, `ha`, `acre` / `acres` |
| Volume | `ml` / `mL` / `cm3`, `l` / `L`, `m3`, `usgal`, `impgal`, `uscup`, `usfloz`, `impfloz` |
| Speed | `m/s`, `km/h` / `kph`, `mph`, `kn` / `knots` |
| Time | `ns`, `us`, `ms`, `s` / `sec`, `min`, `h` / `hr`, `d` / `day`, `wk` |
| Temperature | `C`, `F`, `K` |
| Angles | `deg`, `rad`, `turn` |
| Data sizes | `b` / `bit`, `B` / `byte`, `kb`, `Mb`, `Gb`, `Tb`, `kB` / `KB`, `MB`, `GB`, `TB`, `KiB`, `MiB`, `GiB`, `TiB` |

Full names accept singular and plural forms, including irregular plurals such as
`feet` and `inches`. They ignore case and accept Canadian/European and American
spellings, so `metres` / `meters` and `litres` / `liters` both work. This
applies on either side of `to`, and full names can be mixed with symbols.

| Quantity | Full name examples |
| -------- | ------------------ |
| Distance | `millimetres`, `centimetres`, `metres`, `kilometres`, `inches`, `feet`, `yards`, `miles`, `nautical miles` |
| Mass | `milligrams`, `grams`, `kilograms`, `tonnes`, `metric tons`, `ounces`, `pounds`, `stones` |
| Area | `square millimetres`, `square centimetres`, `square metres`, `square kilometres`, `square inches`, `square feet`, `hectares`, `acres` |
| Volume | `millilitres`, `litres`, `cubic centimetres`, `cubic metres`, `US gallons`, `Imperial gallons`, `US cups`, `US fluid ounces`, `Imperial fluid ounces` |
| Speed | `metres per second`, `kilometres per hour`, `miles per hour`, `knots` |
| Time | `nanoseconds`, `microseconds`, `milliseconds`, `seconds`, `minutes`, `hours`, `days`, `weeks` |
| Temperature | `Celsius`, `degrees Celsius`, `Fahrenheit`, `degrees Fahrenheit`, `kelvins` |
| Angles | `degrees`, `radians`, `turns` |
| Data sizes | `bits`, `bytes`, `kilobits`, `megabits`, `gigabits`, `terabits`, `kilobytes`, `megabytes`, `gigabytes`, `terabytes`, `kibibytes`, `mebibytes`, `gibibytes`, `tebibytes` |

For example, `convert 100 kilometres per hour to miles per hour` and `convert
(5 + 2) square metres to square feet` work directly. `secs`, `mins`, `hrs`, and
`wks` are also accepted. Regional measures still need their qualifier: use `US
gallons`, `Imperial gallons`, or `metric tons` rather than bare `gallons` or
`tons`.

`t` is a metric tonne, `st` is a stone, and `oz` is an ounce of mass. Volume
names beginning with `us` use US customary measures; `imp` means Imperial. A day
is 24 hours and a week is seven days. Months, years and currencies are excluded
because their conversions depend on context. Temperature conversions use
absolute temperatures, with `C` for Celsius, `F` for Fahrenheit and `K` for
kelvin.

`MB` is decimal megabytes; `MiB` is binary mebibytes. Lowercase `b` denotes bits
and uppercase `B` denotes bytes. These distinctions follow the
[NIST binary prefix definitions](https://physics.nist.gov/cuu/Units/binary.html).
Physical units follow standard definitions documented in the
[NIST conversion reference](https://www.nist.gov/pml/special-publication-811/nist-guide-si-appendix-b-conversion-factors/nist-guide-si-appendix-b9).

RGB inputs require three integers from 0 to 255. Hex colours accept three or six
digits, with an optional `#` when specifying `hex` as the source. Alpha channels
are not supported, at least not yet.


## File navigation

| Keys | Behaviour |
| ---- | --------- |
| `<space><space>` | Open the fuzzy file finder for the launch directory. |
| `<space>e` | Toggle the file explorer. |
| `<space>z` | Toggle zen mode, with a centred viewport and syntax colour in the current scope. |
| `<space>u` | Open and focus the undo tree panel, focus it, or close it when it has focus. |
| `<space>x` | Toggle the diagnostics list for the current file. |
| `<space>t` | Toggle the todo list for the project. |
| `<space>ca` | Show quick fixes for the diagnostic under the cursor. |
| `gd` | Go to symbol definition using the active LSP. |
| `ctrl+shift+k` | Request LSP completions in insert mode. |
| `Enter` | Open the selected explorer/finder entry. |
| `-` | Navigate to the parent directory in the explorer. |
| `ctrl+shift+p` | Open the pinboard for the current file or selected finder entry. |
| `ctrl+1` ... `ctrl+5` | Open a pinned file slot. |

The undo tree is a docked panel on the side opposite the sidebar: on the right
when the sidebar is on the left, and on the left when it is on the right. It
shows the history of the file in the editor and follows it: switching tabs,
opening a file from the sidebar, or moving to another split shows that file's
history, and the panel stays open until you close it. Like the sidebar, it
doesn't dim while the editor has focus.

Undo tree controls:

| Keys | Behaviour |
| ---- | --------- |
| `<space>u` or `:undo-tree` | Open and focus the panel, focus it, or close it when it has focus. |
| `j` / `k` or `Down` / `Up` | Move between undo states. |
| `h` / `l` or `Left` / `Right` | Move to the parent state / newest child state. |
| `Enter` | Restore the selected undo state, keeping focus in the panel. |
| `Escape` / `ctrl+c` | Return focus to the editor, leaving the panel open. |
| `:q` | Close the panel. |
| `ctrl+h` / `ctrl+l` | Move focus between the panel and the editor. |

Finder controls:

| Keys | Behaviour |
| ---- | --------- |
| Type text | Filter files with fuzzy matching. |
| `Backspace` | Delete the previous query character. |
| `Up` / `Down` | Move through results. |
| `ctrl+p` / `ctrl+n` | Move through results. |
| `Enter` | Open the selected file. |
| `ctrl+shift+p` | Pin the selected finder entry. |
| `ctrl+1` ... `ctrl+5` | Open a pinned file slot. |
| `Escape` / `ctrl+c` | Close the finder. |

Each project has its own pinboard, saved in its `.redox/pinboard.json`.

### Todo comments

Comments that start a note with a capitalised keyword and a colon are
highlighted, with the keyword drawn as a badge in its kind's colour:

| Kind | Keywords |
| ---- | -------- |
| FIX | `FIX`, `FIXME`, `BUG`, `FIXIT`, `ISSUE` |
| TODO | `TODO` |
| HACK | `HACK` |
| WARN | `WARN`, `WARNING`, `XXX` |
| PERF | `PERF`, `PERFORMANCE`, `OPTIM`, `OPTIMIZE` |
| NOTE | `NOTE`, `INFO` |
| TEST | `TEST`, `TESTING`, `PASSED`, `FAILED` |

An author or ticket can follow the keyword: `// TODO(jack): ...`. Only
keywords inside comments count, so `"TODO:"` in a string or in prose is left
alone. Files without a grammar fall back to `//`, `#`, `--`, `;` and `/* */`
comments.

`<space>t` or `:todos` lists every todo comment in the project (the directory
holding `.redox`, else the git work tree, else the launch directory), grouped by
file. The search skips files ignored by git and hidden files, and reads unsaved
buffers as they are. A preview shows the selected todo in context when the
window is wide enough.

Todo list controls:

| Keys | Behaviour |
| ---- | --------- |
| Type text | Filter by keyword, message, or path. Every word must match. |
| `Tab` / `shift+Tab` | Show only the next / previous kind, or every kind. |
| `Up` / `Down` or `ctrl+p` / `ctrl+n` | Move through todos. |
| `Enter` | Open the file at the selected todo. |
| `Escape` / `ctrl+c` / `ctrl+t` | Close the todo list. |

Pinboard controls:

| Keys | Behaviour |
| ---- | --------- |
| `j` / `k` or `Down` / `Up` | Move between pin slots. |
| `ctrl+n` / `ctrl+p` | Move between pin slots. |
| `p` or `shift+Enter` | Assign the current file to the selected slot. |
| `ctrl+1` ... `ctrl+5` | Assign directly to a slot while the pinboard is open. |
| `Enter` | Open the selected pinned file. |
| `shift+j` / `shift+k` | Reorder the selected pin down/up. |
| `d` | Delete the selected pin. |
| `Escape` / `ctrl+c` | Close the pinboard. |

## Language tools

Built-in Tree-sitter syntax highlighting covers Rust, Markdown, C/C++, Go,
Lua, Python, Swift, HTML, CSS, JavaScript/TypeScript, JSON, TOML, YAML, and Zig.

Redox can start installed language servers for supported file types and display
diagnostics inline, in the status bar, and in a diagnostics popup.

Open the language tools marketplace with `:lsp list`.

Swift support uses [SourceKit-LSP](https://github.com/swiftlang/sourcekit-lsp)
for completions, navigation, and compiler diagnostics. Install the Swift toolchain
and put `sourcekit-lsp` and `swift` on `PATH`, then enable SourceKit-LSP and
`swift format` in `:lsp list`. Swift 6 or newer provides `swift format lint` for
style diagnostics and `swift format format --in-place` for automatic formatting
on save. Formatting also works without enabling the marketplace entry. Both
commands use the project's `.swift-format` configuration when present.
Redox detects Swift packages through `Package.swift`, and build-server workspaces
through `buildServer.json` or `.bsp`. Xcode projects require a build-server setup;
see the [SourceKit-LSP documentation](https://github.com/swiftlang/sourcekit-lsp/tree/main/Documentation).

Zig support uses ZLS for language-server features, `zig ast-check` for linting,
and `zig fmt` on save. Enable ZLS and the Zig linter in `:lsp list`; Zig must be
on `PATH` for linting and formatting. The marketplace offers Homebrew installation;
disabling the Zig linter leaves the shared Zig compiler installed. On other
systems, install Zig and ZLS manually. Use compatible Zig and ZLS release series
as described in the [ZLS installation guide](https://zigtools.org/zls/install/).
`zig ast-check` catches syntax and basic compile errors without type checking;
use [ZLS build-on-save](https://zigtools.org/zls/guides/build-on-save/) for project
compilation diagnostics.

Go linting requires golangci-lint v2.0.0 or newer because Redox uses the v2-only
`--output.json.path stdout` and `--output.text.path stderr` flags. Check
`golangci-lint --version` before enabling it. If it reports v1, upgrade using the
[golangci-lint installation guide](https://golangci-lint.run/docs/welcome/install/local/)
and ensure the v2 binary is first on `PATH`. Existing v1 configurations also
need the [v2 migration](https://golangci-lint.run/docs/product/migration-guide/).

Completion controls:

| Keys | Behaviour |
| ---- | --------- |
| Typing code | Request completions automatically after a short pause. |
| `ctrl+i` | Show type, signature, or documentation for the symbol under the cursor. |
| `ctrl+shift+k` | Request completions in insert mode. |
| `ctrl+n` / `ctrl+p` or `Down` / `Up` | Move through completion results. |
| `Enter` | Accept the selected completion. |
| `tab` | Jump to the next snippet placeholder, or accept the inline suggestion. |
| `ctrl+e` | Close completions. |
| `Escape` | Leave insert mode. |

Marketplace controls:

| Keys | Behaviour |
| ---- | --------- |
| `j` / `k` or `Down` / `Up` | Move through tools. |
| `i` | Enable or install the selected tool. If the executable is already on `PATH`, Redox just enables it. |
| `u` | Disable or uninstall the selected tool when Redox knows how it was installed. |
| `Escape` / `ctrl+c` | Close the marketplace. |

Diagnostics controls:

| Keys | Behaviour |
| ---- | --------- |
| `<space>x` | Toggle the diagnostics list for the current file. |
| `j` / `k` or `Down` / `Up` | Move through diagnostics. |
| `Enter` | Jump to the selected diagnostic. |
| `a` | Open quick fixes for the selected diagnostic in a lower split. |
| `Escape` / `ctrl+c` | Close the lower quick-fix split, or close the diagnostics list when no split is open. |

Code action controls:

| Keys | Behaviour |
| ---- | --------- |
| `<space>ca` | Open quick fixes for the diagnostic under the cursor. |
| `j` / `k` or `Down` / `Up` | Move through available actions. |
| `Enter` | Apply the selected quick fix. |
| `Escape` / `ctrl+c` | Close the quick-fix popup. |

Symbol info controls:

| Keys | Behaviour |
| ---- | --------- |
| `ctrl+i` | Show symbol info in normal or insert mode. |
| `ctrl+tab` | Show symbol info in insert mode. |
| `j` / `k` or `Down` / `Up` | Scroll the symbol info popup. |
| `Escape` / `ctrl+c` | Close the symbol info popup. |

Other language tool commands:

| Command / keys | Behaviour |
| -------------- | --------- |
| `:lsp status` | Show the detected language, LSP, and linter for the current file. |
| `gd` | Go to symbol definition. |
| `ctrl+i` | Show symbol info. |
| Typing code or `ctrl+shift+k` | Request completions. |

### Inline suggestions

**Experimental and off by default.** Redox uses a local model to preview
code as grey ghost text. Review suggestions and fixes before accepting them.

To try it, install llama.cpp (`brew install llama.cpp`) and run `:assist on`.
The first start downloads the model. Use `:assist off` to stop it.
Set `enabled = true` under `[assist]` to enable it on startup.
See [inline suggestions](CONFIGURATION.md#inline-suggestions) for models,
memory needs, and options.

| Keys | Behaviour |
| ---- | --------- |
| Pausing while typing | Ask for a suggestion at the cursor when `automatic` is on. |
| `alt+\` | Request a suggestion immediately. |
| `alt+left` | Dismiss a suggestion or cancel a pending one and stay in insert mode. |
| `tab` | Accept the whole suggestion. Snippet placeholders come first, and without a suggestion `tab` inserts a tab. |
| `alt+right` | Accept the suggestion's next word. |
| `ctrl+alt+right` | Accept the rest of the suggestion's line, then its next line each time after. |
| Typing the suggested text | Keep the rest of the suggestion on screen. |
| `tab` in normal mode | Apply the fix on screen. |

Prefer to ask explicitly? Set `automatic = false` under `[assist]`. Normal-mode
fixes still follow `fixes`. Both shortcuts can be remapped with
`suggestion_request` and `suggestion_dismiss`.

If generation takes longer than 150 ms, the assistant icon becomes a spinner.
New lines briefly pick up the theme’s blue accent. You can accept them immediately.
Accepted text fills in with its syntax colours while you keep typing.
Under `[animations]`, set `assist_fade_ms = 0` to skip the preview fade or
`assist_accept_ms = 0` to skip the fill.

At the end of a line, a suggestion can span several lines. They show under the
cursor and push the code below down until you accept or dismiss them. Redox
streams the preview as you type. A label like `… +7 lines` counts generated
lines that don't fit in the active pane. Press `tab` to accept the current
suggestion, including those lines. Inside auto-paired braces, the body can appear once the model
supplies the matching closing brace.
After a function or `if` header, Redox tries to finish the whole block.
`:assist multiline off` keeps suggestions to one line.
In automatic mode the completion popup previews code beyond the selected
completion with what the model would write next, and changes as you move
through the list. Accepting the completion shows the rest as a suggestion.
`ctrl+e` closes the popup.

On leaving insert mode, Redox looks over the line you edited, and after
`Enter` in the diagnostics list, the line you jumped to. If it finds a spacing
slip, a typo, a line too long for the file or a fix for the diagnostic, the
fixed lines show under the old ones with the changes in red and green; `tab`
applies the fix.
The status bar shows an icon while suggestions are on. It is dim while the model
loads and takes the error colour if the server failed. Repeating an edit with `.` or a macro inserts the
text you accepted without asking the model again.

## Editing and motion

Mouse support is enabled by default; set `mouse = false` to disable it. It
supports vertical and horizontal scrolling, click-to-position, and drag
selection into visual mode. Popups support scrolling, entry selection,
double-click opening, and outside-click dismissal. Set
`mouse_scroll_step_vertical` and `mouse_scroll_step_horizontal` to choose the
number of rows and columns per wheel event in buffers and scrollable popups.
Both default to `3` and accept integers from `1` to `65535`; use `1` for
finer scrolling. Apply changes with `:config
reload`. The `mouse_invert_vertical` and `mouse_invert_horizontal` settings
reverse each axis independently.

| Keys | Behaviour |
| ---- | --------- |
| `h` / `j` / `k` / `l` | Move left / down / up / right. |
| Arrow keys | Basic directional motion. |
| `w` / `b` / `e` | Move by word starts and word ends. |
| `W` / `B` / `E` | Move by whitespace-separated WORD starts and ends; punctuation stays within the WORD. |
| `ge` / `gE` | Move backward to a word/WORD's end. Supports counts and operators. |
| `{` / `}` | Move backward/forward by paragraph, using empty or whitespace-only lines as separators. Supports counts and operators. |
| `m[a-z]` | Set a buffer-local mark at the cursor. |
| `'[a-z]` / `` `[a-z] `` | Jump to the marked line's first non-whitespace character / exact position. Supports visual selections and operators. |
| `0` / `_` / `$` | Move to line start, first non-whitespace, or line end. |
| `gg` / `G` | Jump to the start or end of the file. |
| `<number>gg` / `<number>G` | Jump to that line's first non-blank character. |
| `%` | Jump to the matching delimiter under or near the cursor. |
| `f` / `t` / `F` / `T` | Find/till a character forward or backward on the current line. |
| `;` / `,` | Repeat the last character search in the same/opposite direction. Supports counts and operators. |
| `i` / `I` | Insert before the cursor / at first non-whitespace. |
| `a` / `A` | Insert after the cursor / at line end. |
| `o` / `O` | Open a line below / above. |
| `J` | Join the line below onto the current line. |
| `x` | Delete the character under the cursor without touching the private register. |
| `r` | Replace the character under the cursor. |
| `dd` / `cc` / `yy` | Delete, change, or yank the current line. |
| `>>` / `<<` | Indent/outdent the current line by one level. A count shifts that many lines. |
| `>{motion}` / `<{motion}` | Indent/outdent every line the motion or text object covers, e.g. `>ip`, `>j`, `<'a`. Empty lines are left alone. |
| `D` | Delete from the cursor to the end of the line. |
| `p` / `P` | Paste after/before from the private register. |
| `<space>p` | Paste from the system clipboard. |
| `u` / `ctrl+r` | Undo / redo. |
| `ZZ` | Write the current buffer if modified, then quit when all buffers are clean. Failed writes keep the editor open. |
| `gcc` | Toggle a comment on the current line. |
| `.` | Repeat the last edit at the cursor. A count replaces the edit's previous count. |
| `ctrl+d` / `ctrl+u` | Move down/up by half a window and centre the cursor. |
| `zz` | Centre the cursor line in the viewport. |
| `~` | Toggle character case, or the whole visual selection. |
| `gu{motion}` / `gU{motion}` | Lowercase/uppercase the text a motion or text object covers, e.g. `gUiw`, `gu$`. |
| `guu` / `gUU` | Lowercase/uppercase the current line (`gugu` / `gUgU` also work). A count changes that many lines. |
| `gv` | Reselect the previous visual selection. The saved selection follows later edits. |
| `alt+a` / `alt+x` | Increment / decrement the number under or after the cursor. Counts, negatives, leading zeros, hex (`0x`) and binary (`0b`) work. `ctrl+a` also increments; `ctrl+x` stays on closing splits. |

Marks follow edits and undo within the open buffer. Mark letters share the leftmost
gutter column with git symbols and take precedence on marked lines. When several
marks share a line, the alphabetically first is shown. Marks are kept for the
current session and are cleared when a buffer is reloaded or closed, or with
`:delmarks`.

## Splits

| Keys | Behaviour |
| ---- | --------- |
| `ctrl+-` | Split the active pane horizontally. |
| <code>ctrl+\</code> | Split the active pane vertically. |
| `ctrl+h` / `ctrl+j` / `ctrl+k` / `ctrl+l` | Focus the split to the left / down / up / right. |
| `ctrl+left` / `ctrl+right` | Shrink / grow the current pane's width by one column. |
| `ctrl+down` / `ctrl+up` | Shrink / grow the current pane's height by one row. |
| `ctrl+x` | Close the active split. |
| `ctrl+z` | Toggle zoom for the active pane. While zoomed, `ctrl+h/j/k/l` switches to the neighbouring pane using the original layout. |

Inactive editor panes show their filename centred in a muted strip along the top.
With mouse input enabled, drag a split line to resize its neighbouring panes.
Resizing stops at minimum pane sizes; fixed interface panes keep their sizes.
Layout changes preserve cursor positions and buffer scroll offsets. If a cursor
is clipped by a smaller pane, the next editing motion brings it back into view.

## Integrated terminal

Press <code>ctrl+`</code> to toggle a terminal pane across the bottom third of
the editor. In zen mode, it follows the editor's centred width and keeps the
dark side margins. `ctrl+space` works as an alias for terminals that encode both
shortcuts identically. `:terminal` or `:term` also toggles the pane.

The terminal starts in the directory where Redox was launched. Hiding the pane
keeps its process, current directory, command history and output alive. The
editor's statusline separates the panes. Use `ctrl+j` to move down through
editor splits into the terminal, and `ctrl+k` to return to the last active
editor pane. Clicking either pane also moves focus. Unfocused panes dim,
including the terminal. Resize the terminal with `ctrl+up` / `ctrl+down`, or
drag the statusline separator with mouse input enabled. The chosen height is
kept when the pane is hidden and reopened. While the terminal has focus, other
keys go to it, including Tab, arrow keys, Escape, Ctrl+C and Ctrl+D. Scroll with
the mouse wheel or Shift+PageUp/PageDown. The pane keeps up to 5,000 lines of
scrollback.

Redox runs the program named by `$SHELL`, falling back to `/bin/sh`, in
interactive mode. Its startup files, aliases, prompt and history settings apply.
The terminal inherits the editor's environment and PATH. Terminal input is
excluded from editor macros and event logs. After `exit`, hide and reopen the
pane to start a fresh terminal. Closing Redox terminates the terminal and its
foreground job.

## Repeating edits and macros

`.` repeats the last edit, including its inserted text or visual selection
dimensions. Moving, searching, yanking, and undoing leave that edit available to
repeat.

| Keys | Behaviour |
| ---- | --------- |
| `Qa` ... `Q` | Record a macro into register `a`, then stop. |
| `QA` ... `Q` | Append to the macro in register `a`. |
| `@a` / `3@a` | Play macro `a` once / three times. |
| `Q3` ... `Q` / `@3` | Record / play numeric register `3`. |
| `Q!` ... `Q` / `@!` | Record / play punctuation register `!`. |
| `@@` | Play the last-used macro again. |

Registers accept letters, digits, punctuation, Space, Tab, Enter, Backspace,
arrow keys, and supported Ctrl/Alt combinations. Function keys are excluded.
Escape cancels register selection, and `@` is reserved for `@@`. Uppercase
letters append to their lowercase register. Counts go before `@`: `3@a` plays
register `a` three times, while `@3` plays register `3`.

A persistent toast shows the recording register. Stopping displays the recorded
key sequence. Lowercase `q` is unused; `Q` is ordinary text in insert mode.
Macros last for the current editor session and replay recorded actions,
including captured clipboard text. `:macros` lists saved registers and their
sequences in a toast, like `:ls`. Playback groups the entire invocation into one
undo step per buffer, including every repetition, nested macro call, and any
undo/redo commands in the macro. Recursive or excessively long playback stops at
a limit.

## Visual modes

| Keys | Behaviour |
| ---- | --------- |
| `v` / `V` / `ctrl+v` | Enter visual, visual line, or visual block mode. |
| `y` / `d` / `c` | Yank, delete, or change the active selection. |
| `x` | Delete the selection without copying to the private register. |
| `r` | Replace the active selection. |
| `<space>y` | Yank the selection to the system clipboard. |
| `tab` / `shift+tab` | Indent / outdent the selection. |
| `u` / `U` | Lowercase / uppercase the selection. |
| `o` | Move the cursor to the other end of the selection. |
| `gv` | Swap the current selection with the previous one. |
| `gn` / `gN` | Extend the selection to the end of the next match / start of the previous match. |
| `alt+a` / `alt+x` | Increment / decrement the selected numbers. A column of equal numbers becomes a sequence, so `1 1 1` lines become `1 2 3`, and `[0, 0, 0]` becomes `[0, 1, 2]`. Other numbers change by one step (or the count). |
| `g alt+a` / `g alt+x` | Vim's progressive increment: the nth number in each column changes by n steps. |
| `J` / `K` | Move selected lines down/up. |
| `gc` | Toggle comments on the selected lines using the file type's comment syntax. |
| `<leader>[` / `<leader>]` | Wrap the selection in `[...]`. |
| `<leader>{` / `<leader>}` | Wrap the selection in `{...}`. |
| `<leader>(` / `<leader>)` | Wrap the selection in `(...)`. |
| `<leader><` / `<leader>>` | Wrap the selection in `<...>`. |
| `<leader>"` / `<leader>'` / <code>&lt;leader&gt;`</code> | Wrap the selection in double quotes, single quotes, or backticks. |

The leader defaults to `Space`. Wrapping returns to normal mode and can be
undone in one step. Visual line mode wraps the selected lines together, before
the final newline. Visual block mode wraps each selected row separately,
skipping rows with no selected text.

Selection increments group numbers into columns: the first number on each
selected line forms one column, the second number another, and so on. A
single-line selection treats all of its numbers as one column. Digits inside
identifiers (`v1`) and after a decimal point are left alone. On macOS, the
terminal must send Option as Alt (Meta) for the `alt` bindings to arrive.

## Search and text objects

`/` opens a compact search popup in the top-right corner. Matches highlight as
you type, with the current result and total count shown in the title. `Down` /
`Up` or `ctrl+n` / `ctrl+p` cycle through results and centre the active match
where the file position allows. `Enter` keeps the result; `Escape` / `ctrl+c`
restore the previous cursor, viewport, and search.

The active result uses a distinct highlight while the popup is open. Searches
accept regular expressions, such as `\bword\b`, `name\d+`, `^fn`, or `(?i)text`
for case-insensitive matches. Escape punctuation to match it literally, for
example `\.`. Anchors apply per line; `\n` and `(?s)` allow matches across
lines. Invalid expressions show an error in the popup. Look-around and
backreferences are unsupported. Character searches with `f` / `t` remain
literal.

| Keys | Behaviour |
| ---- | --------- |
| `/` | Search in the current buffer. |
| `ctrl+n` / `ctrl+p` | Repeat the cached search forward/backward. |
| `gn` / `gN` | Select the match under the cursor, or the next/previous one, wrapping around the buffer. |
| `cgn` / `dgn` / `gUgn` | Apply an operator to that match. `.` repeats it on the next match, so `cgn` + `.` replaces matches one at a time. |
| `d$`, `c$`, `y$` | Apply an operator through a motion. |
| `de`, `ce`, `ye` | Delete, change, or yank through the word's final character. |
| `dj`, `yj`, `dk`, `yk` | Delete or yank whole lines, including the current and destination lines. |
| `cw` | Change through the current word's end, preserving following whitespace. On whitespace, change up to the next word. |
| `cW` | Change through the current WORD's end, preserving following whitespace. On whitespace, change up to the next WORD. |
| `daw`, `ci"`, `yi(` | Apply operators to text objects. |

Notes:

- Count prefixes are supported for motions and many operators, for example `3w`,
  `5j`, `2G`, and `2ci]`.
- Text objects include words, big words, paragraphs, parentheses, brackets,
  braces, single quotes, double quotes, and backticks.
- Compound motions are functional, such as `dap`, `ci"`, `d$`, `dt,`, and `ygg`.
- Redox is intentionally opinionated, so keybindings may still move around as
  the editor settles.

## Updates

Redox checks GitHub's latest stable release in the background on startup and
shows a toast when a newer version is available. Successful checks are cached
for 24 hours under the Redox state directory. **Note**: Checks require `curl`;
missing `curl`, offline connections, and other startup check failures stay
quiet.

Run `:check-update` to check immediately, bypassing the cache, and see the
result or any connection error. Set `check_updates = false` in your
configuration to disable automatic checks (manual checks remain available).

For Homebrew installs, run `brew update && brew upgrade redox`. For Cargo
installs, run `cargo install redox-editor --locked` in your terminal to install
the newest published crate. For release binaries, download the matching archive
from [GitHub releases](https://github.com/JackDerksen/redox/releases/latest) and
replace your installed `redox` binary after closing the editor. GitHub releases
may appear before the corresponding crate is published. Redox only notifies you;
it does not download or install updates itself.

## Configuration, state, and logs

Use `:config` to open your configuration and `:config reload` to apply changes.
See the [configuration reference](CONFIGURATION.md) for file locations, themes,
keybindings, mouse settings, and other options, or start with
[`config.example.toml`](config.example.toml).

Editor-managed data, including undo history, sessions, and language-tool
metadata, lives under `$XDG_STATE_HOME/redox/` (or `~/.local/state/redox/`).
Existing legacy state is migrated automatically. See
[managed state](CONFIGURATION.md#managed-state) for the directory layout.

Optional logging is disabled by default and stays on your machine. Enable
`[logging] enabled = true` in your config, then run `:log "What happened"` to
preserve a report. Redox never sends logs anywhere. See
[optional logging](CONFIGURATION.md#optional-logging) for recorded events,
exclusions, storage, and retention limits.
