//! Alternate background image sets (plan-52): the image underneath the
//! structures, dose and plan can be swapped for another image set registered
//! to the native one. Overlays stay on the reference grid; the alternate volume
//! is resliced onto it through `to_ref_inv`.
//!
//! Two sources fill `alt_bases`:
//!
//! * **KOS** tabs build every set eagerly; they arrive `Ready`.
//! * **RT bundle** tabs list the image sets of the Patient Overview's
//!   registration tree that holds the bundle's CT. These are `on_demand`: one
//!   loads only when selected, and at most one alternate volume is kept per
//!   tab. The viewer cannot spawn workers, so a selection records
//!   `pending_base_load` and the app drains it after `show`.
//!
//! Sets are addressed by series UID across list rebuilds; only the selection
//! (`selected_base`) is an index into `alt_bases`, and it is re-derived from
//! the series UID whenever the list changes.

use std::sync::Arc;

use crate::model::ImageVolume;

use super::MprViewer;
use super::slice_extraction::BaseOverrideParams;

/// Where an alternate set's volume is.
pub enum BaseSetState {
    NotLoaded,
    Loading,
    Ready {
        volume: Arc<ImageVolume>,
        iop: [f32; 6],
        wc: f64,
        ww: f64,
    },
    /// Loading failed, with the reason (hover text).
    Failed(String),
}

/// An alternate background image set that can be swapped in behind the fixed
/// overlays. Displayed by reslicing its volume onto the reference grid through
/// `to_ref_inv` (reference-patient → this-set-patient).
pub struct BaseImageSet {
    pub label: String,
    /// Empty for KOS sets that never needed one.
    pub series_uid: String,
    pub study_uid: String,
    /// Indentation in the selector (registration tree depth).
    pub depth: usize,
    /// `(key, value)` rows the Images pane shows for the selected set.
    pub details: Vec<(String, String)>,
    pub to_ref_inv: [[f32; 4]; 4],
    /// Why the set cannot be placed under the overlays; the selector shows it
    /// disabled with this as hover text. `None` = placeable.
    pub unplaceable: Option<String>,
    /// Loaded only when selected, and dropped when another set is (bundles).
    pub on_demand: bool,
    pub state: BaseSetState,
}

impl BaseImageSet {
    pub fn placeable(&self) -> bool {
        self.unplaceable.is_none()
    }
}

/// A loaded alternate volume, as the load worker reports it.
pub struct LoadedBaseSet {
    pub volume: ImageVolume,
    pub iop: [f32; 6],
    pub wc: f64,
    pub ww: f64,
}

/// What the Images pane says about an RT bundle tab's candidate list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundleImageSetsStatus {
    /// No Patient Overview is open for this patient and source.
    NoOverview,
    /// The overview is still reading series or registrations.
    Scanning,
    /// The overview's registrations have been read; `alt_bases` holds the
    /// result (possibly empty: no registrations for this image set).
    Listed,
}

/// A bundle tab's link to the Patient Overview that supplies its image sets.
#[derive(Debug, Clone, Copy)]
pub struct BundleImageSets {
    /// Browser tab the bundle (and its overview) was opened from.
    pub browser_id: u64,
    pub status: BundleImageSetsStatus,
}

/// `(study UID, series UID)` of a set to load.
pub type BaseSetLoadRequest = (String, String);

impl MprViewer {
    /// Attach the alternate background image sets for this tab (KOS). Resets
    /// the selection to the native volume.
    pub fn set_alt_base_sets(&mut self, sets: Vec<BaseImageSet>) {
        self.alt_bases = sets;
        self.selected_base = 0;
        self.base_select_pending = None;
    }

    /// Replace an RT bundle tab's candidate list (plan-52). Keeps the load
    /// state and the selection of every set still listed, by series UID; if
    /// the displayed set has gone, the view falls back to the native volume.
    pub fn update_bundle_image_sets(&mut self, sets: Vec<BaseImageSet>) {
        let displayed = self.displayed_base_series().map(str::to_owned);
        let mut old: Vec<BaseImageSet> = std::mem::take(&mut self.alt_bases);
        self.alt_bases = sets
            .into_iter()
            .map(|mut set| {
                if let Some(i) = old.iter().position(|o| o.series_uid == set.series_uid) {
                    let prev = old.swap_remove(i);
                    // A transform change (a REG re-read) keeps the volume: it is
                    // in the set's own frame and resliced at draw time.
                    set.state = prev.state;
                }
                set
            })
            .collect();

        let still_shown = displayed
            .and_then(|uid| self.base_index_of(&uid))
            .filter(|&idx| self.alt_bases[idx - 1].placeable());
        match still_shown {
            Some(idx) => self.selected_base = idx,
            None => {
                self.selected_base = 0;
                self.restore_native_wl();
            }
        }
        if let Some(uid) = self.base_select_pending.clone()
            && self.base_index_of(&uid).is_none()
        {
            self.base_select_pending = None;
        }
        // Workspace restore: select the saved set once it is listed.
        if let Some(uid) = self.pending_base_selection.clone()
            && let Some(idx) = self.base_index_of(&uid)
        {
            self.pending_base_selection = None;
            self.select_base(idx);
        }
        self.invalidate_viewports();
    }

    /// Switch the background to base index `idx` (0 = native volume, `k` =
    /// `alt_bases[k-1]`). Overlays and the reference grid are unchanged; only
    /// the background pixels and window/level swap. Unplaceable sets are
    /// ignored. An on-demand set that is not loaded starts loading, and the view
    /// stays where it is until it is ready.
    pub fn select_base(&mut self, idx: usize) {
        if idx == 0 {
            self.base_select_pending = None;
            self.switch_base(0);
            return;
        }
        let Some(alt) = self.alt_bases.get_mut(idx - 1) else {
            return;
        };
        if !alt.placeable() {
            return;
        }
        match alt.state {
            BaseSetState::Ready { .. } => {
                self.base_select_pending = None;
                self.switch_base(idx);
                self.drop_other_on_demand(idx);
            }
            BaseSetState::Loading => {
                self.base_select_pending = Some(alt.series_uid.clone());
            }
            BaseSetState::NotLoaded | BaseSetState::Failed(_) => {
                alt.state = BaseSetState::Loading;
                let uid = alt.series_uid.clone();
                self.pending_base_load = Some((alt.study_uid.clone(), uid.clone()));
                self.base_select_pending = Some(uid.clone());
                // At most one load in flight: an earlier one's result is
                // dropped when it finds its entry no longer `Loading`.
                for (i, other) in self.alt_bases.iter_mut().enumerate() {
                    if i + 1 != idx && matches!(other.state, BaseSetState::Loading) {
                        other.state = BaseSetState::NotLoaded;
                    }
                }
            }
        }
    }

    /// The set the app should start loading, if a selection asked for one.
    pub fn take_pending_base_load(&mut self) -> Option<BaseSetLoadRequest> {
        self.pending_base_load.take()
    }

    /// A load worker finished. Applied only while the set is still listed and
    /// `Loading`; otherwise the user moved on and the result is dropped.
    /// Returns the failure reason when the load failed and was applied, so the
    /// app can show it in the status line.
    pub fn apply_base_set_loaded(
        &mut self,
        series_uid: &str,
        result: Result<LoadedBaseSet, String>,
    ) -> Option<Result<(), String>> {
        let idx = self.base_index_of(series_uid)?;
        let set = &mut self.alt_bases[idx - 1];
        if !matches!(set.state, BaseSetState::Loading) {
            return None;
        }
        let wanted = self.base_select_pending.as_deref() == Some(series_uid);
        match result {
            Err(e) => {
                set.state = BaseSetState::Failed(e.clone());
                if wanted {
                    self.base_select_pending = None;
                }
                Some(Err(e))
            }
            Ok(loaded) => {
                set.state = BaseSetState::Ready {
                    volume: Arc::new(loaded.volume),
                    iop: loaded.iop,
                    wc: loaded.wc,
                    ww: loaded.ww,
                };
                if wanted {
                    self.base_select_pending = None;
                    self.switch_base(idx);
                    self.drop_other_on_demand(idx);
                } else if self.selected_base != 0 && self.selected_base != idx {
                    // Another alternate is on screen: keep only that one.
                    self.alt_bases[idx - 1].state = BaseSetState::NotLoaded;
                } else {
                    // Native on screen: keep the newest load, ready to switch to.
                    self.drop_other_on_demand(idx);
                }
                Some(Ok(()))
            }
        }
    }

    /// Series UID of the set waiting to be shown once it has loaded.
    pub fn base_select_pending(&self) -> Option<&str> {
        self.base_select_pending.as_deref()
    }

    /// Select a workspace-saved set, or hold it until the candidate list
    /// contains it.
    pub fn set_pending_base_selection(&mut self, series_uid: Option<String>) {
        match series_uid
            .as_deref()
            .and_then(|uid| self.base_index_of(uid))
        {
            Some(idx) => {
                self.pending_base_selection = None;
                self.select_base(idx);
            }
            None => self.pending_base_selection = series_uid,
        }
    }

    /// Series UID of the alternate on screen, `None` for the native volume.
    pub fn displayed_base_series(&self) -> Option<&str> {
        (self.selected_base > 0)
            .then(|| self.alt_bases.get(self.selected_base - 1))
            .flatten()
            .map(|b| b.series_uid.as_str())
    }

    /// The alternate on screen, `None` for the native volume.
    pub(super) fn displayed_base(&self) -> Option<&BaseImageSet> {
        (self.selected_base > 0)
            .then(|| self.alt_bases.get(self.selected_base - 1))
            .flatten()
    }

    /// Base index (1-based) of the set with this series UID.
    fn base_index_of(&self, series_uid: &str) -> Option<usize> {
        self.alt_bases
            .iter()
            .position(|b| !b.series_uid.is_empty() && b.series_uid == series_uid)
            .map(|i| i + 1)
    }

    /// Put base `idx` on screen and swap window/level. `idx` must be native or
    /// a `Ready` set.
    fn switch_base(&mut self, idx: usize) {
        if idx == self.selected_base {
            return;
        }
        if idx == 0 {
            self.restore_native_wl();
        } else {
            let BaseSetState::Ready { wc, ww, .. } = self.alt_bases[idx - 1].state else {
                return;
            };
            // Save the (possibly user-adjusted) native W/L of the MPR views and
            // of the MLC view's image before leaving it.
            if self.selected_base == 0 {
                self.native_wl = Some((
                    (self.window_center, self.window_width),
                    (self.bev_state.window_center, self.bev_state.window_width),
                ));
            }
            self.window_center = wc;
            self.window_width = ww;
            self.bev_state.window_center = wc;
            self.bev_state.window_width = ww;
        }
        self.selected_base = idx;
        self.invalidate_viewports();
    }

    fn restore_native_wl(&mut self) {
        if let Some(((wc, ww), (bev_wc, bev_ww))) = self.native_wl.take() {
            self.window_center = wc;
            self.window_width = ww;
            self.bev_state.window_center = bev_wc;
            self.bev_state.window_width = bev_ww;
        }
    }

    /// The displayed alternate as the slice renderers take it: `None` for the
    /// native volume, an unplaceable set or one not loaded.
    pub(super) fn base_override_params(&self) -> Option<BaseOverrideParams> {
        let b = self.displayed_base().filter(|b| b.placeable())?;
        match &b.state {
            BaseSetState::Ready { volume, iop, .. } => Some(BaseOverrideParams {
                volume: Arc::clone(volume),
                iop: *iop,
                matrix_inv: b.to_ref_inv,
            }),
            _ => None,
        }
    }

    /// Keep at most one on-demand alternate in memory: the one at `keep`.
    fn drop_other_on_demand(&mut self, keep: usize) {
        for (i, set) in self.alt_bases.iter_mut().enumerate() {
            if i + 1 != keep && set.on_demand && matches!(set.state, BaseSetState::Ready { .. }) {
                set.state = BaseSetState::NotLoaded;
            }
        }
    }

    /// Re-render everything that draws the background: the three viewports
    /// and the MLC view's beam-plane image.
    fn invalidate_viewports(&mut self) {
        for vp in &mut self.viewports {
            vp.invalidate();
        }
        self.bev_state.invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::matrix4::identity4;
    use crate::ui::mpr_viewer::PatientInfo;

    fn set(uid: &str) -> BaseImageSet {
        BaseImageSet {
            label: uid.to_owned(),
            series_uid: uid.to_owned(),
            study_uid: "ST".to_owned(),
            depth: 1,
            details: Vec::new(),
            to_ref_inv: identity4(),
            unplaceable: None,
            on_demand: true,
            state: BaseSetState::NotLoaded,
        }
    }

    fn loaded(wc: f64) -> Result<LoadedBaseSet, String> {
        Ok(LoadedBaseSet {
            volume: ImageVolume {
                data: ndarray::Array3::zeros((1, 1, 1)),
                spacing: (1.0, 1.0, 1.0),
                origin: [0.0; 3],
                iop: None,
                modality: Some("MR".to_owned()),
                slice_source: None,
                mr: None,
            },
            iop: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0],
            wc,
            ww: 100.0,
        })
    }

    fn viewer(uids: &[&str]) -> MprViewer {
        let mut v = MprViewer::new(PatientInfo::default());
        v.window_center = 40.0;
        v.window_width = 400.0;
        v.update_bundle_image_sets(uids.iter().map(|u| set(u)).collect());
        v
    }

    fn is_ready(v: &MprViewer, i: usize) -> bool {
        matches!(v.alt_bases[i].state, BaseSetState::Ready { .. })
    }

    #[test]
    fn selecting_an_unloaded_set_loads_it_and_switches_when_ready() {
        let mut v = viewer(&["mr", "cbct"]);
        v.select_base(1);
        assert_eq!(v.selected_base, 0, "the view waits for the volume");
        assert_eq!(
            v.take_pending_base_load(),
            Some(("ST".to_owned(), "mr".to_owned()))
        );
        assert!(v.take_pending_base_load().is_none(), "drained once");

        assert_eq!(v.apply_base_set_loaded("mr", loaded(7.0)), Some(Ok(())));
        assert_eq!(v.selected_base, 1);
        assert_eq!(v.window_center, 7.0);
        assert_eq!(
            v.bev_state.window_center, 7.0,
            "the MLC view's image follows"
        );
        assert!(v.base_override_params().is_some());

        v.select_base(0);
        assert_eq!(v.window_center, 40.0, "native W/L returns");
        assert_eq!(v.bev_state.window_center, 40.0);
        assert!(v.base_override_params().is_none());
        assert!(is_ready(&v, 0), "back to native keeps the loaded set");
    }

    #[test]
    fn only_one_alternate_stays_in_memory() {
        let mut v = viewer(&["mr", "cbct"]);
        v.select_base(1);
        v.apply_base_set_loaded("mr", loaded(7.0));
        v.select_base(2);
        assert_eq!(v.selected_base, 1, "the MR stays up while the CBCT loads");
        v.apply_base_set_loaded("cbct", loaded(9.0));
        assert_eq!(v.selected_base, 2);
        assert!(!is_ready(&v, 0), "the MR was dropped");
        assert_eq!(v.window_center, 9.0);
        v.select_base(0);
        assert_eq!(v.window_center, 40.0);
    }

    #[test]
    fn a_result_the_user_moved_on_from_is_dropped() {
        let mut v = viewer(&["mr", "cbct"]);
        v.select_base(1);
        v.select_base(2); // the MR load is abandoned
        assert!(v.apply_base_set_loaded("mr", loaded(7.0)).is_none());
        assert!(v.apply_base_set_loaded("gone", loaded(7.0)).is_none());
        assert_eq!(v.selected_base, 0);
    }

    #[test]
    fn a_failed_load_keeps_the_native_view() {
        let mut v = viewer(&["mr"]);
        v.select_base(1);
        assert_eq!(
            v.apply_base_set_loaded("mr", Err("no pixels".to_owned())),
            Some(Err("no pixels".to_owned()))
        );
        assert_eq!(v.selected_base, 0);
        assert!(v.base_select_pending().is_none());
        assert!(matches!(v.alt_bases[0].state, BaseSetState::Failed(_)));
    }

    #[test]
    fn a_rebuild_keeps_state_and_selection_by_series_uid() {
        let mut v = viewer(&["mr", "cbct"]);
        v.select_base(2);
        v.apply_base_set_loaded("cbct", loaded(9.0));
        // A new set arrives in front; the CBCT moves to index 3.
        v.update_bundle_image_sets(vec![set("pet"), set("mr"), set("cbct")]);
        assert_eq!(v.selected_base, 3);
        assert!(is_ready(&v, 2));
        assert_eq!(v.window_center, 9.0);

        // The CBCT vanishes: back to native, with its W/L.
        v.update_bundle_image_sets(vec![set("mr")]);
        assert_eq!(v.selected_base, 0);
        assert_eq!(v.window_center, 40.0);
    }

    #[test]
    fn unplaceable_sets_cannot_be_selected() {
        let mut v = MprViewer::new(PatientInfo::default());
        let mut s = set("mr");
        s.unplaceable = Some("deformable".to_owned());
        v.update_bundle_image_sets(vec![s]);
        v.select_base(1);
        assert!(v.take_pending_base_load().is_none());
        assert_eq!(v.selected_base, 0);
    }

    #[test]
    fn a_saved_selection_waits_for_the_list() {
        let mut v = MprViewer::new(PatientInfo::default());
        v.set_pending_base_selection(Some("mr".to_owned()));
        assert!(v.take_pending_base_load().is_none());
        v.update_bundle_image_sets(vec![set("ct2"), set("mr")]);
        assert_eq!(
            v.take_pending_base_load(),
            Some(("ST".to_owned(), "mr".to_owned()))
        );
    }
}
