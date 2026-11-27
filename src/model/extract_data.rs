//! Data model for the "Extract Data" feature: the tag selection, extraction
//! scope/request, the row type produced by the background worker, saved presets
//! (with their JSON persistence), and CSV serialization.
//!
//! These are shared between the `ui` tab (rendering) and the `app` worker
//! (`app::extract_data_worker`) / tree actions, so they live in `model` — the
//! layer both may depend on. The rendering, clipboard, and native save dialog
//! stay in `ui::extract_data_tab`.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SelectedTag {
    pub tag: String, // "(GGGG,EEEE)"
    pub name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExtractPreset {
    pub name: String,
    pub tags: Vec<SelectedTag>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ExtractPresets {
    pub presets: Vec<ExtractPreset>,
}

impl ExtractPresets {
    fn path() -> std::path::PathBuf {
        crate::config::config_dir().join("extract_presets.json")
    }

    pub fn load_or_default() -> Self {
        let path = Self::path();
        if path.exists() {
            std::fs::read_to_string(&path)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default()
        } else {
            Self::default()
        }
    }

    pub fn save(&self) {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, s);
        }
    }
}

/// What an Extract Data tab extracts from, by UID: the tab outlives the frame
/// it was opened in, so a tree position would name whatever sits there by the
/// time *Extract* is clicked.
#[derive(Clone, Debug)]
pub enum ExtractionScope {
    Study {
        study_uid: String,
    },
    Series {
        study_uid: String,
        series_uid: String,
    },
}

/// One output row produced by the extraction worker.
pub struct ExtractRow {
    pub filename: String,
    pub values: Vec<String>,
}

/// The request emitted when the user clicks "Extract".
pub struct ExtractionRequest {
    pub scope: ExtractionScope,
    pub tags: Vec<SelectedTag>,
}

/// Serialize the extracted rows to CSV text (header = "File" + tag names).
pub fn rows_to_csv(tag_names: &[String], rows: &[ExtractRow]) -> String {
    let mut csv = String::new();
    csv.push_str("File");
    for name in tag_names {
        csv.push(',');
        csv.push_str(&csv_escape(name));
    }
    csv.push('\n');
    for row in rows {
        csv.push_str(&csv_escape(&row.filename));
        for val in &row.values {
            csv.push(',');
            csv.push_str(&csv_escape(val));
        }
        csv.push('\n');
    }
    csv
}

fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') || s.contains('\r') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_owned()
    }
}
