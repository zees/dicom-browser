# Recent Open Items

Recent open items are stored in an app-level SQLite database at `recent_items.db` under the application config directory.

## Scope


## Stored Fields

Each row is keyed by a typed locator and currently stores:

- last-opened timestamp (rendered as local date/time in the UI)

The identifier fields are optional and remain empty when unavailable.

## Write Paths

Recent items are written when the app opens a local file through any of these paths:


Directories are intentionally excluded and remain part of server/folder history only.

## UI

`File -> Open Recent...` opens a searchable dialog.

The first implementation supports search by:


The extra DICOM identifier fields are stored now but are not searchable yet.