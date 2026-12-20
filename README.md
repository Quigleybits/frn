# <img src="contrib/frn.svg" alt="frn logo" width="40" height="40" align="absmiddle"> frn

*`frn` stands for **file right now**. The branching frond in the logo echoes the file tree.*

`frn` is a sub-megabyte Linux terminal file manager, TUI file browser, previewer, editor, and sandboxed git UI (under 1 MB stripped), built with stable Rust and 2 crates (`libc`, `unicode-segmentation`). It is designed for untrusted directories and repositories: local git operations (`status`, `diff`, `log`, `stage`, `commit`) run inside Linux namespaces + Landlock (the two opt-in confirmed allowlisted push network steps run outside that sandbox), and file operations enforce descriptor-relative folder containment (`openat2`) with explicit confirmation required to save through an out-of-tree symlink.

<p align="center">
  <img src="docs/assets/screenshot.png" alt="frn browsing src/ and previewing Cargo.toml" width="640">
</p>

## Why frn

- **Security-first for untrusted workspaces:** built to defend against hostile repos, crafted filenames, symlink races, and terminal/paste escape injection ([Security](#security)).
- **Sub-MB footprint & measured speed:** `~990 KB` stripped (`< 1 MB` with `rust-lld` or GNU `ld`), with no user config file or LLVM tuning flags needed. Standalone warm-cache first frame in `1.4 ms` on an 18-file folder, `~0.11 ms` navigation and `19.6 MiB` (`20,052 KiB`) RSS at `100,000` rows, and `0` idle wakeups/sec when unfocused with follow mode off. Debounced git and content-only `inotify` handle frequent background saves.
- **One binary, one keymap:** browse, filter, search text across a folder, preview, edit, diff, log, stage hunks, and commit in one tool (replacing most daily `yazi` + `micro` + `lazygit` switching), tracking live Omarchy ANSI-16 themes.

### Built for Omarchy 4 & agentic workflows

- **Plain and Folio for the terminal pane:** a file tree, a CUA editor, and sandboxed git review inside `tmux` and other multiplexer panes, where Omarchy's GUI apps cannot open. It follows live Omarchy ANSI-16 themes with no config file needed.
- **Built for coding-agent churn:** stays responsive through rapid background file edits without burning CPU when idle.
- **Built for untrusted checkouts:** inspect, diff, and edit unfamiliar repos directly from the terminal with sandboxed local git and descriptor-contained file checks (explicit confirmation for outside-symlink saves).

### `frn` vs `frn0`

Need an even smaller static binary for popups, SSH boxes, containers, or rescue shells? Meet **[`frn0`](https://github.com/Quigleybits/frn0)**, the ultra-minimal `no_std` companion:

| | `frn` (this repo) | [`frn0`](https://github.com/Quigleybits/frn0) |
|---|---|---|
| Binary size | `~990 KB` (`< 1 MB`, pure stable Rust) | `~96 KB` (`< 100 KB`, static PIE, `no_std` Rust) |
| Dependencies | `2` crates (`libc`, `unicode-segmentation`) | `0` crates, `0` `libc` |
| First frame (standalone) | `~1.4 ms` | `~0.3 ms` |

**Which one should you use?** Both take their colors from your terminal's ANSI-16 palette (so they follow Omarchy theme changes live), share the same core keybindings, and install side by side.

| Use case | `frn` | `frn0` |
|---|---|---|
| Daily workstation and coding-agent repos | **Pick this.** `inotify` live reload with `F8` follow, project-wide text search, syntax coloring, and a sandboxed git UI | Browse, filter, preview, and quick edits only |
| SSH boxes, containers, rescue shells, minimal Linux | Pre-built binary needs `glibc 2.36+`; the git UI needs a non-root user and user namespaces | **Pick this.** One `< 100 KB` static file with no `libc`, no loader, and no shared libraries: copy it over and run it |
| Popups, scratchpads, `GIT_EDITOR` | Full editor: undo/redo, find, word wrap | **Pick this.** Starts in `~0.3 ms`; edits UTF-8 files up to `1 MiB`, without undo |
| Untrusted repos and folders | **Pick this for repos.** local git (`status`, `diff`, `log`, `stage`, `commit`) runs inside Linux namespaces and Landlock; opt-in allowlisted push network steps run outside | The same `openat2` folder containment and Landlock-confined writes, with no git and zero crates |
| Large files and folders | **Pick this.** `16 MB` files; folders up to `100,000` entries | `1 MiB` files, `64 KiB` previews, `16,384` tree entries |

Kernel notes: `frn0` needs Linux `5.19+` (Landlock ABI 2) to save, create, rename, or Trash, and saves need a filesystem with `O_TMPFILE` and `RENAME_EXCHANGE` (ext4, btrfs, xfs, tmpfs; not FAT or NFS). Without them it still browses and previews. `frn` git status, diff, and log need Linux `6.2+`; stage, commit, and push need Linux `7.1+`.

## Install

**`mise` (Omarchy / Linux — 1 line, pre-built binary):**

```sh
mise use -g github:Quigleybits/frn
```

Omarchy’s bundled `mise` automatically checks the Linux `x86_64` tarball against the GitHub Releases API’s SHA-256 digest and installs just `frn` in seconds without Cargo, the Arch User Repository, or `sudo`.
Use the tarball below to check `SHA256SUMS` yourself or extract `frn.desktop`, `frn.svg`, and `frn-cd.sh` alongside the binary.

**Pre-built Linux binary (GitHub Releases):**

```sh
ver=0.1.7
base="https://github.com/Quigleybits/frn/releases/download/v$ver"
tgz="frn-v$ver-x86_64-linux-gnu.tar.gz"
curl -fsSLO "$base/$tgz"
curl -fsSLO "$base/SHA256SUMS"
grep -F "  $tgz" SHA256SUMS | sha256sum -c - &&
  tar -xzf "$tgz" &&
  install -Dm755 "${tgz%.tar.gz}/frn" ~/.local/bin/frn
```

**Herdr plugin (Linux `x86_64`):**

```sh
herdr plugin install Quigleybits/frn
```

Herdr does not auto-bind plugin keys. Add bindings to `~/.config/herdr/config.toml`:

```toml
[[keys.command]]
key = "prefix+f"
type = "plugin_action"
command = "quigleybits.frn.toggle"
description = "frn: toggle split"

[[keys.command]]
key = "prefix+shift+f"
type = "plugin_action"
command = "quigleybits.frn.overlay"
description = "frn: open overlay"
```

Then run `herdr server reload-config` (or use Herdr's reload key). You can also bind `quigleybits.frn.open` for a non-toggling split, or run actions directly via `herdr plugin action invoke quigleybits.frn.toggle` (or `.open` / `.overlay`).

Requires Herdr `0.9.0+`, Linux `x86_64`, `glibc 2.36+`, `git`, `bash 4.3+` (namerefs), `curl`, GNU `tar`, `gzip`, GNU `coreutils`, `util-linux` (`flock`, optional if `python3` is present), and `jq` or `python3` on `PATH`. Directory paths must be valid UTF-8 (a directory name containing literal `U+FFFD` requires live `/proc/<pid>/cwd` byte verification; unverified non-UTF-8 paths are refused). Checks the release tarball against `SHA256SUMS` from the same GitHub Release (no separate signature check), installs `bin/frn` into the plugin root, and adds `frn: toggle split`, `frn: open split`, and `frn: open overlay` actions (`quigleybits.frn.toggle`, `quigleybits.frn.open`, `quigleybits.frn.overlay`). Opening actions resolve the active pane's live directory; `toggle` tracks the most recently recorded plugin split in the current tab (if two splits are opened manually, `toggle` targets the newest one), compares the foreground process's resolved `argv[0]` path plus pane/terminal ID and `plugin pane focus`, and sends `Ctrl-Q` (unsaved editor edits show the Save / Discard / Cancel prompt while unfinished filter or prompt fields can close). If reinstalling or updating changes the plugin binary path while an older split is open, close the older split manually with `Ctrl-Q`.

**Cargo (`crates.io`):**

```sh
FRN_SLIM=1 RUSTFLAGS="-C link-arg=-Wl,-z,pack-relative-relocs" \
  cargo install frn --locked
```

Plain `cargo install frn --locked` also works. A local `cargo build --release --locked` without the slim settings produced a `1.16 MB` binary (`1,162,968 B`).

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

Press `F1` (or `Alt-H`) for the key overlay (confirmation prompts keep their own controls), and `Ctrl-Q` to quit.

## Features

- **Project-wide text search:** `Ctrl-Shift-F` works directly in Foot, Omarchy's default terminal, and in `tmux` with `extended-keys on` (as in Omarchy's `tmux` config), because `frn` asks for xterm `modifyOtherKeys`. Use `Alt-/` in other `tmux` setups, Ghostty 1.3+ Linux/GTK, and legacy terminals, which take `Ctrl-Shift-F` for their own search or collapse it to `Ctrl-F` (`Alt-/` needs a terminal that sends Alt as an Escape prefix or Kitty CSI u, such as Xterm with `metaSendsEscape`). Search streams case-insensitive ASCII matches across the opened folder off-thread with a single reusable `64 KB` buffer, strict root-relative `openat2` (`RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_XDEV`) + `O_PATH`/`S_ISREG` containment, binary/`.git`/`>16 MB` skipping, sanitized previews, instant `Esc` cancellation, and strict contained `Enter` jump to `file:line`.
- **Tree moves:** one folder per row. Use `Ctrl-X` then `Ctrl-V` or drag and drop to move items within the opened folder. Each move uses atomic `renameat2(RENAME_NOREPLACE)` and leaves any existing destination item in place. `Ctrl-Z` in the tree takes back the last move or rename the same way, and `Ctrl-D` duplicates a file in its folder as `<name> copy`.
- **Live preview & file headers:** reads at most `64 KB` as you move; displays format and size for `PNG`, `JPEG`, `GIF`, `WebP`, `AVIF`, `HEIC`/`HEIF`, `BMP`, `TIFF`, `ICO`, and `JPEG XL`, plus pixel dimensions for `PNG`, `JPEG`, `GIF`, `WebP`, and `BMP`, with zero image crates. `Enter` opens images, videos, audio, PDFs, Office/OpenDocument/EPUB/RTF documents, and archives with `xdg-open` (Omaview, Papers, LibreOffice, or Folio on Omarchy 4.6) only when both the extension and the file header match; other files open in the editor. `Alt-O` always uses `xdg-open`.
- **Editor, syntax & reload:** UTF-8 files up to `16 MB` / `1,048,576` lines, exact line-ending/final-newline preservation, auto-indent, word/grapheme wrap, built-in syntax coloring (Rust, Python, Markdown, JSON, TOML, shell; plain text above `64 KB/line`), lasting red `not saved` indicator, `D` disk reload or `<name>.frn-conflict-<n>` on save conflict, and `inotify` live reload including unfocused `F8` follow.
- **Git UI:** off-thread marks (`M`/`S`/`U`/`!`/`↑`) rolled up onto closed folders, `Alt-G` changed-only view, `Alt-D` inline diff + hunk/file staging, `Alt-L` commit log (`1,000` commits), `Alt-C` commit one file, one folder, or the whole root, `F6` hunk jumps, and opt-in allowlisted `Alt-P` push via `~/.config/frn/push.gitconfig`. Staging and commits fail closed on linked worktrees, the reftable backend, sparse checkouts, a split index, `core.ignoreCase`, clean/smudge filters (such as LFS), a detached `HEAD`, or unresolved conflicts; staging also checks `post-index-change` hooks, while commits additionally fail closed on active commit hooks and `commit.gpgSign` ([security model](docs/security.md)).
- **Terminal & mouse:** native `libc` raw mode, DEC 2026 sync output, OSC 0 window titles, OSC 7 cwd, Wayland `wl-copy`/`wl-paste` + OSC 52 fallback; click/double-click tree, drag/double-click auto-copy in editor, wheel scroll, draggable divider, and clickable path row.
- **Non-goals:** one file open at a time (a single buffer), no regex search or replace, no plugins, and no image rendering in the terminal.
- **Omarchy & platform:** live ANSI-16 theme tracking plus `--theme mocha`, `NO_COLOR`/`--theme mono`, `EDITOR=frn` (`file:line[:col]`, `+line[:col] file`, and a new file that the first save creates), `--write-cwd` helper, and [contrib/frn.desktop](contrib/frn.desktop) on Linux `x86_64`.

## How frn compares

| Feature | frn | nnn | yazi / lf | micro / nvim | lazygit / gitui |
|---|---|---|---|---|---|
| Installed size (Arch) | **1.0 MB** | **0.42 MB** | 35.8 / 5.9 MB | 13.7 / 33.6 MB | 22.4 / 8.4 MB |
| 3rd-party deps | **2 crates** | C + ncurses | 100s / <15 | dozens / C+Lua | dozens / 100s |
| Recursive filter | ![✓][y] | ![~][p] | ![✓][y] | ![~][p] | ![~][p] |
| Sandboxed git | ![✓][y] | — | — | — | ![✕][n] |
| Trash, never delete | ![✓][y] | ![~][p] | ![~][p] | — | — |
| Paste / ANSI guard | ![✓][y] | ![~][p] | ![~][p] | ![~][p] | ![~][p] |
| Live preview | ![✓][y] | ![~][p] | ![✓][y] | ![~][p] | ![~][p] |
| Images / tabs | ![✕][n] | ![~][p] | ![✓][y] | ![~][p] | ![✕][n] |
| Built-in editor | ![✓][y] | ![✕][n] | ![✕][n] | ![✓][y] | ![✕][n] |
| LSP / multi-cursor | ![✕][n] | ![✕][n] | ![✕][n] | ![✓][y] | ![✕][n] |
| Diff / log / commit | ![✓][y] | ![✕][n] | ![✕][n] | ![~][p] | ![✓][y] |
| Rebase / branches | ![✕][n] | ![✕][n] | ![✕][n] | ![~][p] | ![✓][y] |
| Cross-platform | Linux only | ![✓][y] | ![✓][y] | ![✓][y] | ![✓][y] |

[y]: docs/assets/tick.svg
[n]: docs/assets/cross.svg
[p]: docs/assets/partial.svg

![✓][y] Built-in · ![~][p] Partial / via plugin · ![✕][n] Not included

Installed sizes are decimal MB from Arch package data (December 2026). `nnn` is smaller than `frn`, but it only browses: it has no built-in editor, git UI, or sandbox.

**Right tool for the job:** Pick `frn` when you want one sub-megabyte Linux tool with no config file needed that stays fast under heavy tree churn and is built to inspect untrusted repos across browsing, edits, diffs, and commits. Reach for `nnn` for the smallest browse-only file manager, `neovim`/`helix` for LSP refactoring, `lazygit` for rebases/stashes/branch juggling, or `yazi` for inline image grids, tabs, and archive plugins.

**Non-goals:** one buffer at a time, no regex or replace, no plugins, and no config file required.

### `frn` and Flea on Omarchy

Flea (`flea --tui`, in `omarchy-pkgs`) is the closest Omarchy tool to `frn`. They do different jobs:

- **Pick Flea** for a native GUI file manager window that also runs in a terminal with `flea --tui`. It is already in `omarchy-pkgs`, offers Default, Vim, Mac, and Windows key sets, follows the Omarchy theme and window transparency, and can set itself as the default file manager.
- **Pick `frn`** for an editor and git review in the terminal pane. Flea is about `70 MB` installed (`66.6 MiB`) and manages files only: it has no built-in editor and no git diff, log, stage, or commit UI. `frn` is `< 1 MB` (`~990 KB`) with `2` crates, runs natively in the terminal (it fits inside `tmux` and other multiplexer panes next to Plain and Folio), and combines a file tree, a CUA editor, and sandboxed git review in one binary with `openat2` and Landlock containment.

## Security

See [the security model](docs/security.md) for details.

- **Sandboxed git:** git queries (`status`/`diff`/`log`/`stage`/`commit`) run only `/usr/bin/git` inside Linux user, mount, network, and IPC namespaces with a detached session hiding `/dev/pts`, read-only `noexec`/`nosuid` mounts for read queries, `protocol.allow=never`, `PR_SET_NO_NEW_PRIVS`, Landlock (`ABI 3` read / `ABI 9` write), `core.fsmonitor` and repo filters disabled, and never as root.
- **Hardened launcher ([src/spawn.rs](src/spawn.rs)):** replaces all production `std::process::Command` calls with async-signal-safe `fork`/`execve`, parent-side `PATH` lookup (skipping empty and relative entries against CWD hijacking), and `CLOSE_RANGE_CLOEXEC >= 3` (with a `/proc/self/fd` fallback) so ambient descriptors never leak into child helpers.
- **Folder containment & safe writes:** pins the opened folder by descriptor (`openat2` with `RESOLVE_BENEATH` and `RESOLVE_NO_SYMLINKS`) and checks containment for previews, opens, saves, and external launches. Saving through an out-of-tree symlink requires explicit confirmation. Saves normally use atomic `renameat2`, preserving permissions and metadata. Delete moves files to freedesktop Trash (`RENAME_NOREPLACE`, `0700`/`0600` metadata).
- **Terminal & input defense:** strips C0/C1 controls, bidi overrides, and invisible characters before drawing, enforces a 60 ms bracketed-paste taint window against forged key/mouse input, and caps OSC 52 clipboard payloads at `75 KB`.

## Build from source

Requires stable Rust (edition 2024; tested on 1.100.1) on Linux `x86_64`.

### Slim Cargo build

```sh
# Standard release build
cargo build --release --locked

# Slim stable build (under 1 MB with rust-lld or GNU ld, no builder paths)
FRN_SLIM=1 RUSTFLAGS="\
  --remap-path-prefix=$HOME=/build \
  --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo \
  --remap-path-prefix=$PWD=. \
  -C link-arg=-Wl,--gc-sections \
  -C link-arg=-Wl,-z,pack-relative-relocs" \
  cargo build --release --locked
strip --strip-all -R .comment target/release/frn

# Run from checkout
target/release/frn [+LINE[:COL]] [PATH | FILE[:LINE[:COL]]]
```

[.cargo/config.toml](.cargo/config.toml) enables `--gc-sections` and `-z pack-relative-relocs` on `x86_64-unknown-linux-gnu` (LLD or GNU `ld` 2.38+, glibc 2.36+). `FRN_SLIM=1` discards `.eh_frame`/`.gcc_except_table` via [contrib/no-unwind.ld](contrib/no-unwind.ld) in release builds while keeping `cargo test` unwinding intact.

**Packaging note.** A downstream package recipe must set `FRN_SLIM=1` and include `-C link-arg=-Wl,--gc-sections -C link-arg=-Wl,-z,pack-relative-relocs` because `RUSTFLAGS` replaces the flags in `.cargo/config.toml`. With these flags and Arch's default `-C force-frame-pointers=yes`, the stripped binary stays under 1 MB with both `rust-lld` and GNU `ld`. A plain `cargo build --frozen --release` followed by `strip` gives `1.16–1.17 MB`.

### Shell, push & Omarchy notes

- **Shell `cd`-on-exit (`bash` and `zsh`):** source [contrib/frn-cd.sh](contrib/frn-cd.sh) (included in the release tarball) to run `f [PATH]` and `cd` to the last tree root on clean `Ctrl-Q` exit.
- **Allowlisted `Alt-P` push:** opt in per remote URL in `~/.config/frn/push.gitconfig` (accepts `https://` URLs with no username or `ssh://` URLs; `git@host:owner/repo.git` SCP syntax is rejected):

```ini
[frn]
  directPushUrl = ssh://git@github.com/owner/repo.git
```

- **Your own keys (optional):** `frn` needs no config. To change keys, write rules to `~/.config/frn/keys` (or `$XDG_CONFIG_HOME/frn/keys`), one `action = key[, key]` per line, or `action = none` to take an action's keys away. A rule replaces the built-in shortcuts for its action. `Ctrl-Q` stays bound to quit, and help lists your keys first. Edit the file directly, or point your coding agent at this README or [`llms.txt`](llms.txt) and ask it to write the file for you. This example gives the editor the `Ctrl-Left`/`Right` word motion of most editors and moves the pane focus to `Alt-T`/`E`:

```ini
word_left = ctrl+left
word_right = ctrl+right
focus_tree = alt+t
focus_editor = alt+e
```

  Available actions depend on the build. They are `quit`, `help`, `save`, `path_bar`, `focus_tree`, `focus_editor`, `find`, `goto_line`, `prev_file`, `project_search`, `open_external`, `copy_ref`, `next_changed`, `follow`, `changed_only`, `diff`, `log`, `commit`, `stage`, `unstage`, `push`, `next_hunk`, `prev_hunk`, `tree_root_up`, `new_item`, `rename`, `trash`, `move_cut`, `move_paste`, `copy_path`, `tree_undo`, `duplicate`, `word_left`, `word_right`, `undo`, `redo`, `delete_word_back`, `delete_word_fwd`.

  A key is `ctrl`, `alt` and `shift` joined with `+` or `-` to a letter, digit or sign, `f1` to `f12`, or a name such as `left`, `up`, `home`, `pgup`, `tab`, `enter`, `esc`, `space`, `backspace`, `delete`, `insert`, `plus`, `minus` or `comma`. Use `ctrl` or `alt` for printable keys. Shift added to a word shortcut selects text. An explicit shifted shortcut takes priority. For signs, use the character your terminal sends. Some terminals report `Ctrl-Plus` as `Ctrl-Shift-Equals`, so you can bind both with `ctrl+plus, ctrl+shift+=`.

  Rules apply where the built-in action works. Confirmation prompts keep their own controls. Help, text fields and Git views keep plain navigation and editing keys such as `Esc`, `Enter`, `Tab` and `Backspace`. Use modified keys or function keys for shortcuts you want there.

  `frn` only uses an absolute config path without `..` components. It never searches the working or opened folder. The file must be a regular file you own with no group or other write permission. Each folder on its path must belong to you or root, with no group or other write permission unless sticky. Symlinks are refused. The limits are `16 KiB` and `128` rules. An invalid file leaves the built-in keys in place. An invalid rule leaves the preceding rules in effect. See [the security notes](docs/security.md) for details.
- **Omarchy integration:** install [contrib/frn.desktop](contrib/frn.desktop) and the Omarchy launcher (`SUPER+SPACE`) starts `frn` in its own terminal window (class `org.omarchy.frn`). For a manual install, also copy `frn.svg` from the release tarball to `~/.local/share/icons/hicolor/scalable/apps/frn.svg` so the launcher shows the `frn` icon. To use `frn` as the editor in shells, git, and `tmux` or other multiplexer panes, add `export EDITOR=frn` to `~/.bashrc`. Omarchy's `Setup > Defaults > Editor` menu has a fixed list and does not include `frn`; do not write `frn` into `~/.local/state/omarchy/defaults/editor` by hand, because Omarchy would start it without a terminal.

## Keys

### Global

| Key | Action |
|---|---|
| `F1` / `Alt-H` | Toggle help (tree, editor, bars, Find; confirmation prompts keep their own controls) |
| `Ctrl-Q` / `Ctrl-S` | Quit (prompts if dirty; confirmation prompts keep their own controls) / Save open file |
| `Ctrl-L` | Edit path bar |
| `Ctrl-Left` / `Ctrl-Right` | Focus tree (repeat to reveal open file) / Focus editor |
| `Ctrl-F` / `Ctrl-G` / `Ctrl-O` | Find in file / Go to `line[:col]` / Jump to previous file |
| `Ctrl-Shift-F` / `Alt-/` | Search text across the opened folder (case-insensitive ASCII; `Ctrl-Shift-F` works in Foot and in `tmux` with `extended-keys on`; use `Alt-/` in Ghostty 1.3+ or legacy terminals; `Enter` opens, `Esc` closes) |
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
| `Alt-Up` or `Ctrl-Up` / `Enter` | Move tree root up / Toggle folder, open media, or edit file |
| `Ctrl-N` / `F2` (`Alt-R`) / `Delete` | New file or `dir/` / Rename / Move to Trash |
| `Ctrl-X` / `Ctrl-V` / `Esc` | Mark an item to move / Move it into the selected folder, beside the selected file, or into the root from its row / Cancel |
| `Ctrl-Z` / `Ctrl-D` | Undo the last move or rename / Duplicate the file as `<name> copy` |
| `Ctrl-C` / Letters, `*`, `/`, `Backspace`, `Esc` | Copy full path / Recursive search filter (`*` glob, `/` path), edit, or clear |

### Edit pane, prompts & path bar

| Key | Action |
|---|---|
| Arrows, `Home`/`End`, `PgUp`/`PgDn`, `Ctrl-Home`/`End` | Move cursor by grapheme cluster / jump to file bounds |
| `Alt-Left`/`Right` or `Alt-B`/`W`, `Ctrl`/`Alt-Backspace`, `Ctrl-W`, `Ctrl`/`Alt-Del` | Move or delete by word (also in input bars; with `Shift`, select by word) |
| `Shift`+move / `Ctrl-A` / `Esc` | Extend selection / Select all / Clear selection |
| `Ctrl-C`/`X`/`V` / `Ctrl-Z` / `Ctrl-Y` (`Ctrl-Shift-Z` where supported) | Copy, cut, paste / Undo / Redo |
| `F6` (`Alt-.`) / `Shift-F6` (`Alt-,`) | Next / previous change hunk against `HEAD` |
| `Enter` / `Tab` | Newline keeping indent / 4 spaces (or tab in tab-indented files) |
| Prompts (`S`/`D`/`Esc`, `Enter`/`Esc`) | Save, discard/reload, or cancel; confirm/cancel Trash |
| Path bar (`Tab`, `Right`, `Down`, `Enter`, `Esc`) | Complete/cycle folders, accept hint, drop to tree, jump `file:line[:col]` |

**Terminal & Omarchy key notes:** Omarchy's default `tmux` config and its agent multiplexer config bind `Alt-Left`/`Right`/`Up` without a prefix, so inside them those keys switch tabs or sessions. Use `Alt-B`/`W` to move by word and `Ctrl-Up` to move the tree root up there. Omarchy's dictation binds holding **Right Alt** to push-to-talk, so type `frn`'s Alt chords with **Left Alt**.

## License & security reporting

Released under the [MIT License](LICENSE). `frn` has not yet undergone an independent third-party security audit. Report bugs on [GitHub Issues](https://github.com/Quigleybits/frn/issues) or submit security findings privately via [GitHub security advisories](https://github.com/Quigleybits/frn/security/advisories/new).

Machine-readable tool summary for AI agents: [llms.txt](llms.txt).
