//! The de-identification job configuration — the six controls of plan-33 §1.1
//! plus the custom rules, and the presets that set them in one click.
//!
//! One patient per job (§1.2), so `Fixed` is a single replacement identity for
//! the whole run and there is no per-patient numbering to keep. The engine is
//! identity-agnostic; a multi-patient batch mode would add a numbering policy
//! here and nothing else.

use serde::{Deserialize, Serialize};

use super::profile::ProfileOptions;

/// How to replace an identifying string attribute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReplaceMode {
    /// Zero-length value (PS3.15 `Z`).
    Remove,
    /// A fixed replacement value used for the whole job.
    Fixed(String),
}

/// Patient birth date is handled apart from the general date policy, because
/// it is the one date whose precision matters most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BirthDateMode {
    /// Zero length — the Basic Profile action.
    Remove,
    /// `YYYY0101`.
    YearOnly,
    Keep,
}

/// UID replacement policy (plan-33 §4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UidMode {
    /// Replace consistently, deriving each new UID from the job seed. A `None`
    /// seed means "draw a fresh random one when the job starts".
    Remap { seed: Option<String> },
    /// PS3.15 *Retain UIDs Option* — the copy keeps the original identity.
    Retain,
}

/// Date policy (plan-33 §5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DateMode {
    /// Dates follow the table (`Z`/`X`) — the Basic Profile.
    Remove,
    /// Every `DA`/`DT` value shifted by the same offset; `TM` untouched.
    ShiftFixed { days: i64 },
    /// Offset chosen so the earliest StudyDate in the scope lands on `anchor`
    /// (`YYYYMMDD`). Resolved to a `ShiftFixed` before the worker starts.
    ShiftToAnchor { anchor: [u8; 8] },
    /// One offset for the whole job, drawn deterministically from the seed.
    ShiftRandom { max_days: i64 },
    /// PS3.15 *Retain Longitudinal Full Dates* — dates untouched.
    Keep,
}

impl DateMode {
    /// True for the modes that keep dates in a shifted form, which is the
    /// *Retain Longitudinal Modified Dates* option.
    pub fn is_modified_dates(self) -> bool {
        matches!(
            self,
            Self::ShiftFixed { .. } | Self::ShiftToAnchor { .. } | Self::ShiftRandom { .. }
        )
    }

    /// True for *Retain Longitudinal Full Dates*.
    pub fn is_full_dates(self) -> bool {
        matches!(self, Self::Keep)
    }
}

/// Private attribute policy (plan-33 §8 step 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PrivateMode {
    /// Remove every odd-group element.
    RemoveAll,
    /// PS3.15 *Retain Safe Private Option* — keep the Table E.3-1 blocks.
    RetainSafe,
    /// Keep every private attribute. Not a PS3.15 profile.
    Retain,
}

/// The quick settings of the tab. Editing any field switches to `Custom`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Preset {
    /// Basic Profile, everything on.
    Full,
    /// Basic + Retain Longitudinal (Modified Dates) + Patient Characteristics
    /// + Device Identity.
    Research,
    /// New Patient Name/ID + UID remap, everything else kept. **Not** a PS3.15
    /// profile, and labelled as such in the UI.
    Pseudonymize,
    Custom,
}

impl Preset {
    /// The presets offered in the tab, in the order they are shown. `Custom` is
    /// not offered: it is what the tab switches to when a setting is edited,
    /// never something the operator picks.
    pub const OFFERED: [Preset; 3] = [Preset::Full, Preset::Research, Preset::Pseudonymize];

    pub fn label(self) -> &'static str {
        match self {
            Preset::Full => "Full de-identification",
            Preset::Research => "Research (retain dates & characteristics)",
            Preset::Pseudonymize => "Pseudonymize only (not a PS3.15 profile)",
            Preset::Custom => "Custom",
        }
    }

    /// One line explaining what the preset does, for the combo's hover text.
    pub fn description(self) -> &'static str {
        match self {
            Preset::Full => {
                "PS3.15 Basic Application Level Confidentiality Profile with no retain \
                 options: identity replaced, patient characteristics removed, UIDs \
                 replaced, dates removed, private attributes removed."
            }
            Preset::Research => {
                "Basic Profile plus the Retain Longitudinal Temporal Information \
                 (Modified Dates), Retain Patient Characteristics and Retain Device \
                 Identity options — the usual trade for research data."
            }
            Preset::Pseudonymize => {
                "Replaces the patient identity and the UIDs and keeps everything else. \
                 This is NOT a PS3.15 profile and leaves identifying information in \
                 place — use it only when you know the rest of the data is safe."
            }
            Preset::Custom => "Settings edited by hand.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeidConfig {
    pub preset: Preset,
    // 1 — identity
    pub patient_name: ReplaceMode,
    pub patient_id: ReplaceMode,
    /// Also replace AccessionNumber, StudyID, OtherPatientIDs, …
    pub other_ids: bool,
    // 2 — characteristics
    pub retain_patient_characteristics: bool,
    pub birth_date: BirthDateMode,
    // 3 — UIDs
    pub uids: UidMode,
    // 4 — dates
    pub dates: DateMode,
    // 5 — private
    pub private: PrivateMode,
    // 6 — the rest
    pub retain_device_identity: bool,
    pub retain_institution_identity: bool,
    /// PS3.15 *Clean Descriptors Option*.
    ///
    /// Real cleaning — replacing a descriptor with a value of similar meaning
    /// that carries no identifying information — is out of scope, so this flag
    /// cannot make the engine keep a descriptor it would otherwise remove. It
    /// is carried so the setting round-trips through saved profiles and so the
    /// provenance stamp can state whether the operator asked for it.
    pub clean_descriptors: bool,
    // custom
    pub rules: Vec<String>,
}

impl Default for DeidConfig {
    fn default() -> Self {
        Self::preset(Preset::Full)
    }
}

impl DeidConfig {
    pub fn preset(preset: Preset) -> Self {
        let base = Self {
            preset,
            patient_name: ReplaceMode::Fixed("ANONYMOUS".to_owned()),
            patient_id: ReplaceMode::Fixed("ANON001".to_owned()),
            other_ids: true,
            retain_patient_characteristics: false,
            birth_date: BirthDateMode::Remove,
            uids: UidMode::Remap { seed: None },
            dates: DateMode::Remove,
            private: PrivateMode::RemoveAll,
            retain_device_identity: false,
            retain_institution_identity: false,
            clean_descriptors: true,
            rules: Vec::new(),
        };
        match preset {
            Preset::Full | Preset::Custom => base,
            Preset::Research => Self {
                retain_patient_characteristics: true,
                retain_device_identity: true,
                dates: DateMode::ShiftFixed { days: -3650 },
                ..base
            },
            Preset::Pseudonymize => Self {
                retain_patient_characteristics: true,
                birth_date: BirthDateMode::Keep,
                dates: DateMode::Keep,
                private: PrivateMode::Retain,
                retain_device_identity: true,
                retain_institution_identity: true,
                clean_descriptors: false,
                ..base
            },
        }
    }

    /// Which Table E.1-1 option columns this configuration turns on.
    pub fn profile_options(&self) -> ProfileOptions {
        ProfileOptions {
            retain_device_identity: self.retain_device_identity,
            retain_institution_identity: self.retain_institution_identity,
            retain_patient_characteristics: self.retain_patient_characteristics,
            retain_longitudinal_full_dates: self.dates.is_full_dates(),
            retain_longitudinal_modified_dates: self.dates.is_modified_dates(),
            retain_uids: matches!(self.uids, UidMode::Retain),
            clean_descriptors: self.clean_descriptors,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_map_to_profile_options() {
        let full = DeidConfig::preset(Preset::Full).profile_options();
        assert!(!full.retain_patient_characteristics);
        assert!(!full.retain_uids);
        assert!(!full.retain_longitudinal_full_dates);
        assert!(!full.retain_longitudinal_modified_dates);

        let research = DeidConfig::preset(Preset::Research).profile_options();
        assert!(research.retain_patient_characteristics);
        assert!(research.retain_device_identity);
        assert!(research.retain_longitudinal_modified_dates);
        assert!(!research.retain_longitudinal_full_dates);

        let pseudo = DeidConfig::preset(Preset::Pseudonymize).profile_options();
        assert!(pseudo.retain_longitudinal_full_dates);
        assert!(!pseudo.retain_longitudinal_modified_dates);
        // Pseudonymize still remaps UIDs — that is the point of it.
        assert!(!pseudo.retain_uids);
    }

    #[test]
    fn retain_uids_follows_the_uid_mode() {
        let mut config = DeidConfig::default();
        assert!(!config.profile_options().retain_uids);
        config.uids = UidMode::Retain;
        assert!(config.profile_options().retain_uids);
    }

    /// Full and Modified dates are mutually exclusive options.
    #[test]
    fn date_modes_pick_one_column() {
        for mode in [
            DateMode::Remove,
            DateMode::ShiftFixed { days: 10 },
            DateMode::ShiftToAnchor {
                anchor: *b"20000101",
            },
            DateMode::ShiftRandom { max_days: 365 },
            DateMode::Keep,
        ] {
            assert!(
                !(mode.is_full_dates() && mode.is_modified_dates()),
                "{mode:?} claims both date options"
            );
        }
    }
}
