//! Which frames of reference a defacing job covers, and how (plan-57 §4.2,
//! §4.4).
//!
//! The rule: **every object in the job that can show the face is defaced,
//! left out, or explicitly written unmasked before the run starts.** The unit
//! is the frame of reference, because one plane and one block in patient space
//! serve every image in it.
//!
//! [`scan_headers`] is the cheap header pass the anonymize worker runs once the
//! scope is retrieved; [`compute`] is pure and turns its result, the specs the
//! operator authored and the choices they made into the tab's coverage table
//! and the [`DefaceJob`] the engine runs.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;

use dicom_core::Tag;

use crate::dicomhelper::deident::deface::{ObjectKind, classify};
use crate::dicomhelper::deident::strict::{FaceRisk, face_risk};
use crate::model::deface::{DefaceJob, DefaceSpec, FillPolicy, ForCoverage, Mat4d, carry};

use super::for_graph::{ForGraph, RegItem, parse_registration_items};

const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);
const SOP_SPATIAL_REGISTRATION: &str = "1.2.840.10008.5.1.4.1.1.66.1";

/// One retrieved instance, as the scope tree knows it.
#[derive(Debug, Clone)]
pub struct ScanItem {
    pub sop_uid: String,
    pub study_uid: String,
    pub series_uid: String,
    pub modality: String,
    pub series_description: String,
    pub path: PathBuf,
}

/// What the header pass found out about one instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderInfo {
    pub sop_uid: String,
    pub study_uid: String,
    pub series_uid: String,
    pub modality: String,
    pub series_description: String,
    pub kind: ObjectKind,
    /// Whether the image may show the face ([`face_risk`]). Decides what the
    /// Strict preset lets through unmasked.
    pub face: FaceRisk,
}

/// A rigid REG object in the scope: `(FoR UID, FoR → RCS matrix)` per item.
#[derive(Debug, Clone, PartialEq)]
pub struct RegEntry {
    pub sop_uid: String,
    pub items: Vec<(String, [[f32; 4]; 4])>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct HeaderScan {
    pub instances: Vec<HeaderInfo>,
    pub regs: Vec<RegEntry>,
    /// Files that could not be read. Their instances count as not covered.
    pub errors: Vec<(String, String)>,
}

/// Read every instance's header, stopping before PixelData, as
/// `rt_bundle_worker::extract` does. Collects what classification needs, and
/// the registration items of every REG in the scope.
pub fn scan_headers(items: &[ScanItem]) -> HeaderScan {
    let mut scan = HeaderScan::default();
    for item in items {
        let obj = match crate::dicomhelper::open::open_lenient_until(&item.path, TAG_PIXEL_DATA) {
            Ok(obj) => obj,
            Err(e) => {
                scan.errors.push((item.sop_uid.clone(), e));
                continue;
            }
        };
        let sop_class = obj
            .get(Tag(0x0008, 0x0016))
            .and_then(|e| e.to_str().ok())
            .map(|s| s.trim_end_matches(['\0', ' ']).to_owned())
            .unwrap_or_default();
        if sop_class == SOP_SPATIAL_REGISTRATION {
            let items: Vec<(String, [[f32; 4]; 4])> = parse_registration_items(&obj)
                .into_iter()
                .map(|r| (r.for_uid, r.matrix))
                .collect();
            if !items.is_empty() {
                scan.regs.push(RegEntry {
                    sop_uid: item.sop_uid.clone(),
                    items,
                });
            }
        }
        scan.instances.push(HeaderInfo {
            sop_uid: item.sop_uid.clone(),
            study_uid: item.study_uid.clone(),
            series_uid: item.series_uid.clone(),
            modality: item.modality.clone(),
            series_description: item.series_description.clone(),
            kind: classify(&obj),
            face: face_risk(&obj),
        });
    }
    scan
}

// ---------------------------------------------------------------------------
// Coverage
// ---------------------------------------------------------------------------

/// The operator's side of the table.
#[derive(Debug, Clone, Default)]
pub struct CoverageChoices {
    /// Specs positioned in a viewer, keyed by original FoR UID, in the order
    /// they were authored — "the first one in the coverage table" when a frame
    /// is reachable from several.
    pub authored: Vec<(String, DefaceSpec)>,
    /// Frames the operator chose to write unmasked.
    pub unmasked_fors: BTreeSet<String>,
    /// Series without plane geometry the operator chose to write unmasked.
    pub unmasked_series: BTreeSet<String>,
    pub fill: FillPolicy,
    /// The Strict preset is selected: rows that may show the face cannot be
    /// written unmasked, and rows that cannot are written unmasked without
    /// asking.
    pub strict: bool,
    /// Strict: frames whose images have no BodyPartExamined that the operator
    /// looked at in a viewer and confirmed show no face.
    pub no_face_fors: BTreeSet<String>,
}

impl CoverageChoices {
    pub fn authored_spec(&self, for_uid: &str) -> Option<&DefaceSpec> {
        self.authored
            .iter()
            .find(|(f, _)| f == for_uid)
            .map(|(_, s)| s)
    }

    /// Set (or replace) the spec for its frame; a frame authored again keeps
    /// its place in the order. Authoring a frame overrides *write unmasked*.
    pub fn author(&mut self, spec: DefaceSpec) -> bool {
        let for_uid = spec.frame_of_reference_uid.clone();
        self.unmasked_fors.remove(&for_uid);
        if let Some(slot) = self.authored.iter_mut().find(|(f, _)| *f == for_uid) {
            slot.1 = spec;
            true
        } else {
            self.authored.push((for_uid, spec));
            false
        }
    }
}

/// One series in a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesSummary {
    pub study_uid: String,
    pub series_uid: String,
    pub modality: String,
    pub description: String,
    pub instances: usize,
    /// Plane images — a series a viewer can author a spec on.
    pub volumetric: bool,
    /// The largest face risk of its instances ([`HeaderInfo::face`]).
    pub face: FaceRisk,
}

impl SeriesSummary {
    pub fn label(&self) -> String {
        let name = if self.description.is_empty() {
            &self.modality
        } else {
            &self.description
        };
        if self.instances > 1 {
            format!("{} {name} ({})", self.modality, self.instances)
        } else if name == &self.modality {
            self.modality.clone()
        } else {
            format!("{} {name}", self.modality)
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum RowKind {
    Frame(String),
    /// A series whose images have no plane geometry (or are colour).
    NoGeometry {
        series_uid: String,
        reason: String,
    },
    /// Enhanced multi-frame: can only be left out.
    Enhanced {
        series_uid: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum RowStatus {
    Authored,
    Registered {
        from_for: String,
        via_regs: Vec<String>,
    },
    WriteUnmasked,
    /// Strict: no image here shows the face, so it is written unmasked — by
    /// its BodyPartExamined, or `confirmed` by the operator where that is
    /// missing.
    NoFace {
        confirmed: bool,
    },
    NotCovered(String),
    CannotMask,
    Enhanced,
}

impl RowStatus {
    /// Rows that block the run.
    pub fn unresolved(&self) -> bool {
        matches!(
            self,
            RowStatus::NotCovered(_) | RowStatus::CannotMask | RowStatus::Enhanced
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CoverageRow {
    pub kind: RowKind,
    pub objects: Vec<SeriesSummary>,
    pub status: RowStatus,
    /// Whether the row's images may show the face. Under Strict, only an
    /// `Unknown` row can be confirmed to show none.
    pub face: FaceRisk,
}

impl CoverageRow {
    /// The volumetric series with the most instances: where *Define in viewer*
    /// opens.
    pub fn representative(&self) -> Option<&SeriesSummary> {
        self.objects
            .iter()
            .filter(|s| s.volumetric)
            .max_by_key(|s| s.instances)
    }

    pub fn object_count(&self) -> usize {
        self.objects.iter().map(|s| s.instances).sum()
    }
}

#[derive(Debug, Clone, Default)]
pub struct Coverage {
    pub rows: Vec<CoverageRow>,
    pub job: DefaceJob,
    /// Instances in rows that block the run.
    pub unresolved: usize,
}

/// Build the table and the job from the header pass, the selected instances
/// and the operator's choices. Only selected instances and REGs count: a REG
/// outside the scope is never fetched behind the operator's back (§4.4).
pub fn compute(
    scan: &HeaderScan,
    selected: &HashSet<String>,
    choices: &CoverageChoices,
) -> Coverage {
    let mut frames: BTreeMap<String, Vec<SeriesSummary>> = BTreeMap::new();
    let mut no_geometry: BTreeMap<String, (String, SeriesSummary)> = BTreeMap::new();
    let mut enhanced: BTreeMap<String, SeriesSummary> = BTreeMap::new();

    let add = |list: &mut Vec<SeriesSummary>, info: &HeaderInfo, volumetric: bool| {
        if let Some(s) = list.iter_mut().find(|s| s.series_uid == info.series_uid) {
            s.instances += 1;
            s.volumetric |= volumetric;
            s.face = s.face.max(info.face);
        } else {
            list.push(summary(info, volumetric));
        }
    };

    for info in scan
        .instances
        .iter()
        .filter(|i| selected.contains(&i.sop_uid))
    {
        match &info.kind {
            ObjectKind::NotApplicable => {}
            ObjectKind::Image { for_uid } => {
                add(frames.entry(for_uid.clone()).or_default(), info, true)
            }
            ObjectKind::Seg { for_uid } => {
                add(frames.entry(for_uid.clone()).or_default(), info, false)
            }
            ObjectKind::Rtstruct { roi_fors } => {
                for for_uid in roi_fors {
                    add(frames.entry(for_uid.clone()).or_default(), info, false);
                }
            }
            ObjectKind::Unmaskable { reason } => {
                no_geometry
                    .entry(info.series_uid.clone())
                    .and_modify(|(_, s)| {
                        s.instances += 1;
                        s.face = s.face.max(info.face);
                    })
                    .or_insert_with(|| (reason.clone(), summary(info, false)));
            }
            ObjectKind::Enhanced => {
                enhanced
                    .entry(info.series_uid.clone())
                    .and_modify(|s| s.instances += 1)
                    .or_insert_with(|| summary(info, false));
            }
        }
    }

    // The rigid graph over the REGs in the scope.
    let selected_regs: Vec<&RegEntry> = scan
        .regs
        .iter()
        .filter(|r| selected.contains(&r.sop_uid))
        .collect();
    let graph = ForGraph::from_regs(
        &selected_regs
            .iter()
            .map(|r| {
                r.items
                    .iter()
                    .map(|(for_uid, matrix)| RegItem {
                        for_uid: for_uid.clone(),
                        matrix: *matrix,
                    })
                    .collect()
            })
            .collect::<Vec<Vec<RegItem>>>(),
    );

    let with_fill = |spec: &DefaceSpec| DefaceSpec {
        fill: choices.fill,
        ..spec.clone()
    };

    let mut coverage = Coverage::default();
    for (for_uid, objects) in frames {
        // A frame with no image of its own (an RTSTRUCT or SEG whose images
        // are not in the scope) cannot be judged — nor looked at to confirm
        // anything — so it counts as a face.
        let face = if objects.iter().any(|s| s.volumetric) {
            objects
                .iter()
                .filter(|s| s.volumetric)
                .map(|s| s.face)
                .max()
                .unwrap_or_default()
        } else {
            FaceRisk::Yes
        };
        let status = if let Some(spec) = choices.authored_spec(&for_uid) {
            coverage
                .job
                .coverage
                .insert(for_uid.clone(), ForCoverage::Authored(with_fill(spec)));
            RowStatus::Authored
        } else if choices.strict && face == FaceRisk::No {
            coverage
                .job
                .coverage
                .insert(for_uid.clone(), ForCoverage::NoFace { confirmed: false });
            RowStatus::NoFace { confirmed: false }
        } else if choices.strict
            && face == FaceRisk::Unknown
            && choices.no_face_fors.contains(&for_uid)
        {
            coverage
                .job
                .coverage
                .insert(for_uid.clone(), ForCoverage::NoFace { confirmed: true });
            RowStatus::NoFace { confirmed: true }
        } else if !choices.strict && choices.unmasked_fors.contains(&for_uid) {
            coverage
                .job
                .coverage
                .insert(for_uid.clone(), ForCoverage::WriteUnmasked);
            RowStatus::WriteUnmasked
        } else {
            match registered(&graph, &selected_regs, &for_uid, choices) {
                Some((spec, from_for, via_regs)) => {
                    coverage.job.coverage.insert(
                        for_uid.clone(),
                        ForCoverage::Registered {
                            spec: with_fill(&spec),
                            from_for: from_for.clone(),
                            via_regs: via_regs.clone(),
                        },
                    );
                    RowStatus::Registered { from_for, via_regs }
                }
                None if choices.authored.is_empty() => {
                    RowStatus::NotCovered("no frame has been defined yet".to_owned())
                }
                None => RowStatus::NotCovered(
                    "no rigid registration in the scope links it to a defined frame \
                     (deformable registrations are not used)"
                        .to_owned(),
                ),
            }
        };
        coverage.rows.push(CoverageRow {
            kind: RowKind::Frame(for_uid),
            objects,
            status,
            face,
        });
    }
    for (series_uid, (reason, object)) in no_geometry {
        let status = if choices.strict && object.face == FaceRisk::No {
            coverage.job.unmasked_series.insert(series_uid.clone());
            RowStatus::NoFace { confirmed: false }
        } else if !choices.strict && choices.unmasked_series.contains(&series_uid) {
            coverage.job.unmasked_series.insert(series_uid.clone());
            RowStatus::WriteUnmasked
        } else {
            RowStatus::CannotMask
        };
        let face = object.face;
        coverage.rows.push(CoverageRow {
            kind: RowKind::NoGeometry { series_uid, reason },
            objects: vec![object],
            status,
            face,
        });
    }
    for (series_uid, object) in enhanced {
        let face = object.face;
        coverage.rows.push(CoverageRow {
            kind: RowKind::Enhanced { series_uid },
            objects: vec![object],
            status: RowStatus::Enhanced,
            face,
        });
    }
    // An unreadable instance cannot be judged, so it blocks like any other.
    coverage.unresolved = coverage
        .rows
        .iter()
        .filter(|r| r.status.unresolved())
        .map(CoverageRow::object_count)
        .sum::<usize>()
        + scan
            .errors
            .iter()
            .filter(|(sop, _)| selected.contains(sop))
            .count();
    coverage
}

fn summary(info: &HeaderInfo, volumetric: bool) -> SeriesSummary {
    SeriesSummary {
        study_uid: info.study_uid.clone(),
        series_uid: info.series_uid.clone(),
        modality: info.modality.clone(),
        description: info.series_description.clone(),
        instances: 1,
        volumetric,
        face: info.face,
    }
}

/// Carry the first authored spec that reaches `for_uid` over rigid REGs.
fn registered(
    graph: &ForGraph,
    regs: &[&RegEntry],
    for_uid: &str,
    choices: &CoverageChoices,
) -> Option<(DefaceSpec, String, Vec<String>)> {
    for (from_for, spec) in &choices.authored {
        let Some((m, path)) = graph.transform_and_regs_between(from_for, for_uid) else {
            continue;
        };
        let m: Mat4d = std::array::from_fn(|i| std::array::from_fn(|j| m[i][j] as f64));
        let Ok(carried) = carry(spec, &m, for_uid) else {
            log::warn!("defacing: the registration path to …{for_uid} is not rigid; not used");
            continue;
        };
        let via = path
            .into_iter()
            .filter_map(|ri| regs.get(ri).map(|r| r.sop_uid.clone()))
            .collect();
        return Some((carried, from_for.clone(), via));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::deface::CutPlane;

    fn info(sop: &str, series: &str, kind: ObjectKind) -> HeaderInfo {
        HeaderInfo {
            sop_uid: sop.into(),
            study_uid: "st".into(),
            series_uid: series.into(),
            modality: "CT".into(),
            series_description: String::new(),
            kind,
            face: FaceRisk::Yes,
        }
    }

    /// A pelvis image: nothing a face could be reconstructed from.
    fn body_image(sop: &str, series: &str, for_uid: &str) -> HeaderInfo {
        HeaderInfo {
            face: FaceRisk::No,
            ..image(sop, series, for_uid)
        }
    }

    fn image(sop: &str, series: &str, for_uid: &str) -> HeaderInfo {
        info(
            sop,
            series,
            ObjectKind::Image {
                for_uid: for_uid.into(),
            },
        )
    }

    fn spec(for_uid: &str) -> DefaceSpec {
        DefaceSpec {
            frame_of_reference_uid: for_uid.into(),
            plane: Some(CutPlane {
                point: [0.0, -80.0, 0.0],
                normal: [0.0, -1.0, 0.0],
            }),
            block: None,
            fill: FillPolicy::Air,
        }
    }

    fn translation(tx: f32) -> [[f32; 4]; 4] {
        [
            [1.0, 0.0, 0.0, tx],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ]
    }

    fn all(scan: &HeaderScan) -> HashSet<String> {
        scan.instances
            .iter()
            .map(|i| i.sop_uid.clone())
            .chain(scan.regs.iter().map(|r| r.sop_uid.clone()))
            .collect()
    }

    fn status_of<'a>(c: &'a Coverage, for_uid: &str) -> &'a RowStatus {
        &c.rows
            .iter()
            .find(|r| r.kind == RowKind::Frame(for_uid.into()))
            .unwrap()
            .status
    }

    /// Test 19: shared FoR ⇒ covered; rigid REG in scope ⇒ *Registered*; no
    /// REG ⇒ uncovered; screenshot ⇒ cannot be masked; authored overrides
    /// registered.
    #[test]
    fn coverage_classification() {
        let scan = HeaderScan {
            instances: vec![
                image("ct1", "ct", "CT"),
                image("ct2", "ct", "CT"),
                // The PET of a PET/CT shares the CT's frame.
                image("pt1", "pt", "CT"),
                image("mr1", "mr", "MR"),
                image("dwi1", "dwi", "DWI"),
                info(
                    "sc1",
                    "sc",
                    ObjectKind::Unmaskable {
                        reason: "no plane geometry".into(),
                    },
                ),
                info("en1", "en", ObjectKind::Enhanced),
            ],
            regs: vec![RegEntry {
                sop_uid: "reg1".into(),
                items: vec![
                    ("CT".into(), translation(0.0)),
                    ("MR".into(), translation(10.0)),
                ],
            }],
            errors: vec![],
        };
        let mut choices = CoverageChoices::default();
        choices.author(spec("CT"));
        let c = compute(&scan, &all(&scan), &choices);

        assert_eq!(status_of(&c, "CT"), &RowStatus::Authored);
        let ct_row = c
            .rows
            .iter()
            .find(|r| r.kind == RowKind::Frame("CT".into()))
            .unwrap();
        assert_eq!(ct_row.object_count(), 3, "the PET is under the CT frame");
        assert_eq!(ct_row.representative().unwrap().series_uid, "ct");
        match status_of(&c, "MR") {
            RowStatus::Registered { from_for, via_regs } => {
                assert_eq!(from_for, "CT");
                assert_eq!(via_regs, &vec!["reg1".to_owned()]);
            }
            other => panic!("{other:?}"),
        }
        // The carried plane moved with the registration: CT → MR is −10 x.
        match c.job.get("MR") {
            Some(ForCoverage::Registered { spec, .. }) => {
                assert_eq!(spec.frame_of_reference_uid, "MR");
                assert!((spec.plane.unwrap().point[0] + 10.0).abs() < 1e-4);
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(status_of(&c, "DWI"), RowStatus::NotCovered(_)));
        assert!(c.rows.iter().any(|r| r.status == RowStatus::CannotMask));
        assert!(c.rows.iter().any(|r| r.status == RowStatus::Enhanced));
        assert_eq!(c.unresolved, 3, "DWI, the screenshot and the enhanced MR");

        // Without the REG in the selection, the MR is not covered.
        let mut no_reg = all(&scan);
        no_reg.remove("reg1");
        let c2 = compute(&scan, &no_reg, &choices);
        assert!(matches!(status_of(&c2, "MR"), RowStatus::NotCovered(_)));

        // Authored overrides registered.
        choices.author(spec("MR"));
        let c3 = compute(&scan, &all(&scan), &choices);
        assert_eq!(status_of(&c3, "MR"), &RowStatus::Authored);

        // Resolving every row unblocks the run.
        choices.unmasked_fors.insert("DWI".into());
        choices.unmasked_series.insert("sc".into());
        let mut without_enhanced = all(&scan);
        without_enhanced.remove("en1");
        let c4 = compute(&scan, &without_enhanced, &choices);
        assert_eq!(c4.unresolved, 0);
        assert_eq!(c4.job.get("DWI"), Some(&ForCoverage::WriteUnmasked));
        assert!(c4.job.unmasked_series.contains("sc"));
    }

    /// Test 29: an RTSTRUCT whose ROIs reference an uncovered frame is listed
    /// under that frame, which blocks the run.
    #[test]
    fn rtstruct_uncovered_for() {
        let scan = HeaderScan {
            instances: vec![
                image("ct1", "ct", "CT"),
                info(
                    "rs1",
                    "rs",
                    ObjectKind::Rtstruct {
                        roi_fors: vec!["CT".into(), "OTHER".into()],
                    },
                ),
            ],
            regs: vec![],
            errors: vec![],
        };
        let mut choices = CoverageChoices::default();
        choices.author(spec("CT"));
        let c = compute(&scan, &all(&scan), &choices);
        let other = c
            .rows
            .iter()
            .find(|r| r.kind == RowKind::Frame("OTHER".into()))
            .expect("the RTSTRUCT's second frame is a row");
        assert!(other.status.unresolved());
        assert_eq!(other.objects[0].series_uid, "rs");
        assert_eq!(c.unresolved, 1);
    }

    /// Strict: a frame of body images is written unmasked without asking, a
    /// frame that may show the face cannot be, and neither can a series
    /// without geometry that may show it.
    #[test]
    fn strict_requires_defacing_where_a_face_may_be() {
        let mut head_screenshot = info(
            "sc1",
            "sc",
            ObjectKind::Unmaskable {
                reason: "colour image".into(),
            },
        );
        head_screenshot.face = FaceRisk::Yes;
        let mut body_screenshot = info(
            "sc2",
            "sc_body",
            ObjectKind::Unmaskable {
                reason: "colour image".into(),
            },
        );
        body_screenshot.face = FaceRisk::No;
        let scan = HeaderScan {
            instances: vec![
                image("head1", "head", "HEAD"),
                body_image("pelvis1", "pelvis", "PELVIS"),
                head_screenshot,
                body_screenshot,
            ],
            regs: vec![],
            errors: vec![],
        };
        let mut choices = CoverageChoices {
            strict: true,
            ..Default::default()
        };
        // The operator's *write unmasked* choices do not count under Strict.
        choices.unmasked_fors.insert("HEAD".into());
        choices.unmasked_series.insert("sc".into());
        let c = compute(&scan, &all(&scan), &choices);

        assert!(matches!(status_of(&c, "HEAD"), RowStatus::NotCovered(_)));
        assert_eq!(
            status_of(&c, "PELVIS"),
            &RowStatus::NoFace { confirmed: false }
        );
        assert_eq!(
            c.job.get("PELVIS"),
            Some(&ForCoverage::NoFace { confirmed: false })
        );
        let series_status = |uid: &str| {
            &c.rows
                .iter()
                .find(|r| r.objects[0].series_uid == uid)
                .unwrap()
                .status
        };
        assert_eq!(series_status("sc"), &RowStatus::CannotMask);
        assert_eq!(
            series_status("sc_body"),
            &RowStatus::NoFace { confirmed: false }
        );
        assert!(c.job.unmasked_series.contains("sc_body"));
        assert!(!c.job.unmasked_series.contains("sc"));
        assert_eq!(c.unresolved, 2, "the head frame and the head screenshot");

        // Defining the head frame resolves it; the screenshot can only go.
        choices.author(spec("HEAD"));
        let mut without_sc = all(&scan);
        without_sc.remove("sc1");
        assert_eq!(compute(&scan, &without_sc, &choices).unresolved, 0);
    }

    /// Strict: an RTSTRUCT whose frame has no image in the scope cannot be
    /// judged, so it needs defacing too.
    #[test]
    fn strict_frame_without_images_counts_as_a_face() {
        let mut rtstruct = info(
            "rs1",
            "rs",
            ObjectKind::Rtstruct {
                roi_fors: vec!["ALONE".into()],
            },
        );
        rtstruct.face = FaceRisk::No;
        let scan = HeaderScan {
            instances: vec![rtstruct],
            regs: vec![],
            errors: vec![],
        };
        let choices = CoverageChoices {
            strict: true,
            ..Default::default()
        };
        let c = compute(&scan, &all(&scan), &choices);
        assert!(matches!(status_of(&c, "ALONE"), RowStatus::NotCovered(_)));
    }

    /// Strict: a frame whose images have no Body Part Examined blocks the run
    /// until it is defined, left out, or confirmed in a viewer to show no
    /// face. A head frame cannot be confirmed, whatever the choice says, and
    /// neither can a series without plane geometry — no viewer shows it.
    #[test]
    fn strict_unknown_frames_can_be_confirmed() {
        let unknown = HeaderInfo {
            face: FaceRisk::Unknown,
            ..image("ct1", "ct", "PLAN")
        };
        let mut unknown_screenshot = info(
            "sc1",
            "sc",
            ObjectKind::Unmaskable {
                reason: "colour image".into(),
            },
        );
        unknown_screenshot.face = FaceRisk::Unknown;
        let scan = HeaderScan {
            instances: vec![unknown, unknown_screenshot, image("h1", "head", "HEAD")],
            regs: vec![],
            errors: vec![],
        };
        let mut choices = CoverageChoices {
            strict: true,
            ..Default::default()
        };
        let c = compute(&scan, &all(&scan), &choices);
        assert!(matches!(status_of(&c, "PLAN"), RowStatus::NotCovered(_)));
        assert_eq!(c.unresolved, 3);

        choices.no_face_fors.insert("PLAN".into());
        choices.no_face_fors.insert("HEAD".into());
        let c = compute(&scan, &all(&scan), &choices);
        assert_eq!(
            status_of(&c, "PLAN"),
            &RowStatus::NoFace { confirmed: true }
        );
        assert_eq!(
            c.job.get("PLAN"),
            Some(&ForCoverage::NoFace { confirmed: true })
        );
        assert!(c.job.confirmed_no_face("PLAN"));
        assert!(!c.job.unmasked_series.contains("sc"));
        // The head frame is not confirmable.
        assert!(matches!(status_of(&c, "HEAD"), RowStatus::NotCovered(_)));
        assert_eq!(c.unresolved, 2, "the head frame and the screenshot");

        // Outside Strict the confirmations mean nothing.
        choices.strict = false;
        let c = compute(&scan, &all(&scan), &choices);
        assert!(matches!(status_of(&c, "PLAN"), RowStatus::NotCovered(_)));
    }

    /// A non-rigid REG is not a carry path.
    #[test]
    fn non_rigid_reg_is_not_used() {
        let mut scaled = translation(0.0);
        scaled[0][0] = 1.1;
        let scan = HeaderScan {
            instances: vec![image("ct1", "ct", "CT"), image("mr1", "mr", "MR")],
            regs: vec![RegEntry {
                sop_uid: "reg1".into(),
                items: vec![("CT".into(), translation(0.0)), ("MR".into(), scaled)],
            }],
            errors: vec![],
        };
        let mut choices = CoverageChoices::default();
        choices.author(spec("CT"));
        let c = compute(&scan, &all(&scan), &choices);
        assert!(matches!(status_of(&c, "MR"), RowStatus::NotCovered(_)));
    }
}
