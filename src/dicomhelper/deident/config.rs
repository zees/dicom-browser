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

    /// Settings that deviate from the Basic Application Level Confidentiality
    /// Profile with **no PS3.15 option to cover them**, shortest-first.
    ///
    /// Every other retain switch maps onto a CID 7050 option code, so a run
    /// using them still implements the Basic Profile *with options* and may say
    /// so. These two do not:
    ///
    /// * *Retain all private attributes* — PS3.15 defines only *Retain Safe
    ///   Private* (`113111`), for the blocks on Table E.3.10-1. Keeping every
    ///   private attribute is not an option of the profile, and the profile
    ///   requires removing them.
    /// * *Keep the patient birth date* — `(0010,0030)` is `Z` in Table E.1-1
    ///   with no `K` under Retain Patient Characteristics, unlike PatientSex
    ///   and PatientAge which have one.
    ///
    /// Empty means the run can honestly claim the profile. Each string is a
    /// component of the multi-valued DeidentificationMethod (0012,0063), so it
    /// must stay inside the 64 characters of VR `LO`.
    ///
    /// Custom rules are deliberately not considered: a rule that re-introduced
    /// an identifier would break the claim too, but rules are arbitrary and
    /// cannot be judged mechanically. The operator wrote them.
    pub fn profile_deviations(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if matches!(self.private, PrivateMode::Retain) {
            out.push("Private attributes retained");
        }
        if matches!(self.birth_date, BirthDateMode::Keep) {
            out.push("Patient birth date retained");
        }
        out
    }

    /// True when the run implements the Basic Profile and may say so in
    /// DeidentificationMethodCodeSequence.
    pub fn claims_basic_profile(&self) -> bool {
        self.profile_deviations().is_empty()
    }

    /// The UID seed this config would run with, when it has one.
    pub fn seed(&self) -> Option<&str> {
        match &self.uids {
            UidMode::Remap { seed } => seed.as_deref(),
            UidMode::Retain => None,
        }
    }

    /// Drop the UID seed, so the next run draws a fresh random one.
    pub fn clear_seed(&mut self) {
        if let UidMode::Remap { seed } = &mut self.uids {
            *seed = None;
        }
    }
}

// ---------------------------------------------------------------------------
// Saved profiles
// ---------------------------------------------------------------------------

/// One configuration the operator saved under a name.
///
/// The built-in [`Preset`]s are starting points compiled into the binary; a
/// profile is a whole [`DeidConfig`] — identity, dates, private policy and the
/// custom rules — kept so a recurring job is set up once rather than every time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeidProfile {
    pub name: String,
    pub config: DeidConfig,
}

impl DeidProfile {
    /// True when the saved config carries a UID seed.
    ///
    /// Saving the seed is usually the point — the same seed maps the same UIDs
    /// to the same new values, which is what links a follow-up study to the one
    /// anonymized months earlier. It is also linkage material at rest: anyone
    /// holding this file *and* the source archive can recompute the mapping. So
    /// the operator chooses per profile, and the UI marks the ones that carry
    /// one.
    pub fn has_seed(&self) -> bool {
        self.config.seed().is_some()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeidProfiles {
    pub profiles: Vec<DeidProfile>,
}

impl DeidProfiles {
    fn path() -> std::path::PathBuf {
        crate::config::config_dir().join("deident_profiles.json")
    }

    /// Read the saved profiles, or an empty set when the file is missing or
    /// unreadable. A corrupt file must not stop the tool from running: the
    /// operator can still work from the built-in presets.
    pub fn load_or_default() -> Self {
        let path = Self::path();
        if !path.exists() {
            return Self::default();
        }
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                log::warn!("de-identification profiles at {}: {e}", path.display());
                Self::default()
            }),
            Err(e) => {
                log::warn!("reading {}: {e}", path.display());
                Self::default()
            }
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("creating {}: {e}", parent.display()))?;
        }
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| format!("serializing de-identification profiles: {e}"))?;
        std::fs::write(&path, text).map_err(|e| format!("writing {}: {e}", path.display()))
    }

    pub fn get(&self, name: &str) -> Option<&DeidProfile> {
        self.profiles.iter().find(|p| p.name == name)
    }

    /// Add `config` under `name`, replacing a profile of the same name. Saving
    /// over an existing name is how a profile is edited, so it is a replace
    /// rather than a second entry with a duplicate name.
    pub fn insert(&mut self, name: String, config: DeidConfig) {
        match self.profiles.iter_mut().find(|p| p.name == name) {
            Some(existing) => existing.config = config,
            None => self.profiles.push(DeidProfile { name, config }),
        }
        self.profiles.sort_by(|a, b| a.name.cmp(&b.name));
    }

    pub fn remove(&mut self, name: &str) {
        self.profiles.retain(|p| p.name != name);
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

    #[test]
    fn profiles_insert_replaces_by_name() {
        let mut profiles = DeidProfiles::default();
        profiles.insert("trial".to_owned(), DeidConfig::preset(Preset::Full));
        profiles.insert("trial".to_owned(), DeidConfig::preset(Preset::Research));
        assert_eq!(
            profiles.profiles.len(),
            1,
            "same name must replace, not duplicate"
        );
        assert_eq!(
            profiles.get("trial").unwrap().config.preset,
            Preset::Research
        );
    }

    #[test]
    fn profiles_stay_sorted_and_removable() {
        let mut profiles = DeidProfiles::default();
        for name in ["zeta", "alpha", "mid"] {
            profiles.insert(name.to_owned(), DeidConfig::default());
        }
        let names: Vec<&str> = profiles.profiles.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["alpha", "mid", "zeta"]);
        profiles.remove("mid");
        assert!(profiles.get("mid").is_none());
        assert_eq!(profiles.profiles.len(), 2);
    }

    /// A profile round-trips through JSON with its rules and seed intact —
    /// that is the whole point of saving one.
    #[test]
    fn profile_roundtrips_through_json() {
        let mut config = DeidConfig::preset(Preset::Research);
        config.uids = UidMode::Remap {
            seed: Some("trial-abc".to_owned()),
        };
        config.rules = vec!["(0008,1030)=Anonymized".to_owned()];
        config.patient_id = ReplaceMode::Fixed("ABC-001".to_owned());

        let mut profiles = DeidProfiles::default();
        profiles.insert("trial".to_owned(), config.clone());
        let text = serde_json::to_string(&profiles).expect("serialize");
        let back: DeidProfiles = serde_json::from_str(&text).expect("deserialize");

        let restored = back.get("trial").expect("profile survives the round trip");
        assert_eq!(restored.config, config);
        assert!(restored.has_seed());
    }

    #[test]
    fn seed_can_be_dropped_before_saving() {
        let mut config = DeidConfig {
            uids: UidMode::Remap {
                seed: Some("secret".to_owned()),
            },
            ..Default::default()
        };
        assert_eq!(config.seed(), Some("secret"));
        config.clear_seed();
        assert_eq!(config.seed(), None);
        // Clearing the seed must not turn UID replacement off.
        assert!(matches!(config.uids, UidMode::Remap { .. }));
    }

    /// Retain-UIDs has no seed to save, and asking for one must not panic or
    /// silently switch the mode.
    #[test]
    fn retain_uids_has_no_seed() {
        let mut config = DeidConfig {
            uids: UidMode::Retain,
            ..Default::default()
        };
        assert_eq!(config.seed(), None);
        config.clear_seed();
        assert!(matches!(config.uids, UidMode::Retain));
    }

    /// The presets that keep private attributes or the birth date cannot claim
    /// the Basic Profile; the ones that only use retain *options* can.
    #[test]
    fn only_covered_presets_claim_the_profile() {
        assert!(DeidConfig::preset(Preset::Full).claims_basic_profile());
        assert!(
            DeidConfig::preset(Preset::Research).claims_basic_profile(),
            "Research uses retain options, each of which has a CID 7050 code"
        );
        let pseudo = DeidConfig::preset(Preset::Pseudonymize);
        assert!(!pseudo.claims_basic_profile());
        assert_eq!(
            pseudo.profile_deviations(),
            ["Private attributes retained", "Patient birth date retained"]
        );
    }

    /// Retaining only the *safe* private blocks is a real PS3.15 option, so it
    /// is not a deviation.
    #[test]
    fn retain_safe_private_is_not_a_deviation() {
        let config = DeidConfig {
            private: PrivateMode::RetainSafe,
            ..Default::default()
        };
        assert!(config.claims_basic_profile());
    }

    /// Each deviation string is a component of a VR `LO` value.
    #[test]
    fn deviation_strings_fit_lo() {
        let config = DeidConfig::preset(Preset::Pseudonymize);
        for text in config.profile_deviations() {
            assert!(text.len() <= 64, "{text:?} exceeds VR LO");
        }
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
