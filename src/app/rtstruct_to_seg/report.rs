//! What a conversion did (plan-75 §4.1): per ROI its segment, frames,
//! pixels, dropped contours and code source. Serialised as JSON with stable
//! keys for callers such as the DICOM Gateway; rendered as text for people.

use std::fmt::Write as _;

use serde::Serialize;

use super::codes::CodeSource;
use super::raster::ContourStats;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RoiStatus {
    Converted,
    Skipped,
    NotSelected,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct RoiReport {
    pub number: Option<i32>,
    pub name: String,
    pub interpreted_type: String,
    pub status: RoiStatus,
    /// Why a selected ROI was skipped.
    pub reason: Option<String>,
    pub segment_number: Option<u16>,
    /// The SEG instance holding its segment.
    pub seg_sop_instance_uid: Option<String>,
    pub frames: usize,
    pub pixels: usize,
    pub contours: ContourStats,
    pub code_source: Option<CodeSource>,
}

impl RoiReport {
    /// Whether this ROI is worth a warning: something of it did not make it
    /// into the SEG, or its codes are the fallback.
    pub fn has_warning(&self) -> bool {
        let c = &self.contours;
        self.status == RoiStatus::Skipped
            || c.dropped > 0
            || c.tilted > 0
            || c.degenerate > 0
            || c.open > 0
            || c.point > 0
            || c.empty_slices > 0
            || self.code_source == Some(CodeSource::Fallback)
    }
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ConversionReport {
    pub rtstruct_sop_instance_uid: String,
    pub structure_set_label: String,
    pub image_series_instance_uid: String,
    pub images_used: usize,
    /// Images offered that are not of the referenced series.
    pub images_ignored: usize,
    pub tolerance_mm: f64,
    pub frame_of_reference_ignored: bool,
    pub seg_series_instance_uid: String,
    /// One per written instance (several with `--split`).
    pub seg_sop_instance_uids: Vec<String>,
    pub segments: usize,
    pub frames: usize,
    pub rois: Vec<RoiReport>,
}

impl ConversionReport {
    pub fn has_warnings(&self) -> bool {
        self.frame_of_reference_ignored || self.rois.iter().any(RoiReport::has_warning)
    }

    /// What `has_warnings` found, one entry per kind, counted in ROIs:
    /// empty exactly when there are no warnings.
    pub fn warning_summary(&self) -> Vec<String> {
        type Test = fn(&RoiReport) -> bool;
        let rois = |n: usize| {
            if n == 1 {
                "1 ROI".to_owned()
            } else {
                format!("{n} ROIs")
            }
        };
        let mut out = Vec::new();
        if self.frame_of_reference_ignored {
            out.push("Frame of Reference mismatch ignored".to_owned());
        }
        let kinds: [(&str, Test); 5] = [
            ("skipped", |r| r.status == RoiStatus::Skipped),
            ("with dropped contours", |r| r.contours.dropped > 0),
            ("with skipped contours", |r| {
                let c = &r.contours;
                c.tilted + c.open + c.point + c.degenerate > 0
            }),
            ("with slices thinner than a pixel", |r| {
                r.contours.empty_slices > 0
            }),
            ("with generic codes (no mapping)", |r| {
                r.code_source == Some(CodeSource::Fallback)
            }),
        ];
        for (what, test) in kinds {
            let n = self.rois.iter().filter(|r| test(r)).count();
            if n > 0 {
                out.push(format!("{} {what}", rois(n)));
            }
        }
        out
    }

    /// For people: a summary, then one line per ROI.
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "RTSTRUCT {} ({}) -> SEG series {}",
            self.rtstruct_sop_instance_uid,
            if self.structure_set_label.is_empty() {
                "no label"
            } else {
                &self.structure_set_label
            },
            self.seg_series_instance_uid
        );
        let _ = writeln!(
            s,
            "images: {} used of series {}, {} ignored; tolerance {} mm{}",
            self.images_used,
            self.image_series_instance_uid,
            self.images_ignored,
            self.tolerance_mm,
            if self.frame_of_reference_ignored {
                "; FRAME OF REFERENCE MISMATCH IGNORED"
            } else {
                ""
            }
        );
        let _ = writeln!(
            s,
            "segments: {}, frames: {}, instances: {}",
            self.segments,
            self.frames,
            self.seg_sop_instance_uids.len()
        );
        for r in &self.rois {
            let number = r
                .number
                .map(|n| format!("#{n}"))
                .unwrap_or_else(|| "#?".to_owned());
            let head = format!("{number} {} [{}]", r.name, r.interpreted_type);
            match r.status {
                RoiStatus::NotSelected => {
                    let _ = writeln!(s, "  {head}: not selected");
                    continue;
                }
                RoiStatus::Skipped => {
                    let _ = writeln!(
                        s,
                        "  {head}: SKIPPED, {}",
                        r.reason.as_deref().unwrap_or("")
                    );
                }
                RoiStatus::Converted => {
                    let _ = writeln!(
                        s,
                        "  {head}: segment {}, {} frames, {} pixels{}",
                        r.segment_number.unwrap_or(0),
                        r.frames,
                        r.pixels,
                        if r.code_source == Some(CodeSource::Fallback) {
                            ", generic codes (no mapping)"
                        } else {
                            ""
                        }
                    );
                }
            }
            let c = &r.contours;
            let mut notes = Vec::new();
            if c.dropped > 0 {
                notes.push(format!(
                    "{} contours dropped (no image within tolerance, worst {:.2} mm)",
                    c.dropped,
                    c.worst_dropped_mm.unwrap_or(0.0)
                ));
            }
            for (n, what) in [
                (c.tilted, "not parallel to the images"),
                (c.open, "open"),
                (c.point, "points"),
                (c.degenerate, "without area"),
            ] {
                if n > 0 {
                    notes.push(format!("{n} contours skipped ({what})"));
                }
            }
            if c.empty_slices > 0 {
                notes.push(format!(
                    "{} slices thinner than a pixel (no pixel set)",
                    c.empty_slices
                ));
            }
            for n in notes {
                let _ = writeln!(s, "      {n}");
            }
        }
        let warnings = self.warning_summary();
        if !warnings.is_empty() {
            let _ = writeln!(s, "warnings: {}", warnings.join("; "));
        }
        s
    }
}
