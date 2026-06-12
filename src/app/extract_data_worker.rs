use std::sync::Arc;

use dicom_core::Tag;
use dicom_core::value::Value as DicomValue;
use dicom_object::{OpenFileOptions};
use dicom_object::file::ReadPreamble;

use crate::backend::DicomBackend;
use crate::ui::extract_data_results::ExtractRow;

// ---------------------------------------------------------------------------
// Scope input for the worker
// ---------------------------------------------------------------------------

pub enum ScopeRequest {
    Series { study_uid: String, series_uid: String },
    Study { study_uid: String },
}

// ---------------------------------------------------------------------------
// Tag string parser: "(GGGG,EEEE)" → Tag
// ---------------------------------------------------------------------------

pub fn parse_tag_string(s: &str) -> Option<Tag> {
    let inner = s.trim().trim_start_matches('(').trim_end_matches(')');
    let mut parts = inner.splitn(2, ',');
    let group = u16::from_str_radix(parts.next()?.trim(), 16).ok()?;
    let element = u16::from_str_radix(parts.next()?.trim(), 16).ok()?;
    Some(Tag(group, element))
}

// ---------------------------------------------------------------------------
// Main worker function – runs on a background thread
// ---------------------------------------------------------------------------

pub fn run_extraction(
    backend: Arc<dyn DicomBackend>,
    scope: ScopeRequest,
    tags: Vec<Option<Tag>>,
    tx: std::sync::mpsc::Sender<Result<Vec<ExtractRow>, String>>,
    ctx: egui::Context,
) {
    let series_pairs: Vec<(String, String)> = match scope {
        ScopeRequest::Series { study_uid, series_uid } => vec![(study_uid, series_uid)],
        ScopeRequest::Study { study_uid } => {
            match backend.query_series(&study_uid) {
                Ok(series) => series
                    .into_iter()
                    .map(|s| (study_uid.clone(), s.series_instance_uid))
                    .collect(),
                Err(e) => {
                    let _ = tx.send(Err(format!("Failed to query series: {e}")));
                    ctx.request_repaint();
                    return;
                }
            }
        }
    };

    let mut rows: Vec<ExtractRow> = Vec::new();

    for (study_uid, series_uid) in &series_pairs {
        let instances = match backend.query_instances(study_uid, series_uid, "") {
            Ok(insts) => insts,
            Err(e) => {
                let _ = tx.send(Err(format!("Failed to query instances: {e}")));
                ctx.request_repaint();
                return;
            }
        };

        for instance in &instances {
            let path = match backend.get_instance(
                study_uid,
                series_uid,
                &instance.sop_instance_uid,
                &instance.sop_class_uid,
            ) {
                Ok(p) => p,
                Err(e) => {
                    log::warn!(
                        "extract_data: get_instance failed for {}: {e}",
                        instance.sop_instance_uid
                    );
                    continue;
                }
            };

            let filename = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());

            let values = extract_tags_from_file(&path, &tags);
            rows.push(ExtractRow { filename, values });
        }
    }

    let _ = tx.send(Ok(rows));
    ctx.request_repaint();
}

// ---------------------------------------------------------------------------
// Per-file extraction helpers
// ---------------------------------------------------------------------------

fn extract_tags_from_file(path: &std::path::Path, tags: &[Option<Tag>]) -> Vec<String> {
    let obj = match OpenFileOptions::new()
        .read_preamble(ReadPreamble::Auto)
        .open_file(path)
    {
        Ok(o) => o,
        Err(_) => return tags.iter().map(|_| String::new()).collect(),
    };

    tags.iter()
        .map(|opt_tag| match opt_tag {
            Some(tag) => extract_single_tag(&obj, *tag),
            None => String::new(),
        })
        .collect()
}

fn extract_single_tag(obj: &dicom_object::DefaultDicomObject, tag: Tag) -> String {
    match obj.element(tag) {
        Ok(elem) => match elem.value() {
            DicomValue::Primitive(pv) => pv.to_str().into_owned(),
            DicomValue::Sequence(_) => "[SQ]".to_owned(),
            _ => "[binary]".to_owned(),
        },
        Err(_) => String::new(),
    }
}
