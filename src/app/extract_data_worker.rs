use std::sync::Arc;

use dicom_core::Tag;
use dicom_core::value::Value as DicomValue;

use crate::backend::{DicomBackend, RetrieveRef};
use crate::model::extract_data::ExtractRow;

// ---------------------------------------------------------------------------
// Scope input for the worker
// ---------------------------------------------------------------------------

pub enum ScopeRequest {
    Series {
        study_uid: String,
        series_uid: String,
    },
    Study {
        study_uid: String,
    },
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
        ScopeRequest::Series {
            study_uid,
            series_uid,
        } => vec![(study_uid, series_uid)],
        ScopeRequest::Study { study_uid } => match backend.query_series(&study_uid) {
            Ok(series) => series
                .into_iter()
                .map(|s| (study_uid.clone(), s.series_instance_uid))
                .collect(),
            Err(e) => {
                let _ = tx.send(Err(format!("Failed to query series: {e}")));
                ctx.request_repaint();
                return;
            }
        },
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

        // One batch per series (plan-32 §4). Rows are collected with their
        // batch index and sorted afterwards, because the row order is shown to
        // the user and must not depend on which retrieval finished first.
        let items: Vec<RetrieveRef> = instances
            .iter()
            .map(|inst| {
                RetrieveRef::new(
                    study_uid,
                    series_uid,
                    &inst.sop_instance_uid,
                    &inst.sop_class_uid,
                )
            })
            .collect();

        let mut series_rows: Vec<(usize, ExtractRow)> = Vec::with_capacity(items.len());
        if let Err(e) = backend.get_instance_objects(&items, None, &mut |out| match out.object {
            Ok(obj) => {
                let filename = format!("{}.dcm", out.item.sop_uid);
                let values = extract_tags_from_object(&obj, &tags);
                series_rows.push((out.index, ExtractRow { filename, values }));
            }
            Err(e) => log::warn!(
                "extract_data: retrieve failed for {}: {e}",
                out.item.sop_uid
            ),
        }) {
            log::warn!("extract_data: batch retrieval failed for series {series_uid}: {e}");
        }
        series_rows.sort_by_key(|(index, _)| *index);
        rows.extend(series_rows.into_iter().map(|(_, row)| row));
    }

    let _ = tx.send(Ok(rows));
    ctx.request_repaint();
}

// ---------------------------------------------------------------------------
// Per-file extraction helpers
// ---------------------------------------------------------------------------

fn extract_tags_from_object(
    obj: &dicom_object::DefaultDicomObject,
    tags: &[Option<Tag>],
) -> Vec<String> {
    tags.iter()
        .map(|opt_tag| match opt_tag {
            Some(tag) => extract_single_tag(obj, *tag),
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
