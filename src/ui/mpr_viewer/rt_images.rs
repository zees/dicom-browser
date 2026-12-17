//! The plan-referenced RT Images (DRRs) of an RT bundle tab (plan-53).
//!
//! The bundle hands the tab the RT Images its sweep located when it opens;
//! once the plan has loaded, its beams' references are resolved against them
//! into the tab's list (`refs`, plan-57 §7). Nothing loads until the MLC pane is in ROI mode on a beam that has images; then
//! that beam's images are queued in `pending_rt_image_loads`, which the app
//! drains after `show` and turns into an `rtimage_worker` run. Loaded images
//! are kept per SOP UID, so switching beams back and forth never fetches one
//! again. A failure stays with its image and is only ever an overlay note.

use std::collections::HashMap;
use std::sync::Arc;

use crate::model::{
    BundleRtImage, RtImage2d, RtImageLocations, RtPlanBeam, RtPlanImageRef, image_shown_at,
    located_plan_images, rt_image_to_iso_plane,
};

use super::MprViewer;

/// Where one RT Image's load stands.
pub enum RtImageLoad {
    Loading,
    Ready(Arc<RtImage2d>),
    Failed(String),
}

/// The bundle's RT Images on one tab.
#[derive(Default)]
pub struct RtImageState {
    /// The plan-referenced images the archive has, in plan order. Empty on
    /// every tab not opened from a bundle that has some, and until the plan
    /// has loaded.
    pub refs: Vec<BundleRtImage>,
    /// Where the bundle's archive keeps its RT Images, held until the plan
    /// arrives to resolve its references against. `None` outside a bundle.
    locations: Option<Arc<RtImageLocations>>,
    /// Load state by SOP UID; an image not in here has not been asked for.
    pub(super) loads: HashMap<String, RtImageLoad>,
    /// Images to start loading, drained by the app after `show`.
    pending: Vec<BundleRtImage>,
}

/// What the MLC pane should do about RT Images at one control point.
pub(super) enum BeamRtImage {
    /// The beam has no referenced images: nothing is drawn or said.
    None,
    Show(Arc<RtImage2d>),
    Loading,
    /// Images that match here cannot be laid into the beam's eye view.
    NotNormal,
    /// Every image of this beam failed to load; the first one's error.
    Failed(String),
    /// The beam has images, but none belongs to this control point.
    NoneAtThisAngle,
}

impl MprViewer {
    /// Give the tab the RT Images its bundle's sweep located (plan-57 §7).
    pub fn set_rt_image_locations(&mut self, locations: Arc<RtImageLocations>) {
        self.rt_images.locations = Some(locations);
    }

    /// Resolve the loaded plan's image references against the bundle's
    /// locations into the list the MLC pane loads from. A tab opened outside
    /// a bundle has no locations and keeps no images.
    pub fn resolve_plan_rt_images(&mut self, refs: &[RtPlanImageRef]) {
        let st = &mut self.rt_images;
        if let Some(locations) = &st.locations {
            st.refs = located_plan_images(refs, locations);
        }
    }

    /// The RT Images the app should start loading, once.
    pub fn take_pending_rt_image_loads(&mut self) -> Vec<BundleRtImage> {
        std::mem::take(&mut self.rt_images.pending)
    }

    /// File a finished load. Ignored for an image the tab never asked for.
    pub fn apply_rt_image_loaded(&mut self, sop_uid: &str, result: Result<RtImage2d, String>) {
        let Some(slot) = self.rt_images.loads.get_mut(sop_uid) else {
            return;
        };
        *slot = match result {
            Ok(img) => RtImageLoad::Ready(Arc::new(img)),
            Err(e) => RtImageLoad::Failed(e),
        };
    }

    /// Queue every image of beam `beam_number` not yet loaded or loading.
    pub(super) fn request_beam_rt_images(&mut self, beam_number: i32) {
        let st = &mut self.rt_images;
        for r in st.refs.iter().filter(|r| r.beam_number == beam_number) {
            if !st.loads.contains_key(&r.sop_uid) {
                st.loads.insert(r.sop_uid.clone(), RtImageLoad::Loading);
                st.pending.push(r.clone());
            }
        }
    }

    /// The image to draw at control point `cp_idx` of `beam`, or why there is
    /// none. The first in plan order wins when several qualify.
    pub(super) fn beam_rt_image(&self, beam: &RtPlanBeam, cp_idx: usize) -> BeamRtImage {
        let st = &self.rt_images;
        let mut any = false;
        let mut loading = false;
        let mut not_normal = false;
        let mut all_failed = true;
        let mut first_error: Option<&str> = None;
        for r in st.refs.iter().filter(|r| r.beam_number == beam.number) {
            any = true;
            match st.loads.get(&r.sop_uid) {
                None | Some(RtImageLoad::Loading) => {
                    loading = true;
                    all_failed = false;
                }
                Some(RtImageLoad::Failed(e)) => {
                    first_error.get_or_insert(e);
                }
                Some(RtImageLoad::Ready(img)) => {
                    all_failed = false;
                    if !image_shown_at(
                        beam,
                        cp_idx,
                        img.header.gantry_angle_deg,
                        img.header.patient_support_angle_deg,
                    ) {
                        continue;
                    }
                    if rt_image_to_iso_plane(img).is_some() {
                        return BeamRtImage::Show(Arc::clone(img));
                    }
                    not_normal = true;
                }
            }
        }
        if !any {
            BeamRtImage::None
        } else if loading {
            BeamRtImage::Loading
        } else if not_normal {
            BeamRtImage::NotNormal
        } else if all_failed {
            BeamRtImage::Failed(first_error.unwrap_or_default().to_owned())
        } else {
            BeamRtImage::NoneAtThisAngle
        }
    }
}
