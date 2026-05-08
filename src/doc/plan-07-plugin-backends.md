# Plugin Architecture for DICOM Backends

## Context

The project has three backends (`FilesystemBackend`, `DimseBackend`, `DicomwebBackend`) all compiled
into the same binary. The goal is to keep the filesystem backend hard-wired but turn DIMSE and
DICOMweb into loadable plugins — so external contributors can add new backends without modifying or
recompiling the main application. Plugins would live in a `backends/` folder next to the executable.

---

## Current Architecture (relevant files)

| Role | File |
|---|---|
| Core trait | `src/backend/mod.rs:149` (`DicomBackend`) |
| Connection enum | `src/config.rs:249` (`Connection`) |
| Backend instantiation | `src/app/navigation.rs:58`, `src/app/trans_move.rs:241` |
| Data model | `src/backend/mod.rs` (`Patient`, `Study`, `Series`, `Instance`, `BackendError`, `StudyQuery`) |

The app already stores backends as `Arc<dyn DicomBackend>` — runtime trait-object dispatch is there.
The only place that knows *which concrete type* to create is the two `match resolved.connection {…}` blocks.

---

## The Rust Plugin Problem

Rust has no stable ABI. A `.so` built with Rust compiler A cannot safely hand a `Box<dyn Trait>` to
a binary built with Rust compiler B — vtable layout may differ. Two safe solutions exist:

| Approach | How it solves ABI | Overhead | Complexity |
|---|---|---|---|
| **C-ABI with JSON over the boundary** | Only `*const c_char` / integer handles cross DLL boundary; all Rust types stay on their own side | serde round-trip per call (negligible for network backends) | Low — pure std + libloading + serde_json |
| **`abi_stable` crate** | Provides ABI-stable equivalents of Box, Arc, str, trait objects via `#[sabi_trait]` macro | None | Medium — both sides must pin the same `abi_stable` version; data types must be re-declared |

**Recommended: C-ABI with JSON** — no extra crate constraints, simplest, works across compiler versions,
even supports non-Rust plugins in the future.

---

## Recommended Design

### 1. Plugin ABI (C-compatible, defined once in a tiny shared header module)

Each plugin `.so` / `.dll` / `.dylib` must export exactly these symbols:

```c
// plugin metadata
const char* backend_name();               // e.g. "dimse"
const char* backend_version();            // semver string

// lifecycle — config_json is serde-encoded of whatever the plugin needs
uintptr_t   create_backend(const char* config_json);   // opaque handle
void        destroy_backend(uintptr_t handle);

// queries — return heap-allocated JSON, caller must call free_string()
const char* query_studies(uintptr_t handle, const char* query_json);
const char* query_series(uintptr_t handle, const char* study_uid);
const char* query_instances(uintptr_t handle, const char* study_uid,
                             const char* series_uid, const char* modality);
// retrieval — returns local path or error JSON
const char* get_instance(uintptr_t handle, const char* study_uid,
                          const char* series_uid, const char* sop_uid,
                          const char* target_dir);
// storage
int         store_instance(uintptr_t handle, const char* file_path);
void        free_string(char* ptr);
```

Return convention: JSON `{ "ok": <payload> }` or `{ "err": "<message>" }`.

### 2. Plugin wrapper in the host (`src/backend/plugin.rs` — new file)

```rust
pub struct PluginBackend {
    _lib: Arc<libloading::Library>,   // keeps .so alive
    handle: usize,
    vtable: PluginVTable,             // raw fn-pointer struct loaded via libloading
}

impl DicomBackend for PluginBackend { … }   // serialize args → call fn → deserialize JSON
```

### 3. Plugin loader (`src/backend/plugin_loader.rs` — new file)

```rust
pub fn scan_plugin_dir() -> Vec<PluginBackend> {
    // 1. locate exe dir  (std::env::current_exe)
    // 2. look for <exe-dir>/backends/*.{so,dll,dylib}
    // 3. try to load each with libloading
    // 4. call backend_name() / backend_version() for metadata
    // 5. return lazy list (actual create_backend called when a connection is selected)
}
```

### 4. Config changes (`src/config.rs`)

Add a new variant to `Connection`:

```rust
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Connection {
    FileSystem(FileSystemConfig),   // hard-wired, unchanged
    Plugin {
        backend_name: String,       // matches plugin's backend_name() return value
        config_json: String,        // passed verbatim to create_backend()
    },
}
```

`DimseConfig` and `DicomWebConfig` become part of the `config_json` string
(existing saved connections can be migrated with a one-time conversion).

### 5. Connection UI

When the user opens the connection dialog, the app:
1. Calls `scan_plugin_dir()` to list available plugins
2. Shows each as a selectable connection type alongside "FileSystem"
3. Each plugin can optionally export `fn config_schema() -> *const c_char` returning a JSON Schema —
   the UI can render a generic form from it (optional / future work)

### 6. Backend instantiation (two match sites)

`src/app/navigation.rs:58` and `src/app/trans_move.rs:241` become:

```rust
self.backend = match resolved.connection {
    Connection::FileSystem(cfg) => {
        let db_path = config::config_dir().join("filesystem_cache.db");
        let fs = Arc::new(FilesystemBackend::new(cfg, db_path));
        self.reference_backend = Some(Arc::clone(&fs) as Arc<dyn ReferenceQueryable>);
        Some(fs as Arc<dyn DicomBackend>)
    }
    Connection::Plugin { backend_name, config_json } => {
        let plugin = plugin_loader::load_plugin(&backend_name, &config_json)?;
        Some(Arc::new(plugin) as Arc<dyn DicomBackend>)
    }
};
```

### 7. DIMSE and DICOMweb as plugin crates

Create two new Cargo workspace members (separate repos or workspace crates):

```
dicom-browser-dimse-plugin/
  Cargo.toml   (crate-type = ["cdylib"])
  src/lib.rs   (re-implements DimseBackend, exports C symbols above)

dicom-browser-dicomweb-plugin/
  Cargo.toml   (crate-type = ["cdylib"])
  src/lib.rs   (re-implements DicomwebBackend, exports C symbols above)
```

The current `src/backend/dimse.rs` and `src/backend/dicomweb.rs` can be moved there wholesale;
only the C-ABI shim glue is new.

---

## New Dependency

Add to `Cargo.toml`:
```toml
[dependencies]
libloading = "0.8"
```

No other new crates required — `serde_json` is presumably already present.

---

## Files to Create / Modify

| Action | File |
|---|---|
| New | `src/backend/plugin.rs` — `PluginBackend`, `PluginVTable` |
| New | `src/backend/plugin_loader.rs` — `scan_plugin_dir`, `load_plugin` |
| Modify | `src/backend/mod.rs` — add `mod plugin; mod plugin_loader;` |
| Modify | `src/config.rs` — add `Connection::Plugin` variant |
| Modify | `src/app/navigation.rs:58` — add `Connection::Plugin` arm |
| Modify | `src/app/trans_move.rs:241` — add `Connection::Plugin` arm |
| Modify | `Cargo.toml` — add `libloading` |
| Later (separate repos) | `dimse-plugin/`, `dicomweb-plugin/` crates with `cdylib` output |

---

## Verification

1. `cargo build` compiles without errors
2. Build one plugin crate: `cargo build --release` → produces `.so`
3. Place `.so` in `<exe-dir>/backends/`
4. Launch app — connection dialog shows the plugin's name
5. Open a DICOM connection through the plugin and query studies
6. Confirm `query_studies` returns correct results (same as the compiled-in backend did before)
