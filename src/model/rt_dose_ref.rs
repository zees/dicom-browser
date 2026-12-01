//! Data model for the DoseReference Viewer.
//!
//! Captures the RT Plan's *Dose Reference Sequence* (300A,0010) together with the
//! per-beam dose each reference receives, computed from the two DICOM mechanisms:
//! the Fraction Group's *Referenced Beam Sequence* `BeamDose` (300A,0084) and the
//! Control Point's *Referenced Dose Reference Sequence* `CumulativeDoseReferenceCoefficient`
//! (300A,010C). See `crate::dicomhelper::rt::plan::parse_dose_reference_overview`.

#[derive(Debug, Clone)]
pub struct DoseReferenceOverview {
    pub plan_label: String,
    /// RT Plan Date/Time (300A,0006 / 300A,0007), already formatted for display.
    /// Empty when the plan carries neither.
    pub plan_datetime: String,
    pub references: Vec<DoseReferenceEntry>,
}

#[derive(Debug, Clone)]
pub struct DoseReferenceEntry {
    /// Dose Reference Number (300A,0012).
    pub number: i32,
    /// Dose Reference UID (300A,0013).
    pub uid: String,
    /// Dose Reference Structure Type (300A,0014): POINT/VOLUME/COORDINATES/SITE.
    pub structure_type: String,
    /// Dose Reference Description (300A,0016).
    pub description: String,
    /// Referenced ROI Number (3006,0084).
    pub referenced_roi_number: Option<i32>,
    /// Dose Reference Point Coordinates (300A,0018).
    pub point_coordinates: Option<[f32; 3]>,
    /// Dose Reference Type (300A,0020): TARGET/ORGAN_AT_RISK.
    pub ref_type: String,
    /// Target Prescription Dose (300A,0026), Gy.
    pub target_prescription_dose: Option<f32>,
    /// Target Minimum Dose (300A,0025), Gy.
    pub target_min_dose: Option<f32>,
    /// Target Maximum Dose (300A,0027), Gy.
    pub target_max_dose: Option<f32>,
    /// Delivery Maximum Dose (300A,0023), Gy.
    pub delivery_maximum_dose: Option<f32>,
    /// Dose Value Purpose (300A,061D): TRACKING/QA.
    pub dose_value_purpose: String,
    /// Dose Value Interpretation (300A,068B): NOMINAL/ACTUAL.
    pub dose_value_interpretation: String,
    /// Sum of `contributions`, in Gy over the whole plan. `None` when no beam dose
    /// could be attributed to this reference.
    pub calculated_dose: Option<f32>,
    /// Per-beam breakdown that feeds `calculated_dose`.
    pub contributions: Vec<BeamDoseContribution>,
}

#[derive(Debug, Clone)]
pub struct BeamDoseContribution {
    /// Beam Number (300A,00C0) / Referenced Beam Number (300C,0006).
    pub beam_number: i32,
    /// Beam Name (300A,00C2).
    pub beam_name: String,
    /// Fraction Group Number (300A,0071).
    pub fraction_group_number: i32,
    /// Number of Fractions Planned (300A,0078) for the owning fraction group.
    pub fractions: i32,
    /// Beam Dose (300A,0084), Gy per fraction.
    pub beam_dose_per_fraction: f32,
    /// Resolved cumulative dose reference coefficient `coeff(b, d)`.
    pub coefficient: f32,
    /// `fractions × beam_dose_per_fraction × coefficient`, Gy.
    pub dose_total: f32,
}
