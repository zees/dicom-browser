// ---------------------------------------------------------------------------
// Frame-of-Reference transform graph.
//
// A Spatial Registration (REG) object relates several frames of reference (FoR)
// to a common Registered Coordinate System (RCS): each RegistrationSequence
// (0070,0308) item carries its own FrameOfReferenceUID (0020,0052) and a 4×4
// FrameOfReferenceTransformationMatrix (3006,00C6) mapping *that item's FoR* into
// the RCS. The item whose matrix is the identity is the RCS itself.
//
// To display several image sets under one set of overlays we need the transform
// from any image set's FoR into the overlays' FoR — possibly across a chain of
// REG objects that share a FoR. This module parses REG items and builds a graph
// (nodes = FoR UIDs plus one synthetic RCS node per REG) whose edges are the
// per-item matrices and their inverses; `transform_between` composes matrices
// along a BFS path.
//
// All matrices are row-major `[[f32;4];4]`; a point `p` (patient mm, homogeneous
// w=1) transforms as `out[i] = Σ_j m[i][j] * p[j]`, matching the convention in
// `slice_extraction::extract_slice_image_overlay`.
// ---------------------------------------------------------------------------

use std::collections::{HashMap, VecDeque};

use dicom_core::{Tag, value::Value as DicomValue};
use dicom_object::{DefaultDicomObject, mem::InMemDicomObject};

use crate::model::matrix4::{identity4, invert_4x4, mat_mul};

// ── DICOM tags ────────────────────────────────────────────────────────────────
const TAG_REGISTRATION_SEQ: Tag = Tag(0x0070, 0x0308);
const TAG_FRAME_OF_REFERENCE_UID: Tag = Tag(0x0020, 0x0052);
const TAG_MATRIX_REGISTRATION_SEQ: Tag = Tag(0x0070, 0x0309);
const TAG_MATRIX_SEQ: Tag = Tag(0x0070, 0x030A);
const TAG_MATRIX_TYPE: Tag = Tag(0x0070, 0x030C);
const TAG_FOR_TRANSFORMATION_MATRIX: Tag = Tag(0x3006, 0x00C6);

/// One parsed Registration Sequence item: the frame of reference it describes and
/// the rigid 4×4 matrix mapping that frame's patient coordinates into the REG's
/// Registered Coordinate System.
#[derive(Clone, Debug)]
pub(in crate::app) struct RegItem {
    pub for_uid: String,
    pub matrix: [[f32; 4]; 4],
}

/// Parse every RegistrationSequence (0070,0308) item of a Spatial Registration
/// object into `(FoR UID, rigid matrix)` pairs. Items without a FoR UID or a
/// readable matrix, and non-`RIGID` matrix types, are skipped.
pub(in crate::app) fn parse_registration_items(obj: &DefaultDicomObject) -> Vec<RegItem> {
    let mut out = Vec::new();
    let Some(items) = seq_items(obj, TAG_REGISTRATION_SEQ) else {
        return out;
    };
    for item in items {
        let for_uid = prim_str(item, TAG_FRAME_OF_REFERENCE_UID);
        if for_uid.is_empty() {
            continue;
        }
        if let Some(matrix) = read_item_matrix(item) {
            out.push(RegItem { for_uid, matrix });
        }
    }
    out
}

/// Read the first rigid matrix of a Registration item's
/// MatrixRegistrationSequence → MatrixSequence → FrameOfReferenceTransformationMatrix.
/// Returns `None` for non-`RIGID` matrix types or malformed data.
pub(in crate::app) fn read_item_matrix(item: &InMemDicomObject) -> Option<[[f32; 4]; 4]> {
    let mat_reg = seq_items(item, TAG_MATRIX_REGISTRATION_SEQ)?.first()?;

    // Only rigid transforms are supported; a missing type is assumed rigid.
    let mtype = prim_str(mat_reg, TAG_MATRIX_TYPE);
    if !mtype.is_empty() && mtype != "RIGID" {
        return None;
    }

    let mat_item = seq_items(mat_reg, TAG_MATRIX_SEQ)?.first()?;
    let raw = mat_item
        .element(TAG_FOR_TRANSFORMATION_MATRIX)
        .ok()?
        .to_str()
        .ok()?
        .into_owned();
    let vals: Vec<f32> = raw
        .split('\\')
        .filter_map(|s| s.trim().parse::<f32>().ok())
        .collect();
    if vals.len() < 16 {
        return None;
    }
    let mut m = [[0.0f32; 4]; 4];
    for i in 0..4 {
        for j in 0..4 {
            m[i][j] = vals[i * 4 + j];
        }
    }
    Some(m)
}

/// A directed edge to a neighbouring frame of reference and the transform that
/// maps a point from the source node's coordinates into that neighbour's.
type Edge = (String, [[f32; 4]; 4]);

/// A graph over frames of reference.
pub(in crate::app) struct ForGraph {
    adjacency: HashMap<String, Vec<Edge>>,
}

impl ForGraph {
    /// Build a graph from a set of parsed REG objects. Each REG becomes a star:
    /// a synthetic RCS node linked to every item's FoR by that item's matrix (FoR
    /// → RCS) and its inverse (RCS → FoR). REGs that share a FoR are thereby
    /// connected, enabling chained transforms.
    pub(in crate::app) fn from_regs(regs: &[Vec<RegItem>]) -> Self {
        let mut adjacency: HashMap<String, Vec<Edge>> = HashMap::new();
        for (ri, items) in regs.iter().enumerate() {
            // Synthetic RCS node id; NUL keeps it distinct from any real UID.
            let rcs = format!("\u{0}rcs{ri}");
            for item in items {
                let Some(inv) = invert_4x4(&item.matrix) else {
                    continue;
                };
                adjacency
                    .entry(item.for_uid.clone())
                    .or_default()
                    .push((rcs.clone(), item.matrix));
                adjacency
                    .entry(rcs.clone())
                    .or_default()
                    .push((item.for_uid.clone(), inv));
            }
        }
        Self { adjacency }
    }

    /// Compose the transform mapping a point from `from` FoR coordinates into `to`
    /// FoR coordinates, following the shortest path of registrations. Returns the
    /// identity when `from == to`, and `None` when the frames are not connected.
    pub(super) fn transform_between(&self, from: &str, to: &str) -> Option<[[f32; 4]; 4]> {
        if from == to {
            return Some(identity4());
        }
        let mut visited: HashMap<&str, ()> = HashMap::new();
        visited.insert(from, ());
        let mut queue: VecDeque<(&str, [[f32; 4]; 4])> = VecDeque::new();
        queue.push_back((from, identity4()));

        while let Some((node, acc)) = queue.pop_front() {
            let Some(neighbors) = self.adjacency.get(node) else {
                continue;
            };
            for (next, edge) in neighbors {
                // point_next = edge * (acc * point_from)
                let new_acc = mat_mul(edge, &acc);
                if next == to {
                    return Some(new_acc);
                }
                if visited.insert(next.as_str(), ()).is_none() {
                    queue.push_back((next.as_str(), new_acc));
                }
            }
        }
        None
    }

    /// [`Self::transform_between`], plus the indices (into the `regs` slice the
    /// graph was built from) of the REG objects the path crosses, in order.
    /// The defacing coverage (plan-57 §4.4) names them in the report.
    pub(in crate::app) fn transform_and_regs_between(
        &self,
        from: &str,
        to: &str,
    ) -> Option<([[f32; 4]; 4], Vec<usize>)> {
        if from == to {
            return Some((identity4(), Vec::new()));
        }
        let mut visited: HashMap<&str, ()> = HashMap::new();
        visited.insert(from, ());
        // (node, transform so far, REG indices crossed so far)
        type Step<'a> = (&'a str, [[f32; 4]; 4], Vec<usize>);
        let mut queue: VecDeque<Step<'_>> = VecDeque::new();
        queue.push_back((from, identity4(), Vec::new()));

        while let Some((node, acc, path)) = queue.pop_front() {
            let Some(neighbors) = self.adjacency.get(node) else {
                continue;
            };
            for (next, edge) in neighbors {
                let new_acc = mat_mul(edge, &acc);
                let mut new_path = path.clone();
                if let Some(ri) = next
                    .strip_prefix("\u{0}rcs")
                    .and_then(|n| n.parse::<usize>().ok())
                {
                    new_path.push(ri);
                }
                if next == to {
                    return Some((new_acc, new_path));
                }
                if visited.insert(next.as_str(), ()).is_none() {
                    queue.push_back((next.as_str(), new_acc, new_path));
                }
            }
        }
        None
    }
}

// ── Small DICOM accessors ───────────────────────────────────────────────────────

fn seq_items(item: &InMemDicomObject, tag: Tag) -> Option<&[InMemDicomObject]> {
    match item.element(tag).ok()?.value() {
        DicomValue::Sequence(seq) => Some(seq.items()),
        _ => None,
    }
}

fn prim_str(item: &InMemDicomObject, tag: Tag) -> String {
    item.element(tag)
        .ok()
        .and_then(|e| match e.value() {
            DicomValue::Primitive(pv) => Some(pv.to_str().trim().to_owned()),
            _ => None,
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn translation(tx: f32, ty: f32, tz: f32) -> [[f32; 4]; 4] {
        let mut m = identity4();
        m[0][3] = tx;
        m[1][3] = ty;
        m[2][3] = tz;
        m
    }

    fn apply(m: &[[f32; 4]; 4], p: [f32; 3]) -> [f32; 3] {
        [
            m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2] + m[0][3],
            m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2] + m[1][3],
            m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2] + m[2][3],
        ]
    }

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        (0..3).all(|i| (a[i] - b[i]).abs() < 1e-3)
    }

    #[test]
    fn identity_between_same_frame() {
        let g = ForGraph::from_regs(&[]);
        let t = g.transform_between("A", "A").unwrap();
        assert!(close(apply(&t, [1.0, 2.0, 3.0]), [1.0, 2.0, 3.0]));
    }

    #[test]
    fn single_reg_maps_moving_into_fixed() {
        // Fixed frame A is the identity item; moving frame B maps into the RCS
        // (== A) by a +10x translation. So A->B must be the inverse (−10x).
        let regs = vec![vec![
            RegItem {
                for_uid: "A".into(),
                matrix: identity4(),
            },
            RegItem {
                for_uid: "B".into(),
                matrix: translation(10.0, 0.0, 0.0),
            },
        ]];
        let g = ForGraph::from_regs(&regs);

        // A point at B-origin maps to A at +10x (B->A applies M).
        let b_to_a = g.transform_between("B", "A").unwrap();
        assert!(close(apply(&b_to_a, [0.0, 0.0, 0.0]), [10.0, 0.0, 0.0]));
        // Reference(A) -> candidate(B) is the inverse (used as `to_ref_inv`).
        let a_to_b = g.transform_between("A", "B").unwrap();
        assert!(close(apply(&a_to_b, [10.0, 0.0, 0.0]), [0.0, 0.0, 0.0]));
    }

    #[test]
    fn chained_regs_compose_through_shared_frame() {
        // REG1 relates A(fixed) and B(+10x); REG2 relates B(fixed) and C(+5y).
        let regs = vec![
            vec![
                RegItem {
                    for_uid: "A".into(),
                    matrix: identity4(),
                },
                RegItem {
                    for_uid: "B".into(),
                    matrix: translation(10.0, 0.0, 0.0),
                },
            ],
            vec![
                RegItem {
                    for_uid: "B".into(),
                    matrix: identity4(),
                },
                RegItem {
                    for_uid: "C".into(),
                    matrix: translation(0.0, 5.0, 0.0),
                },
            ],
        ];
        let g = ForGraph::from_regs(&regs);
        // C-origin -> B is +5y; B-origin -> A is +10x; so C-origin -> A is (10,5,0).
        let c_to_a = g.transform_between("C", "A").unwrap();
        assert!(close(apply(&c_to_a, [0.0, 0.0, 0.0]), [10.0, 5.0, 0.0]));
    }

    #[test]
    fn unconnected_frame_returns_none() {
        let regs = vec![vec![
            RegItem {
                for_uid: "A".into(),
                matrix: identity4(),
            },
            RegItem {
                for_uid: "B".into(),
                matrix: translation(10.0, 0.0, 0.0),
            },
        ]];
        let g = ForGraph::from_regs(&regs);
        assert!(g.transform_between("A", "Z").is_none());
    }
}
