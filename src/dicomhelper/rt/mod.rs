//! RT object parsers: DICOM data set in, `model` types (or DICOM-level data)
//! out (plan-77 phase 4). No backend, no UI, no worker plumbing — the workers
//! retrieve, call these, then materialize the result in MPR-local mm.

pub mod dose;
pub mod image;
pub mod plan;
pub mod seg;
pub mod structure_set;
