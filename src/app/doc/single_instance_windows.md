# Windows Single-Instance Implementation

This document summarizes the first implementation step for single-instance behavior on Windows.

## Goal

When the application is already running and Windows launches the executable again with one or two local DICOM file paths, the new process should hand those paths to the running process and exit. The running process opens the file in a tab, or opens the diff viewer for two files, and then raises its window to the foreground.

## Startup Ownership Model

The startup logic now lives in `src/single_instance.rs` and is initialized from `src/main.rs` before `eframe::run_native` starts the UI.

Behavior:

1. The process tries to create a named Windows mutex.
2. If mutex creation succeeds without `ERROR_ALREADY_EXISTS`, the process becomes the primary instance.
3. The primary instance starts a loopback TCP listener on `127.0.0.1` with an ephemeral port.
4. The listener metadata is written to `%APPDATA%/dicom_browser/single_instance.json`.
5. If another process starts and the mutex already exists, it reads the endpoint metadata.
6. If that secondary launch contains one or two local file paths, it forwards them to the primary instance and exits.
7. If the secondary launch does not contain local file paths, it is currently allowed to continue starting a separate window.

That last rule is intentional. It keeps the file-association path single-instance now, while leaving room to widen the policy later for all launch modes.

## IPC Request Flow

The IPC payload is intentionally small:

- `paths: Vec<PathBuf>`

This covers both supported shell-open cases:

- one file: open as a local DICOM tab
- two files: open the local diff viewer

The primary instance receives the request on a listener thread and forwards it into the existing app event flow through `TaskResult::ExternalOpenPaths`.

That means the actual open behavior still runs on the UI side and reuses the same local-file handling code path as drag-and-drop and File menu opens.

## Foreground Activation

Foregrounding is handled in two stages:

1. The secondary process calls `AllowSetForegroundWindow(primary_pid)` before sending the request.
2. The primary process requests focus using `egui::ViewportCommand::Focus`, requests user attention, and uses a Win32 fallback that finds the current process window and calls `SetForegroundWindow`.

This combination is intended to make shell-triggered file opens reliably bring the existing window forward on Windows.

## Local File Handling Change

`process_local_paths()` in `src/app/local_files.rs` now distinguishes between files and directories:

- single file: open directly in the viewer without routing through the address bar or server history
- two files: open the diff viewer
- directory: keep the existing filesystem-browse flow through the address bar/backend

This prevents single-file opens from polluting the server history list.

## Failure Handling

If a secondary file-open launch detects an existing primary instance but cannot contact it, the secondary process now:

1. shows an error dialog
2. exits without opening a second UI window

This avoids silently starting another instance when the file-association handoff is broken.

## Current Scope Limits

This change does not yet implement:

- recent file persistence
- metadata indexing for recent files
- single-instance enforcement for every launch mode
- non-Windows single-instance behavior

## Files Touched

- `src/main.rs`
- `src/single_instance.rs`
- `src/app/mod.rs`
- `src/app/local_files.rs`
- `src/app/types.rs`
- `src/app/task_handler.rs`

## Verification Status

Verified in this change:

- project builds with `cargo build`

Not yet verified in this change:

- manual shell-open behavior with Windows file association
- manual foreground activation behavior across all focus states
- stale endpoint recovery after abnormal primary-process termination