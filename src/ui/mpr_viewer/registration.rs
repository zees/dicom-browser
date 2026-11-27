//! The registration overlay of an [`MprViewer`](super::MprViewer): the
//! secondary image set, how it maps onto the primary (rigid or deformable),
//! how it is blended and windowed, and the user's rigid edit of it.

use std::sync::Arc;

use crate::model::{DeformableInfo, DeformableMapping, ImageVolume, RigidAdjustment};

use super::field_layer::FieldOverlay;
use super::types::RegEditGesture;

/// A registration matrix (row-major 4×4) and its inverse.
pub(super) type RegMatrixPair = ([[f32; 4]; 4], [[f32; 4]; 4]);

pub(super) struct RegistrationState {
    /// Secondary series volume to overlay (resampled into primary space).
    pub(super) secondary: Option<Arc<ImageVolume>>,
    /// ImageOrientationPatient of the secondary series.
    pub(super) secondary_iop: Option<[f32; 6]>,
    /// Secondary→primary 4×4 matrix (forward direction).
    pub(super) matrix_fwd: Option<[[f32; 4]; 4]>,
    /// Primary→secondary 4×4 matrix (inverse; used for per-pixel lookup).
    pub(super) matrix_inv: Option<[[f32; 4]; 4]>,
    /// 0 = primary only (blue), 1 = secondary only (amber).
    pub(super) blend: f32,
    pub(super) show_primary: bool,
    pub(super) show_secondary: bool,
    pub(super) secondary_wc: f64,
    pub(super) secondary_ww: f64,
    /// Right-drag windowing adjusts the secondary (amber) window instead of the
    /// primary one. Only honoured while a secondary volume is loaded.
    pub(super) drag_secondary: bool,
    /// The secondary→primary matrix and its inverse as loaded from the REG
    /// object. `matrix_fwd`/`matrix_inv` are these with `adjustment` applied;
    /// the loaded pair itself is never modified.
    pub(super) matrix_loaded: Option<RegMatrixPair>,
    /// Deformable registration (plan-51): the Registered → Source mapping and
    /// what the Overlay pane shows about it. Exclusive with the rigid
    /// matrices above, which stay `None` while this is set.
    pub(super) deformable: Option<(Arc<DeformableMapping>, Arc<DeformableInfo>)>,
    /// Overlay pane toggle: show the Source with the deformation switched off,
    /// i.e. through the rigid pre-/post-deformation matrices alone.
    pub(super) show_undeformed: bool,
    /// Overlay pane: the deformation-field arrows and grid.
    pub(super) field: FieldOverlay,
    /// The user's rigid adjustment of the secondary image set (edit mode).
    pub(super) adjustment: RigidAdjustment,
    /// Edit mode (Overlay pane): left-drag in the viewports moves the
    /// secondary image set while the primary stays fixed.
    pub(super) edit_mode: bool,
    /// Display the registration as loaded while keeping `adjustment`, to
    /// compare the original against the edited one.
    pub(super) show_original: bool,
    /// Gesture of the edit-mode left-drag in progress, fixed at press time.
    pub(super) edit_drag: Option<RegEditGesture>,
    /// Workspace-restored secondary window, held until the secondary volume
    /// arrives so its DICOM default does not overwrite it.
    pub(super) pending_secondary_wl: Option<(f64, f64)>,
    /// Workspace-restored registration edit (`adjustment`, `show_original`),
    /// held until the REG arrives so `apply_reg_overlay` does not reset it.
    pub(super) pending_adjustment: Option<(RigidAdjustment, bool)>,
}

impl Default for RegistrationState {
    fn default() -> Self {
        Self {
            secondary: None,
            secondary_iop: None,
            matrix_fwd: None,
            matrix_inv: None,
            blend: 0.5,
            show_primary: true,
            show_secondary: true,
            secondary_wc: 128.0,
            secondary_ww: 256.0,
            drag_secondary: false,
            matrix_loaded: None,
            deformable: None,
            show_undeformed: false,
            field: FieldOverlay::default(),
            adjustment: RigidAdjustment::IDENTITY,
            edit_mode: false,
            show_original: false,
            edit_drag: None,
            pending_secondary_wl: None,
            pending_adjustment: None,
        }
    }
}
