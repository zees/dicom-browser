use dicom_core::Tag;

mod contour;
mod datetime;
mod geometry;
mod person_name;
mod special;

pub use special::RawRenderer;

use contour::ContourDataRenderer;
use datetime::{DaRenderer, DtRenderer, TmRenderer};
use geometry::{FrameOfReferenceTransformationMatrixRenderer, ImageOrientationPatientRenderer};
use person_name::PnRenderer;
use special::PixelDataRenderer;

// ---------------------------------------------------------------------------
// Trait
// ---------------------------------------------------------------------------

/// A renderer knows whether it applies to a DICOM attribute and draws an
/// adapted (human-readable) view of the raw value into an egui `Ui`.
///
/// # Extension points
///
/// Implement this trait and register an instance with [`RendererRegistry::register`]
/// to plug in a new adapted view.  Match criteria (in decreasing priority):
///
/// | Priority tier | Example use case |
/// |---------------|-----------------|
/// | 30            | Exact tag `(group, element)` |
/// | 20            | Keyword contains a substring (e.g. `"Point"` → x/y/z display) |
/// | 10            | VR-based (e.g. `"PN"`, `"DT"`) |
/// |  0            | Fallback / raw display |
pub trait AttributeRenderer: Send + Sync {
    /// Human-readable name for this renderer (shown in the detail dialog).
    #[allow(dead_code)]
    fn name(&self) -> &str;

    /// Priority — higher wins when multiple renderers match.
    fn priority(&self) -> u32;

    /// Returns `true` if this renderer can handle the given attribute.
    fn matches(&self, tag: &Tag, keyword: &str, vr: &str) -> bool;

    /// Draw the adapted view into `ui`.
    ///
    /// `value` is the full, untruncated raw DICOM string.
    /// `multiplicity` is the VM (value multiplicity) count.
    /// `ctx` describes where the attribute sits in the dataset.
    fn render(&self, ui: &mut egui::Ui, value: &str, multiplicity: u32, ctx: &RenderContext);
}

/// Where a rendered attribute sits in the dataset, for renderers whose view
/// depends on sibling attributes of an enclosing sequence item (e.g. a
/// contour's ROIDisplayColor).
#[derive(Debug, Clone, Default)]
pub struct RenderContext {
    /// Primitive `(tag, display value)` pairs of each enclosing sequence item,
    /// innermost item first.  Empty for a top-level attribute.
    pub enclosing_items: Vec<Vec<(Tag, String)>>,
}

impl RenderContext {
    /// Value of `tag` in the nearest enclosing item that defines it.
    pub fn enclosing_value(&self, tag: Tag) -> Option<&str> {
        self.enclosing_items.iter().find_map(|item| {
            item.iter()
                .find(|(t, _)| *t == tag)
                .map(|(_, v)| v.as_str())
        })
    }
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

/// Holds all registered renderers, sorted by descending priority.
pub struct RendererRegistry {
    renderers: Vec<Box<dyn AttributeRenderer>>,
}

impl RendererRegistry {
    /// Build the default registry with all built-in renderers pre-registered.
    pub fn new() -> Self {
        let mut r = Self {
            renderers: Vec::new(),
        };
        r.register(Box::new(PnRenderer));
        r.register(Box::new(DtRenderer));
        r.register(Box::new(DaRenderer));
        r.register(Box::new(TmRenderer));
        r.register(Box::new(ImageOrientationPatientRenderer));
        r.register(Box::new(FrameOfReferenceTransformationMatrixRenderer));
        r.register(Box::new(ContourDataRenderer));
        r.register(Box::new(PixelDataRenderer));
        r.register(Box::new(RawRenderer));
        r
    }

    /// Register an additional renderer.
    /// The registry re-sorts by priority after insertion.
    pub fn register(&mut self, renderer: Box<dyn AttributeRenderer>) {
        self.renderers.push(renderer);
        self.renderers
            .sort_by_key(|b| std::cmp::Reverse(b.priority()));
    }

    /// Find the highest-priority renderer that matches the attribute.
    ///
    /// When the registry was created via [`RendererRegistry::new`] this always
    /// returns `Some` (at minimum the `RawRenderer` fallback).
    pub fn find(&self, tag: &Tag, keyword: &str, vr: &str) -> Option<&dyn AttributeRenderer> {
        self.renderers
            .iter()
            .find(|r| r.matches(tag, keyword, vr))
            .map(|r| r.as_ref())
    }

    /// Whether a non-fallback (priority > 0) renderer exists for this attribute.
    pub fn has_adapted_renderer(&self, tag: &Tag, keyword: &str, vr: &str) -> bool {
        self.renderers
            .iter()
            .any(|r| r.priority() > 0 && r.matches(tag, keyword, vr))
    }
}

impl Default for RendererRegistry {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Internal helper
// ---------------------------------------------------------------------------

fn label_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.strong(label);
    ui.label(value);
    ui.end_row();
}
