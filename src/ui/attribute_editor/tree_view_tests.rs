//! The tree's scroll-to-search-hit: a hit in a row the table culled must not
//! turn the scroll offset into NaN (which egui never recovers from and eframe
//! persists to `app.ron`, leaving the tree blank in every later session).

use super::AttributeEditorDialog;
use super::tree_view::{LaidOutRows, row_scroll_target};
use dicom_core::value::DataSetSequence;
use dicom_core::{DataElement, PrimitiveValue, Tag, VR};
use dicom_dictionary_std::tags;
use dicom_object::{DefaultDicomObject, FileMetaTableBuilder, InMemDicomObject};
use egui::{Rect, pos2, vec2};

const KO: &str = "1.2.840.10008.5.1.4.1.1.88.59";

/// A KO-like instance: `n` flat attributes, then evidence nested three deep
/// (study → series → referenced SOPs), all sequences collapsed.
fn ko(n: u16) -> DefaultDicomObject {
    let mut obj = InMemDicomObject::new_empty();
    obj.put(DataElement::new(
        tags::SOP_CLASS_UID,
        VR::UI,
        PrimitiveValue::from(KO),
    ));
    obj.put(DataElement::new(
        tags::SOP_INSTANCE_UID,
        VR::UI,
        PrimitiveValue::from("1.2.3.1"),
    ));
    for i in 0..n {
        obj.put(DataElement::new(
            Tag(0x0011, 0x1000 + i),
            VR::LO,
            PrimitiveValue::from(format!("value {i}")),
        ));
    }
    let sop = |k: u16| {
        InMemDicomObject::from_element_iter([
            DataElement::new(
                tags::REFERENCED_SOP_CLASS_UID,
                VR::UI,
                PrimitiveValue::from("1.2.840.10008.5.1.4.1.1.2"),
            ),
            DataElement::new(
                tags::REFERENCED_SOP_INSTANCE_UID,
                VR::UI,
                PrimitiveValue::from(format!("1.2.3.{k}")),
            ),
        ])
    };
    let series: Vec<_> = (0..3u16)
        .map(|s| {
            InMemDicomObject::from_element_iter([
                DataElement::new(
                    tags::SERIES_INSTANCE_UID,
                    VR::UI,
                    PrimitiveValue::from(format!("1.9.{s}")),
                ),
                DataElement::new(
                    tags::REFERENCED_SOP_SEQUENCE,
                    VR::SQ,
                    DataSetSequence::from((0..25).map(|k| sop(s * 100 + k)).collect::<Vec<_>>()),
                ),
            ])
        })
        .collect();
    let study = InMemDicomObject::from_element_iter([
        DataElement::new(
            tags::STUDY_INSTANCE_UID,
            VR::UI,
            PrimitiveValue::from("1.8"),
        ),
        DataElement::new(
            tags::REFERENCED_SERIES_SEQUENCE,
            VR::SQ,
            DataSetSequence::from(series),
        ),
    ]);
    obj.put(DataElement::new(
        tags::CURRENT_REQUESTED_PROCEDURE_EVIDENCE_SEQUENCE,
        VR::SQ,
        DataSetSequence::from(vec![study]),
    ));
    obj.with_meta(
        FileMetaTableBuilder::new()
            .media_storage_sop_class_uid(KO)
            .media_storage_sop_instance_uid("1.2.3.1")
            .transfer_syntax("1.2.840.10008.1.2.1"),
    )
    .expect("meta table should build")
}

struct Harness {
    ctx: egui::Context,
    time: f64,
}

impl Harness {
    /// One 60 fps frame of the viewer in a 1200×800 window; returns the
    /// tree's scroll offset after it.
    fn frame(&mut self, dlg: &mut AttributeEditorDialog) -> egui::Vec2 {
        self.time += 1.0 / 60.0;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 800.0))),
            time: Some(self.time),
            ..Default::default()
        };
        let mut out = self.ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                dlg.show_inline(ui);
            });
        });
        out.textures_delta.clear();
        dlg.last_tree_offset.expect("the tree was drawn")
    }
}

#[test]
fn search_hits_in_collapsed_sequences_keep_the_scroll_offset_finite() {
    let mut h = Harness {
        ctx: egui::Context::default(),
        time: 0.0,
    };
    let mut dlg = AttributeEditorDialog::default();
    dlg.view_object(ko(80));
    h.frame(&mut dlg);

    // Typed one key per frame: "1155" first matches far below the view,
    // inside sequences the search has just expanded.
    for k in 1..=4 {
        dlg.search_text = "1155"[..k].into();
        dlg.rebuild_search();
        let offset = h.frame(&mut dlg);
        assert!(
            offset.is_finite(),
            "offset {offset:?} after typing {:?}",
            &"1155"[..k]
        );
    }
    for hop in 0..12 {
        dlg.navigate_search(1);
        let offset = h.frame(&mut dlg);
        assert!(offset.is_finite(), "offset {offset:?} after F3 #{hop}");
    }
    let mut offset = egui::Vec2::ZERO;
    for _ in 0..30 {
        offset = h.frame(&mut dlg);
        assert!(offset.is_finite(), "offset {offset:?} while settling");
    }
    // The hit is below the first screen: the tree did scroll to it.
    assert!(
        offset.y > 0.0,
        "the tree should have scrolled to the hit, offset {offset:?}"
    );
}

fn row(y: f32) -> Rect {
    Rect::from_min_size(pos2(8.0, y), vec2(1000.0, 20.0))
}

#[test]
fn a_laid_out_row_scrolls_to_its_own_rect() {
    let mut laid = LaidOutRows::default();
    laid.note(3, row(100.0));
    assert_eq!(
        row_scroll_target(3, Some(row(100.0)), &laid, 23.0),
        Some(row(100.0))
    );
}

#[test]
fn a_culled_row_is_placed_from_the_measured_pitch() {
    let mut laid = LaidOutRows::default();
    laid.note(10, Rect::NOTHING);
    laid.note(11, row(56.0));
    laid.note(12, row(80.0));
    // Below the laid-out rows and above them, at 24 px per row.
    assert_eq!(
        row_scroll_target(50, Some(Rect::NOTHING), &laid, 23.0),
        Some(row(56.0 + 39.0 * 24.0))
    );
    assert_eq!(
        row_scroll_target(1, None, &laid, 23.0),
        Some(row(56.0 - 10.0 * 24.0))
    );
}

#[test]
fn without_a_measured_pitch_the_fallback_is_used() {
    let mut laid = LaidOutRows::default();
    laid.note(0, row(56.0));
    assert_eq!(
        row_scroll_target(4, Some(Rect::NOTHING), &laid, 23.0),
        Some(row(56.0 + 4.0 * 23.0))
    );
}

#[test]
fn nothing_laid_out_means_no_scroll() {
    let laid = LaidOutRows::default();
    assert_eq!(row_scroll_target(4, Some(Rect::NOTHING), &laid, 23.0), None);
}
