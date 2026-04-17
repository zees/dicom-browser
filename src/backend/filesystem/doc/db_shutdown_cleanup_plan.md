# Robust Database Shutdown and Cleanup Plan

## Objective

Ensure the SQLite database is always properly closed and WAL/SHM files are cleaned up, even when the application is stopped via the debugger or crashes.

---

## Steps

### 1. Graceful Shutdown Handling

- Add a global shutdown handler (e.g., using `ctrlc` or `signal-hook`) to intercept termination signals (SIGINT, SIGTERM, etc.).
- Ensure the database connection is closed in the shutdown handler.
- Integrate the shutdown handler with the main application entry point so all DB handles are dropped/closed before exit.

### 2. Crash/Debugger Stop Recovery

- On application startup, check for leftover `db-wal` and `db-shm` files.
- If found, attempt to open and close the database to trigger SQLite's recovery and cleanup, or explicitly remove orphaned files if safe.
- Log any recovery actions for traceability.

### 3. Testing and Verification

- Test with normal exit, debugger stop, and simulated crashes to verify WAL/SHM files are cleaned up.
- Document the shutdown and recovery logic in the codebase.

---

## Relevant Files

- `src/backend/filesystem/db.rs` — Main DB connection logic; add close logic and recovery checks.
- `src/main.rs` — Application entry/exit; integrate shutdown handler.
- Any DB wrapper/manager modules (if present).

---

## Verification

- Run the app, open/close DB, and check for absence of WAL/SHM files after exit.
- Stop the app with the debugger and verify recovery/cleanup on next start.
- Simulate a crash (e.g., panic) and verify recovery/cleanup on next start.
- Review logs for proper shutdown and recovery messages.

---

## Decisions

- Use signal handling for graceful shutdown.
- On startup, proactively check for and recover from leftover WAL/SHM files.
- Scope excludes handling hardware/power failures beyond SQLite's guarantees.

---

## Further Considerations

- If using multiple DB connections, ensure all are closed in the handler.
- Consider user notification if recovery actions are taken.
- Optionally, expose a CLI or debug command to force cleanup if needed.

---

## Execution Status (2026-04-17)

Implemented:

- Startup recovery in filesystem backend: detects leftover `*-wal` / `*-shm` sidecars and runs SQLite checkpoint + close recovery.
- Explicit DB finalization after filesystem DB operations: `PRAGMA wal_checkpoint(TRUNCATE)` followed by explicit close.
- Application lifecycle shutdown hook: backend shutdown is called when the app drops.
- Backend switch cleanup: old backend is explicitly shut down before switching to a new connection.

Remaining manual validation:

- Verify debugger stop behavior leaves sidecars only until next startup recovery.
- Verify crash scenario recovers and sidecars are cleaned on next launch.
