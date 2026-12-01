//! The RT structures of an [`MprViewer`](super::MprViewer) and everything kept
//! per structure.
//!
//! INVARIANT: structure index `i` is identity. `items[i]` and `state[i]`
//! describe the same structure, as do the mask cache's `per_structure[i]`, the
//! DVH caches (`DvhState`) and every other index-keyed holder. The type keeps
//! `items` and `state` the same length and order: [`StructureSet::replace`] is
//! the only way to change either, and nothing hands out a `&mut` slice, so a
//! caller cannot sort, swap, filter or resize them. UI grouping and sorting
//! stay display-only and address structures by the stored index.

use std::ops::{Index, IndexMut};
use std::sync::mpsc;

use crate::model::Structure3D;

use super::types::{StructureBuildMsg, StructureMaskCache};

/// Per-structure viewer state, parallel to the structures themselves.
#[derive(Clone, Default)]
pub(super) struct StructureState {
    /// The user toggled visibility, so auto-deferral and auto-activation
    /// leave it alone.
    pub(super) visibility_touched: bool,
    /// Estimated too large to build automatically; shown only on request.
    pub(super) deferred_large: bool,
    /// Volume of the built mesh; `None` until the mesh is built.
    pub(super) volume_mm3: Option<f32>,
    /// Shown as soon as its mesh is built (unless the user touched it first).
    pub(super) auto_activate_pending: bool,
    /// Include in the DVH. Independent of MPR visibility, so the DVH pane can
    /// show a curated subset (targets + OARs) without also forcing them all
    /// to be drawn over the slice images.
    pub(super) dvh_selected: bool,
}

#[derive(Default)]
pub(super) struct StructureSet {
    items: Vec<Structure3D>,
    state: Vec<StructureState>,
    /// `false` until the first `ensure_structure_masks` pass sets every
    /// `dvh_selected` by mirroring the post-deferral visibility. Later passes
    /// leave the user's choices alone.
    pub(super) dvh_selection_initialized: bool,
    /// Meshes by structure index, built in the background.
    pub(super) masks: Option<StructureMaskCache>,
    pub(super) masks_dirty: bool,
    pub(super) masks_pending: Option<mpsc::Receiver<StructureBuildMsg>>,
    /// `(built, total)` of the running mesh build.
    pub(super) build_progress: Option<(usize, usize)>,
    /// Bumped on every rebuild request; build messages from an older
    /// generation are dropped, so a stale index never lands.
    pub(super) build_generation: u64,
}

impl StructureSet {
    pub(super) fn new() -> Self {
        Self {
            masks_dirty: true,
            ..Self::default()
        }
    }

    /// Replace every structure, with fresh per-structure state. The caller
    /// invalidates the mask and DVH caches.
    pub(super) fn replace(&mut self, items: Vec<Structure3D>) {
        self.state = vec![StructureState::default(); items.len()];
        self.items = items;
        self.dvh_selection_initialized = false;
    }

    /// The structures, for consumers that only read them.
    pub(super) fn items(&self) -> &[Structure3D] {
        &self.items
    }

    /// Per-structure state, parallel to [`Self::items`].
    pub(super) fn states(&self) -> &[StructureState] {
        &self.state
    }

    pub(super) fn len(&self) -> usize {
        self.items.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(super) fn iter(&self) -> std::slice::Iter<'_, Structure3D> {
        self.items.iter()
    }

    pub(super) fn get(&self, i: usize) -> Option<&Structure3D> {
        self.items.get(i)
    }

    pub(super) fn get_mut(&mut self, i: usize) -> Option<&mut Structure3D> {
        self.items.get_mut(i)
    }

    pub(super) fn state(&self, i: usize) -> Option<&StructureState> {
        self.state.get(i)
    }

    pub(super) fn state_mut(&mut self, i: usize) -> Option<&mut StructureState> {
        self.state.get_mut(i)
    }

    /// Each structure with its state, mutably, in index order.
    pub(super) fn entries_mut(
        &mut self,
    ) -> impl Iterator<Item = (&mut Structure3D, &mut StructureState)> {
        self.items.iter_mut().zip(self.state.iter_mut())
    }
}

impl Index<usize> for StructureSet {
    type Output = Structure3D;
    fn index(&self, i: usize) -> &Structure3D {
        &self.items[i]
    }
}

impl IndexMut<usize> for StructureSet {
    fn index_mut(&mut self, i: usize) -> &mut Structure3D {
        &mut self.items[i]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ContourGeometry, StructureGeometry, StructureSource};

    fn structure(name: &str) -> Structure3D {
        Structure3D {
            name: name.to_owned(),
            interpreted_type: String::new(),
            roi_number: None,
            color: egui::Color32::WHITE,
            visible: true,
            geometry: StructureGeometry::Contours(ContourGeometry {
                sampling_geometry: None,
                contours: Vec::new(),
                contour_sampling: Vec::new(),
            }),
            source: StructureSource::default(),
        }
    }

    #[test]
    fn replace_resets_state_in_lockstep() {
        let mut set = StructureSet::new();
        set.replace(vec![structure("a"), structure("b")]);
        set.state_mut(1).unwrap().dvh_selected = true;
        set.dvh_selection_initialized = true;
        assert_eq!(set.states().len(), set.len());

        set.replace(vec![structure("c"), structure("d"), structure("e")]);
        assert_eq!(set.len(), 3);
        assert_eq!(set.states().len(), 3);
        assert!(set.states().iter().all(|s| !s.dvh_selected));
        assert!(!set.dvh_selection_initialized);
        assert_eq!(set[2].name, "e");
    }
}
