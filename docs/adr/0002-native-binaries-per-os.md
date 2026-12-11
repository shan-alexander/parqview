---
tags: [adr, packaging, cross-platform, linux, macos, windows]
node_type: adr
aliases: [adr-0002, native-binaries-per-os]
---
# 0002 Native binaries per OS

## Status

Accepted. Not implemented yet.

## Context

parqview is one Rust codebase used on NixOS, other Linux (including Omarchy), macOS, and Windows. The window is eframe: Win32, Cocoa, or Wayland/X11 plus GL are linked into the binary. DuckDB stays the system `duckdb` CLI (`duckdb` on `PATH`, or `DUCKDB_BIN`). ADR 0001 keeps libduckdb and WebView out.

A single executable cannot host those windowing stacks. Cross-compiling eframe from one OS to the others means SDKs, codesign, and linker setup that the hosted runners already have.

Omarchy is Arch plus Hyprland. It uses the same Linux binary as other glibc desktops. NixOS is the special case: dynamic Wayland/GL libraries. The flake, `./run.sh`, nix-ld re-exec, and `PARQVIEW_X11` already cover that. They stay.

## Decision

Keep one codebase. Ship a native build for each OS, built on that OS.

| Artifact | Runner | Who it covers |
| --- | --- | --- |
| `parqview-linux-x86_64` | `ubuntu-latest` | NixOS, Omarchy, other glibc Linux |
| `parqview-macos` | `macos-latest`, then `lipo` of aarch64 and x86_64 | Apple Silicon and Intel |
| `parqview-windows-x86_64.exe` | `windows-latest` | Windows |

Linux aarch64 waits until someone needs it. The Linux artifact is glibc (`linux-gnu`). A musl build would fight dynamic GL and Wayland loading.

`cargo install` from git or crates.io remains the source install on every OS. The release artifacts are the downloadable binaries.

DuckDB is not vendored. Each platform doc says how to install the CLI: Nix (`nix run` / the flake), `brew install duckdb`, `winget install DuckDB.DuckDB`.

## Consequences

Follow-ups, in order, when we pick this up:

1. **Three-runner workflow.** `ubuntu-latest`, `macos-latest`, and `windows-latest` each run `cargo test` and `cargo build --release`, then upload the artifacts. macOS builds both archs and `lipo`s them into one binary. A tiny fixture is enough for CI. Codesign and notarize only if the macOS binary is distributed outside `cargo install`.
2. **README.** Add the Windows requirement line (`winget install DuckDB.DuckDB`). Point NixOS at the flake and other Linux, including Omarchy, at the glibc binary plus Wayland/X11 libraries and `duckdb` on `PATH`.
3. **Linux-only dependency.** `libc` is only used for the nix-ld `dlopen` path. Depend on it with `cfg(target_os = "linux")`. Leave the Linux display module (`nix-ld`, `PARQVIEW_X11`) in place.
4. **Drop unused image loaders.** Remove `egui_extras` feature `all_loaders` and the `install_image_loaders` call. The grid never decodes images. This shrinks every binary and does not drop Linux.

Shortcuts already use egui's command modifier: Ctrl on Windows and Linux, Cmd on macOS. File paths sent to DuckDB already use forward slashes. New Unix-only assumptions (`libc`, nix-ld, `/mnt`) stay inside `cfg(target_os = "linux")`.
