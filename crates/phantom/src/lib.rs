//! Procedural head phantom and CT renderer (plan-58).
//!
//! Builds a randomised but anatomically plausible head as a tree of signed
//! distance fields and renders it onto any [`Grid`] as CT Hounsfield units
//! plus a structure label volume.
//!
//! The crate has no GUI and no DICOM dependency: the dicom-browser app turns
//! the output into an MPR volume, ROI masks or DICOM objects.
//!
//! ```no_run
//! use phantom::{Anatomy, CtParams, CtRenderer, Grid, PhantomParams};
//!
//! let params = PhantomParams::from_seed(42);
//! let phantom = Anatomy::build(&params);
//! let grid = Grid::iso(&phantom.bounds(), 1.0);
//! let out = CtRenderer::new(CtParams::default())
//!     .render(&phantom, &grid, None)
//!     .unwrap();
//! assert_eq!(out.hu.data.len(), grid.len());
//! ```
//!
//! Coordinates are DICOM patient coordinates (LPS) in millimetres. The origin
//! is the midpoint of the AC–PC line; the default orientation is head first,
//! supine.

pub mod aabb;
pub mod anatomy;
pub mod bound_grid;
pub mod contour;
pub mod contour_stack;
pub mod ct;
pub mod geometric;
pub mod grid;
pub mod model;
pub mod noise;
pub mod rng;
pub mod roi;
pub mod sdf;
pub mod structures;
pub mod tissue;
pub mod tree;
pub mod volume;

/// The vector maths the public types are made of, for callers that build
/// grids or read geometry.
pub use glam;

pub use aabb::Aabb;
pub use anatomy::{Anatomy, PhantomParams};
pub use ct::{
    CtOutput, CtParams, CtRenderer, Kernel, Progress, RenderError, Supersample, render_labels,
};
pub use geometric::{GeometricPhantom, ShapeKind, ShapeSpec, Template, window_for_materials};
pub use grid::Grid;
pub use model::Phantom;
pub use roi::{RoiMask, roi_masks};
pub use tissue::Tissue;
pub use tree::{RoiRule, StructureId, StructureInfo};
pub use volume::Volume;
