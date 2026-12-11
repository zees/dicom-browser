---
name: verify
description: How to verify a change in this repo — build/clippy/test plus a manual GUI test performed by the user. Use after implementing any nontrivial change, before committing.
---

# Verifying changes in dicom-browser

## Automated checks (always run these)

```
cargo build
cargo clippy --workspace --all-targets
cargo test --workspace
```

`--workspace` includes `crates/phantom` (plan-58); without it only the app is
checked.

- **Known pre-existing failures on the Windows machine** (not a regression, don't chase them):
  - `backend::filesystem::db::tests::insert_then_load_roundtrips_all_columns`
  - `backend::filesystem::parser::ko_ref_tests::ko_real_file_refs` (expects fixtures
    at `/mnt/data/dcm/...`, which only exist on the Linux machine)

## App directories (both OSes)

`<config_dir>` = `%APPDATA%\dicom_browser` (Windows) or
`$XDG_CONFIG_HOME/dicom_browser`, default `~/.config/dicom_browser` (Linux) —
see `config_dir()` in `src/config.rs`. It contains:

- `connections.toml` — configured backends; `last_connection_idx` = startup connection
- `logs/<timestamp>.log` — one log file per app start
- folder indexes are *not* here: one SQLite file per opened folder in
  `<cache_dir>/fs_index/` (`%LOCALAPPDATA%\dicom_browser\cache` on Windows; plan-84)
- `settings.toml`, `trusted_certs.pem`, `recent_items.db`

(egui window/layout state is separate, under the eframe data dir `dicom-browser/data/app.ron`.)

## GUI verification: hand it to the user

This is an egui desktop app. **Do NOT build screenshot/mouse-automation harnesses or
swap the user's config to drive the GUI yourself** — the user has explicitly asked to
perform manual tests instead (see project memory `manual-gui-testing`).

After the automated checks pass, give the user a short manual test checklist:

1. Which connection/backend to use and which dataset to open (use the `find-test-data`
   skill to locate a dataset that exercises the change).
2. The exact click path (e.g. right-click instance → View → open ROIs pane).
3. What they should observe — both the new behaviour and that adjacent behaviour is
   unchanged (e.g. single-source case still renders as before).
4. An index-integrity style probe when the change touches parallel data structures.

After the session, `<config_dir>/logs/` is useful evidence (warnings/errors).
