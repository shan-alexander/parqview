# parqview

Lightweight **egui** explorer for Parquet/CSV, powered by the system **DuckDB CLI**.

Inspired by [Duckling](https://github.com/l1xnan/duckling) (browse data + SQL), but avoids Tauri/WebView/AppImage/SDL — those on Nix OS with EGL / SSL issues.

## Why this exists

| Tool | Problem here |
|------|----------------|
| DuckDB Local UI | Binds `[::1]` only + fetches UI from `ui.duckdb.org` (SSL fail) |
| Duckling AppImage | `appimage-run` → EGL_BAD_PARAMETER |
| **parqview** | Native egui (OpenGL/glow) + `duckdb -json` subprocess |

## Features

- **Folder tree** — only shows `.parquet` / `.csv` / `.tsv` / `.json` / `.jsonl` / `.sql` (+ dirs to navigate). Drag a file or folder onto the window. Right-click a file or folder and choose **Select *** to put `SELECT * FROM` that path in the editor. Ctrl+F (Cmd+F on macOS) focuses the name filter and selects its text. Escape clears that filter.
- **Schema panel** — column names + types (independent scroll). Click a name to insert it into the SQL editor.
- **Results grid** — Data and Profile tabs. Describe keeps the preview. Click a column header to sort the whole result before the row limit; shift-click adds a secondary sort, and shift-clicking that column again goes ascending, descending, then off. Clear sort removes that order and reruns the statement.
- **SQL editor** — own scroll; keywords, strings, numbers, and comments are colored. Run / Ctrl+Enter; `.sql` files load into the editor. Recent statements stay in History. The editor can fold down to its toolbar.
- **Wayland-first** (set `PARQVIEW_X11=1` only if you need X11 fallback)
- Dark aesthetic polish (accent panels, floating scrollbars)

File paths are sent to DuckDB with forward slashes. Currency and numeric-string columns stay off until you check **derive**.

## Requirements & Platform Support

- **Linux (Ubuntu / Arch / Fedora)**: Wayland or X11 display libraries (`libwayland-client`, `libxkbcommon`, `libEGL` and/or `libX11`) + `duckdb` CLI on `PATH`.
- **Linux (NixOS)**: Prefer the flake (`nix run` / `./run.sh`) so Wayland/X11/GL libs are on `LD_LIBRARY_PATH`. With `cargo install`, parqview re-execs using [nix-ld](https://github.com/Mic92/nix-ld) system libraries when present (`programs.nix-ld.enable`).
- **macOS (Apple Silicon & Intel)**: Native Cocoa/Metal GUI + `duckdb` CLI on `PATH` (`brew install duckdb`).

## Installation

### Recommended: Cargo Install

Install directly via `cargo`:

```bash
# Install directly from GitHub (use --force to ensure latest commit is compiled):
cargo install --force --git https://github.com/shan-alexander/parqview

# Or from crates.io (once published):
cargo install --force parqview
```

### NixOS (flake)

```bash
# From a clone of this repo:
nix run . -- /path/to/data
# or during development:
./run.sh /path/to/data
```

### Adding `~/.cargo/bin` to PATH

If `parqview` is not recognized after installation, ensure `~/.cargo/bin` is in your `PATH`:

```bash
# Temporary (bash/zsh):
export PATH="$HOME/.cargo/bin:$PATH"

# Temporary (fish shell):
set -gx PATH $HOME/.cargo/bin $PATH

# Permanent fix (fish shell):
fish_add_path ~/.cargo/bin

# Permanent fix (bash):
echo 'export PATH="$HOME/.cargo/bin:$PATH"' >> ~/.bashrc && source ~/.bashrc

# Permanent fix (zsh):
echo 'export PATH="$HOME/.cargo/bin:$PATH"' >> ~/.zshrc && source ~/.zshrc
```

## Usage

```bash
# Open current working directory in parqview:
parqview

# Open a target directory (e.g. datalake folder):
parqview /mnt/datalake/

# Open a specific file directly:
parqview path/to/dataset.parquet

# Or drop a file or folder onto the window.

# Local launcher script (handles Nix environment & display settings):
./run.sh [path/to/data_dir_or_file]

# Force X11 backend if Wayland issues occur:
PARQVIEW_X11=1 parqview
```

## Architecture

```
egui UI  ──SQL──►  duckdb CLI (-json)  ──►  parse JSON rows  ──►  table grid
```

No `libduckdb` link, no browser, no AppImage FHS.

Optional: `DUCKDB_BIN=/path/to/duckdb` to override the binary.
