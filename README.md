# parqview

A native desktop explorer for local Parquet, CSV, TSV, JSON, JSONL, Excel, and Arrow. Point it at a file or a folder, look at the rows, and query them with the DuckDB CLI already on your machine.

The window is egui. DuckDB stays a separate `duckdb` process. There is no bundled database library, no WebView, and no AppImage.

## Features

**Browse.** The folder tree shows `.parquet`, `.csv`, `.tsv`, `.json`, `.jsonl`, `.xlsx`, `.arrow`, `.arrows`, `.feather`, and `.sql`, plus directories. Drag a file or folder onto the window. Ctrl+F (Cmd+F on macOS) focuses the name filter and selects its text. Escape clears that filter. Right-click a file or folder and choose **Select \*** to put `SELECT * FROM` that path in the editor. A folder of one file type opens as a dataset. A folder laid out as `key=value` directories opens with those keys as columns. A plain folder stays a plain table. An `.xlsx` workbook opens on its first sheet; the other sheets sit above the grid. A sheet that is not a table still shows its cells. `.arrow`, `.arrows`, and `.feather` open as Arrow IPC.

**Look at a table.** Data and Profile are separate tabs, so Describe does not replace the preview. The schema panel lists names and types. Click a name to insert the quoted identifier at the caret. Click a column header to sort the full result before the row limit. Shift-click adds a secondary sort. **Clear sort** removes that order and reruns the statement. Click a cell to copy it. Long text and JSON open in an inspector. Copy sends the visible grid out as TSV.

**Write SQL.** The editor colors keywords, strings, numbers, and comments. Run with the button or Ctrl+Enter (Cmd+Enter on macOS). **Stop** in the status bar, or Escape, ends whatever is running and keeps the grid as it was. It restarts DuckDB, so temporary tables are lost. Recent statements stay in History. The editor can fold down to its toolbar. `.sql` files load into the editor. `NaN` and `Infinity` from DuckDB show up as numbers.

**Motion.** Run draws a short bolt, Data and Profile fade, and the schema panel, editor, inspector, and errors slide. A clicked schema name flashes once in the editor. Uncheck **motion** for a still window. That choice is remembered.

**Stay put.** The last folder, row limit, schema panel, derive checkbox, and SQL history are remembered. Currency and numeric-string columns stay off until you check **derive**. Paths are sent to DuckDB with forward slashes.

## Requirements

parqview needs the `duckdb` command on `PATH`. Set `DUCKDB_BIN` if it lives somewhere else. DuckDB 1.5 and 2.0 both work. So does 1.4, except that it sends `NaN` as null and an empty result shows no column names. The first `.xlsx` or Arrow file asks DuckDB to install the `excel` or `nanoarrow` extension. That download happens once.

- **Windows:** install the [DuckDB CLI](https://duckdb.org/install/) and leave `duckdb.exe` on `PATH`.
- **macOS:** `brew install duckdb`.
- **Linux:** `duckdb` on `PATH`, plus Wayland or X11 libraries (`libwayland-client`, `libxkbcommon`, `libEGL` and/or `libX11`).
- **NixOS:** `nix run` or `./run.sh` puts the Wayland/X11/GL libraries on `LD_LIBRARY_PATH`. A `cargo install` binary re-execs through [nix-ld](https://github.com/Mic92/nix-ld) when `programs.nix-ld.enable` is set. `PARQVIEW_X11=1` forces X11.

## Install

```bash
cargo install parqview
```

From a clone, during development:

```bash
cargo install --path .
# NixOS:
nix run . -- /path/to/data
./run.sh /path/to/data
```

`cargo install` puts the binary in `~/.cargo/bin`.

## Usage

```bash
parqview
parqview /path/to/data
parqview path/to/dataset.parquet
```

Or drop a file or folder onto the window.

```bash
PARQVIEW_X11=1 parqview
```

## Themes

Open **View** in the top bar and pick a theme under **Theme**:

| Theme | Look |
| --- | --- |
| Ink (default) | Deep blue-black with warm ivory text and one brass accent |
| Quiet dark | Neutral charcoal, with one blue accent for selection and Run |
| Light | Warm off-white with dark text, for long reading |

The theme changes at once, without a restart, and is saved as soon as you pick it, so it is remembered between launches even if the app is killed. A missing or unknown saved theme falls back to Ink.

For screenshots and tests, `PARQVIEW_THEME` overrides the saved theme for one launch. Use `ink`, `quiet-dark`, or `light`.

## Why this exists

| Tool | What got in the way |
|------|---------------------|
| DuckDB Local UI | Binds `[::1]` only and fetches the UI from `ui.duckdb.org` |
| Duckling AppImage | `appimage-run` hit `EGL_BAD_PARAMETER` on NixOS |
| **parqview** | Native egui window plus `duckdb -json` |

```
egui UI  ──SQL──►  duckdb CLI (-json)  ──►  parse JSON rows  ──►  table grid
```
