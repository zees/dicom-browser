---
name: run
description: How to build and launch the DICOM browser app, CLI argument forms, startup connection selection, and gotchas (single-instance guard). Use when the app needs to be started or when telling the user how to start it for a manual test.
---

# Running dicom-browser

## Launch

```
cargo run                            # debug build + run
target/debug/dicom_browser           # run the last build directly (.exe on Windows)
```

CLI argument forms (see `src/main.rs`):

- no args — normal start; connects to the last-used connection
- `<file>` — one existing file: open it directly (viewer/attribute view)
- `<fileA> <fileB>` — two existing files: open the Attribute Differ
- anything else — treated as startup input (e.g. a `dicom://` locator)
- `rt2seg …` — headless RTSTRUCT → SEG conversion (plan-75, `src/cli.rs`), no
  window, dispatched before the single-instance guard so a running GUI is not
  affected: `dicom_browser rt2seg --rtstruct RS.dcm --images <dir|file>… -o SEG.dcm
  [--roi NAME]… [--tolerance-mm 1.5] [--codes map.toml] [--series-number N]
  [--ignore-for] [--split] [--report report.json] [-v]`, plus destinations
  `--c-store AET@host:port`, `--stow-rs <base url>`, `--calling-aet NAME` (with
  one of them, `-o` is optional), and `--rle` (RLE Lossless; Columns must be a
  multiple of 8); `--help` lists them. Exit 0 / 1 (error, nothing
  written or sent) / 2 (converted with warnings) / 3 (not every instance sent). The text report goes to
  stdout; errors and logs go to stderr, not `<config_dir>/logs`. A *release* build is a Windows GUI program: in PowerShell
  pipe it (`… | Out-Default`) so the shell waits and `$LASTEXITCODE` is set.

## Gotchas

- **Single-instance guard (Windows only)**: launching a second instance hands its
  arguments to the already-running one and exits. Close the running app first if a
  fresh process is needed. On Linux a second instance runs independently.
- **Startup connection**: `last_connection_idx` in `<config_dir>/connections.toml`
  (config_dir: `%APPDATA%\dicom_browser` on Windows, `~/.config/dicom_browser` on
  Linux) selects which connection the app opens with; most connections have
  `query_on_connect = true`. A DIMSE startup connection whose server isn't running
  just fails its query — the app still opens. Don't edit this file to steer a test;
  tell the user which connection to pick in the UI instead.
- Logs go to `<config_dir>/logs/<timestamp>.log`, one file per app start.

## Typical manual-test click path

1. Pick the connection (dropdown, top of the Browser panel).
2. Tree: Patient → Study → Series → Instance; right-click for context actions
   (`View Series` on an image series — other modalities show their own view entry
   instead; `View` on KOS/RTSTRUCT/SEG instances → MPR viewer).
3. MPR viewer: info panes (ROIs, DVH, 3D, …) via the pane buttons; the sidebar has a
   compact variant of the same panes.
