use std::collections::HashMap;
use std::sync::OnceLock;

static MAP: OnceLock<HashMap<String, String>> = OnceLock::new();

fn load_map() -> HashMap<String, String> {
    let Ok(exe) = std::env::current_exe() else {
        return HashMap::new();
    };
    let path = exe
        .parent()
        .unwrap_or(std::path::Path::new("."))
        .join("sop_class_map.json");
    let Ok(content) = std::fs::read_to_string(&path) else {
        return HashMap::new();
    };
    serde_json::from_str(&content).unwrap_or_default()
}

/// Returns the DICOM PS3.3 chtml URL for the IOD section that defines the
/// given SOP class UID, or `None` if the map file was not found or the UID
/// is not listed in it.
///
/// The map is loaded lazily on the first call from `sop_class_map.json`
/// located in the same directory as the running executable.
pub fn sop_class_part3_url(uid: &str) -> Option<String> {
    MAP.get_or_init(load_map).get(uid).cloned()
}
