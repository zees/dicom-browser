use dicom_core::Tag;

use super::AttributeRenderer;

// ---------------------------------------------------------------------------
// PixelData  (7FE0,0010)
// ---------------------------------------------------------------------------
// The actual image rendering is handled directly by `show_detail_dialog` in
// `attribute_editor.rs` (it needs an egui TextureHandle, which cannot be
// threaded through the `&str` value parameter).  This renderer's sole job is
// to appear in the registry so that `has_adapted_renderer()` returns `true`,
// enabling the "Adapted" tab for pixel-data attributes.

pub(super) struct PixelDataRenderer;

impl AttributeRenderer for PixelDataRenderer {
    fn name(&self) -> &str {
        "Pixel Data"
    }
    fn priority(&self) -> u32 {
        20
    }
    fn matches(&self, _tag: &Tag, keyword: &str, _vr: &str) -> bool {
        keyword == "PixelData"
    }
    fn render(
        &self,
        ui: &mut egui::Ui,
        _value: &str,
        _multiplicity: u32,
        _ctx: &super::RenderContext,
    ) {
        // Should not normally be reached — show_detail_dialog intercepts first.
        ui.label(egui::RichText::new("Image rendered in adapted view.").italics());
    }
}

// ---------------------------------------------------------------------------
// Raw renderer – always matches, priority 0 (fallback)
// ---------------------------------------------------------------------------

pub struct RawRenderer;

impl AttributeRenderer for RawRenderer {
    fn name(&self) -> &str {
        "Raw"
    }
    fn priority(&self) -> u32 {
        0
    }
    fn matches(&self, _tag: &Tag, _keyword: &str, _vr: &str) -> bool {
        true
    }

    fn render(
        &self,
        ui: &mut egui::Ui,
        value: &str,
        _multiplicity: u32,
        _ctx: &super::RenderContext,
    ) {
        let mut v = value.to_owned();
        ui.add(
            egui::TextEdit::multiline(&mut v)
                .desired_width(f32::INFINITY)
                .font(egui::TextStyle::Monospace),
        );
    }
}
