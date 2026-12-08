# frn

*`frn` stands for **file right now** — and is also short for **fern**, nature's branching analogue to a file tree.*

`frn` is a sub-megabyte Linux terminal file manager, TUI file browser, previewer, editor, and sandboxed git UI (`995 KB` stripped, `< 1 MB`), built with stable Rust and 2 crates (`libc`, `unicode-segmentation`). It is designed for untrusted directories and repositories: git runs inside Linux namespaces + Landlock, and file writes stay contained inside the opened folder.

<p align="center">
  <img src="docs/assets/screenshot.png" alt="frn browsing src/ and previewing Cargo.toml" width="640">
</p>

## Why frn

- **Security-first for untrusted workspaces:** built to defend against hostile repos, crafted filenames, symlink races, and terminal/paste escape injection ([Security](#security)).
- **Sub-MB footprint & measured speed:** `995 KB` stripped binary (`997 KB` GNU `ld`), no config file needed, zero LLVM tuning flags. `1.7 ms` first frame on an 18-file folder, `0.15 ms` first-frame filter / `2–3 ms` full pass at `100,000` rows, `22.7 MB` RSS at `100,000` rows, `0` idle wakeups/sec, plus debounced git and content-only `inotify` for background/agent save storms.
- **One binary, one keymap:** browse, filter, search text across a folder, preview, edit, diff, log, stage hunks, commit, and push in one tool (replacing most daily `yazi` + `micro` + `lazygit` switching), tracking live Omarchy ANSI-16 themes.

### Built for Omarchy Quattro & agentic workflows

- **Terminal companion to Omarchy's GUI apps:** complements `Folio` and `Plain` as a fast terminal workspace following live Omarchy ANSI-16 themes with no config file needed.
- **Built for coding-agent churn:** stays responsive through rapid background file edits without burning CPU when idle.
- **Built for untrusted checkouts:** inspect, diff, and edit unfamiliar repos directly from the terminal with sandboxed git and contained writes.

### `frn` vs `frn0`

Need an even smaller static binary for popups, SSH boxes, containers, or rescue shells? Meet **[`frn0`](https://github.com/Quigleybits/frn0)**, the ultra-minimal `no_std` companion:

| | `frn` (this repo) | [`frn0`](https://github.com/Quigleybits/frn0) |
|---|---|---|
| Binary size | `995 KB` (`< 1 MB`, pure stable Rust) | `< 100 KB` (static PIE, `no_std` Rust) |
| Dependencies | `2` crates (`libc`, `unicode-segmentation`) | `0` crates, `0` `libc` |
| Cold start | `~1.7 ms` | `~0.3 ms` |
| Best for | Full workstation TUI — syntax coloring, sandboxed git UI, full editor (undo/find/wrap), `inotify` watch | Instant minimalist browser & quick editor for popups, SSH, containers, and rescue shells |

## Install

**Pre-built Linux binary (GitHub Releases):**

```sh
ver=0.1.2
base="https://github.com/Quigleybits/frn/releases/download/v$ver"
tgz="frn-v$ver-x86_64-linux-gnu.tar.gz"
curl -fsSLO "$base/$tgz"
curl -fsSLO "$base/SHA256SUMS"
grep -F "  $tgz" SHA256SUMS | sha256sum -c - &&
  tar -xzf "$tgz" &&
  install -Dm755 "${tgz%.tar.gz}/frn" ~/.local/bin/frn
```

**Cargo (`crates.io`):**

```sh
FRN_SLIM=1 RUSTFLAGS="-C link-arg=-Wl,-z,pack-relative-relocs" \
  cargo install frn --locked
```

Plain `cargo install frn --locked` also works and produces a `1.19 MB` binary.

If you previously installed `frn` as a local Arch package (`pacman -Qm frn`), remove it with `sudo pacman -R frn` and install the pre-built GitHub Release binary above instead.

### Requirements

- **Browse, preview, edit & Trash:** Linux `5.8+` (`x86_64`).
- **Git status, diff & log:** Linux `6.2+` (Landlock ABI 3).
- **Git stage, commit & push:** Linux `7.1+` (Landlock ABI 9).
- **Git sandbox prerequisites:** unprivileged user namespaces, a non-root user, and `/usr/bin/git`.
- **Pre-built binaries:** `glibc 2.36+`.

## Quick start

```sh
frn                  # browse the current directory
frn src/main.rs:42   # open a file at line 42
```

Press `F1` (or `Alt-H`) anywhere for the key overlay, and `Ctrl-Q` to quit.

## Features

- **Project-wide text search:** `Ctrl-Shift-F` or `Alt-/` (Ghostty 1.3+ Linux/GTK intercepts `Ctrl-Shift-F` by default for its own search and legacy terminals collapse it to `Ctrl-F`, so use `Alt-/` there in terminals that forward Escape-prefixed Alt or Kitty CSI u, such as Xterm with `metaSendsEscape`) streams case-insensitive ASCII matches across the opened folder off-thread with a single reusable `64 KB` buffer, strict root-relative `openat2` (`RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_XDEV`) + `O_PATH`/`S_ISREG` containment, binary/`.git`/`>16 MB` skipping, sanitized previews, instant `Esc` cancellation, and strict contained `Enter` jump to `file:line`.
- **Live preview & raster headers:** reads at most `64 KB` as you move; displays format and size for `PNG`, `JPEG`, `GIF`, `WebP`, and `AVIF`, plus pixel dimensions for `PNG`, `JPEG`, `GIF`, and `WebP`, with zero image crates (`Enter` opens externally via `xdg-open`).
- **Editor, syntax & reload:** UTF-8 files up to `16 MB` / `1,048,576` lines, exact line-ending/final-newline preservation, auto-indent, word/grapheme wrap, built-in syntax coloring (Rust, Python, Markdown, JSON, TOML, shell; plain text above `64 KB/line`), lasting red `not saved` indicator, `D` disk reload or `<name>.frn-conflict-<n>` on save conflict, and `inotify` live reload including unfocused `F8` follow.
- **Git UI:** off-thread marks (`M`/`S`/`U`/`!`/`↑`) rolled up onto closed folders, `Alt-G` changed-only view, `Alt-D` inline diff + hunk/file staging, `Alt-L` commit log (`1,000` commits), `Alt-C` commit one file, one folder, or the whole root, `F6` hunk jumps, and opt-in allowlisted `Alt-P` push via `~/.config/frn/push.gitconfig`.
- **Terminal & mouse:** native `libc` raw mode, DEC 2026 sync output, OSC 0 window titles, OSC 7 cwd, Wayland `wl-copy`/`wl-paste` + OSC 52 fallback; click/double-click tree, drag/double-click auto-copy in editor, wheel scroll, draggable divider, and clickable path row.
- **Omarchy & platform:** live ANSI-16 theme tracking plus `--theme mocha`, `NO_COLOR`/`--theme mono`, `EDITOR=frn` (`file:line[:col]`), `--write-cwd` helper, and [contrib/frn.desktop](contrib/frn.desktop) on Linux `x86_64`.

## How frn compares

| Feature | frn | yazi / lf | micro / nvim | lazygit / gitui |
|---|---|---|---|---|
| Installed size (Arch) | **1.0 MB** | 36 / 5.9 MB | 14 / 32 MB | 21 / 8.5 MB |
| 3rd-party deps | **2 crates** | 100s / <15 | dozens / C+Lua | dozens / 100s |
| Recursive filter | ![✓][y] 0.15 ms (1st frame) | ![✓][y] | ![~][p] | ![~][p] |
| Sandboxed git | ![✓][y] | — | — | ![✕][n] |
| Trash, never delete | ![✓][y] | ![~][p] | — | — |
| Paste / ANSI guard | ![✓][y] | ![~][p] | ![~][p] | ![~][p] |
| Live preview | ![✓][y] | ![✓][y] | ![~][p] | ![~][p] |
| Images / tabs | ![✕][n] | ![✓][y] | ![~][p] | ![✕][n] |
| Built-in editor | ![✓][y] | ![✕][n] | ![✓][y] | ![✕][n] |
| LSP / multi-cursor | ![✕][n] | ![✕][n] | ![✓][y] | ![✕][n] |
| Diff / log / commit | ![✓][y] | ![✕][n] | ![~][p] | ![✓][y] |
| Rebase / branches | ![✕][n] | ![✕][n] | ![~][p] | ![✓][y] |
| Cross-platform | Linux only | ![✓][y] | ![✓][y] | ![✓][y] |

[y]: docs/assets/tick.svg
[n]: docs/assets/cross.svg
[p]: docs/assets/partial.svg

![✓][y] Built-in · ![~][p] Partial / via plugin · ![✕][n] Not included

**Right tool for the job:** Pick `frn` when you want one sub-megabyte Linux tool with no config file needed that stays fast under heavy tree churn and is built to inspect untrusted repos across browsing, edits, diffs, commits, and pushes. Reach for `neovim`/`helix` for LSP refactoring, `lazygit` for rebases/stashes/branch juggling, or `yazi` for inline image grids, tabs, and archive plugins.

## Security

Every threat boundary is documented in [docs/security.md](docs/security.md):

- **Sandboxed git:** runs only `/usr/bin/git` inside Linux user, mount, network, and IPC namespaces with a detached session hiding `/dev/pts`, read-only `noexec`/`nosuid` mounts for read queries, `protocol.allow=never`, `PR_SET_NO_NEW_PRIVS`, Landlock (`ABI 3` read / `ABI 9` write), `core.fsmonitor` and repo filters disabled, and never as root.
- **Hardened launcher ([src/spawn.rs](src/spawn.rs)):** replaces all production `std::process::Command` calls with async-signal-safe `fork`/`execve`, parent-side `PATH` lookup (skipping empty entries against CWD hijacking), and `CLOSE_RANGE_CLOEXEC >= 3` (with a `/proc/self/fd` fallback) so ambient descriptors never leak into child helpers.
- **Folder containment & safe writes:** pins the opened folder by descriptor (`openat2` with `RESOLVE_BENEATH` and `RESOLVE_NO_SYMLINKS`) so previews, opens, saves, and external launches cannot escape via symlinks or mount spoofs; writes atomically via `renameat2` preserving mode, ownership, xattrs, and ACLs; moves removed files to freedesktop Trash (`RENAME_NOREPLACE`, `0700`/`0600` metadata, never permanent delete).
- **Terminal & input defense:** strips C0/C1 controls, bidi overrides, and invisible characters before drawing, enforces a 60 ms bracketed-paste taint window against forged key/mouse input, and caps OSC 52 clipboard payloads at `75 KB`.

## Build from source

Requires stable Rust (edition 2024; tested on 1.100.1) on Linux `x86_64`.

### Slim Cargo build

```sh
# Standard release build
cargo build --release --locked

# Slim stable build (~995 KB rust-lld, ~997 KB GNU ld, no builder paths)
FRN_SLIM=1 RUSTFLAGS="\
  --remap-path-prefix=$PWD=/src \
  --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo \
  --remap-path-prefix=$HOME=/build \
  -C link-arg=-Wl,--gc-sections \
  -C link-arg=-Wl,-z,pack-relative-relocs" \
  cargo build --release --locked
strip --strip-all -R .comment target/release/frn

# Run from checkout
target/release/frn [PATH | FILE[:LINE[:COL]]]
```

[.cargo/config.toml](.cargo/config.toml) enables `--gc-sections` and `-z pack-relative-relocs` on `x86_64-unknown-linux-gnu` (LLD or GNU `ld` 2.38+, glibc 2.36+). `FRN_SLIM=1` discards `.eh_frame`/`.gcc_except_table` via [contrib/no-unwind.ld](contrib/no-unwind.ld) in release builds while keeping `cargo test` unwinding intact.

### Shell, push & Omarchy notes

- **Shell `cd`-on-exit (`bash` and `zsh`):** source [contrib/frn-cd.sh](contrib/frn-cd.sh) (included in the release tarball) to run `f [PATH]` and `cd` to the last tree root on clean `Ctrl-Q` exit.
- **Allowlisted `Alt-P` push:** opt in per remote URL in `~/.config/frn/push.gitconfig` (accepts `https://` URLs with no username or `ssh://` URLs; `git@host:owner/repo.git` SCP syntax is rejected):

```ini
[frn]
  directPushUrl = ssh://git@github.com/owner/repo.git
```

- **Omarchy integration:** when installed with [contrib/frn.desktop](contrib/frn.desktop) (included in the release tarball), the Omarchy launcher (`SUPER+SPACE`) starts `frn` via `omarchy-launch-tui` (`org.omarchy.frn`). `EDITOR=frn` works in shells and git. Do not choose `frn` under `Setup > Defaults > Editor`: `omarchy-launch-editor` only opens its built-in list of terminal editors in a terminal.

## Keys

### Anywhere

| Key | Action |
|---|---|
| `F1` / `Alt-H` | Toggle help (works from tree, editor, bars, Find) |
| `Ctrl-Q` / `Ctrl-S` | Quit (prompts if dirty) / Save open file |
| `Ctrl-L` | Edit path bar |
| `Ctrl-Left` / `Ctrl-Right` | Focus tree (repeat to reveal open file) / Focus editor |
| `Ctrl-F` / `Ctrl-G` / `Ctrl-O` | Find in file / Go to `line[:col]` / Jump to previous file |
| `Ctrl-Shift-F` / `Alt-/` | Search text across the opened folder (case-insensitive ASCII; use `Alt-/` in Ghostty 1.3+ or legacy terminals; `Enter` opens, `Esc` closes) |
| `Alt-O` / `F4` (`Alt-K`) | Open externally (`xdg-open`) / Copy `path[:line[-end]]` |
| `F7` (`Alt-N`) / `F8` (`Alt-F`) | Next changed file / Toggle live follow mode |
| `Alt-G` / `Alt-D` / `Alt-L` | Changed-only view / Diff (`Tab`, `s`/`u`, `S`/`U`) / Commit log |
| `Alt-C` / `Alt-S` / `Alt-U` | Commit scope (`Tab` staged-only) / Stage / Unstage |
| `Alt-P` | Push `HEAD` to allowlisted remote (`Enter` connect, `Enter` push) |

### Tree

| Key | Action |
|---|---|
| `Up`/`Down`, `PgUp`/`PgDn`, `Home`/`End` | Move selection & live preview (`Up` at top selects root) |
| `Right` / `Shift-Right` / `Left` | Open folder or rename file / Rename / Close folder or jump to parent |
| `Alt-Up` / `Enter` | Move tree root up / Toggle folder, open media, or edit file |
| `Ctrl-N` / `F2` (`Alt-R`) / `Delete` | New file or `dir/` / Rename / Move to Trash |
| `Ctrl-C` / Letters, `*`, `/`, `Backspace`, `Esc` | Copy full path / Recursive search filter (`*` glob, `/` path), edit, or clear |

### Edit pane, prompts & path bar

| Key | Action |
|---|---|
| Arrows, `Home`/`End`, `PgUp`/`PgDn`, `Ctrl-Home`/`End` | Move cursor by grapheme cluster / jump to file bounds |
| `Alt-Left`/`Right`, `Ctrl`/`Alt-Backspace`, `Ctrl-W`, `Ctrl`/`Alt-Del` | Move or delete by word (also in input bars) |
| `Shift`+move / `Ctrl-A` / `Esc` | Extend selection / Select all / Clear selection |
| `Ctrl-C`/`X`/`V` / `Ctrl-Z` / `Ctrl-Y` (`Ctrl-Shift-Z`) | Copy, cut, paste / Undo / Redo |
| `F6` (`Alt-.`) / `Shift-F6` (`Alt-,`) | Next / previous change hunk against `HEAD` |
| `Enter` / `Tab` | Newline keeping indent / 4 spaces (or tab in tab-indented files) |
| Prompts (`S`/`D`/`Esc`, `Enter`/`Esc`) | Save, discard/reload, or cancel; confirm/cancel Trash |
| Path bar (`Tab`, `Right`, `Down`, `Enter`, `Esc`) | Complete/cycle folders, accept hint, drop to tree, jump `file:line[:col]` |

## License & security reporting

Released under the [MIT License](LICENSE). `frn` has not yet undergone an independent third-party security audit. Report bugs on [GitHub Issues](https://github.com/Quigleybits/frn/issues) or submit security findings privately via [GitHub security advisories](https://github.com/Quigleybits/frn/security/advisories/new).

Machine-readable tool summary for AI agents: [llms.txt](llms.txt).
