//! What an MR series *is* — the weighting, whether fat is suppressed, and which
//! part of the patient it covers (plan-38).
//!
//! MR pixel values carry no physical unit. A CT number is Hounsfield and means
//! the same thing everywhere; an MR intensity means whatever the sequence made
//! it mean, so "bright" and "dark" only have anatomical meaning once the
//! sequence is known. The 3-D surface extraction needs exactly three facts, and
//! nothing else:
//!
//! 1. **region** — a skull estimate is attempted on head series and refused
//!    everywhere else,
//! 2. **fat suppression** — with the scalp fat dark, an outer bright layer
//!    cannot be required,
//! 3. **weighting** — it sets one depth constant, because T1's dark CSF merges
//!    with the skull while T2's bright CSF bounds the inner table sharply.
//!
//! Deliberately **not** an algorithm switch. Everything downstream runs the same
//! code on a T1 as on a T2; what this type moves is a parameter, a gate and a
//! warning. That bounds the cost of a misclassification, which matters because
//! this is a heuristic over tags that vendors fill in inconsistently.
//!
//! [`classify`] takes plain scalars and strings — no DICOM types — so it is
//! directly unit-testable and the tag reading stays in the worker.
//!
//! Text is matched on **whole tokens**, never substrings, for the reason
//! [`crate::ui::mpr_viewer`]'s body-region matcher spells out: `"T2 FLAIR"`
//! contains `"T2"`, and a `contains` cascade would call the most recognisable
//! sequence in neuro MR a T2. FLAIR and STIR are therefore tested *before* the
//! generic T1/T2 vocabulary. Unlike that matcher, tokens here keep their digits
//! — `T1` and `T2` are the vocabulary.

// ── Types ────────────────────────────────────────────────────────────────────

/// The contrast an MR series carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SequenceWeighting {
    T1,
    T2,
    ProtonDensity,
    Flair,
    Stir,
    /// Nothing in the tags said, or they contradicted each other. Callers must
    /// take their conservative branch, never a guess.
    #[default]
    Unknown,
}

impl SequenceWeighting {
    /// Short label for logs and tooltips.
    pub fn label(self) -> &'static str {
        match self {
            SequenceWeighting::T1 => "T1",
            SequenceWeighting::T2 => "T2",
            SequenceWeighting::ProtonDensity => "PD",
            SequenceWeighting::Flair => "FLAIR",
            SequenceWeighting::Stir => "STIR",
            SequenceWeighting::Unknown => "unknown",
        }
    }
}

/// Which part of the patient the series covers, at the coarseness the surface
/// extraction actually acts on. `Other` means "recognised, and it is not a
/// head"; `Unknown` means "nothing said".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnatomicRegion {
    Head,
    Neck,
    Spine,
    Other,
    #[default]
    Unknown,
}

impl AnatomicRegion {
    /// Short label for logs and tooltips.
    pub fn label(self) -> &'static str {
        match self {
            AnatomicRegion::Head => "head",
            AnatomicRegion::Neck => "neck",
            AnatomicRegion::Spine => "spine",
            AnatomicRegion::Other => "other",
            AnatomicRegion::Unknown => "unknown",
        }
    }

    /// Whether a skull estimate may be attempted here. `Unknown` is allowed —
    /// a great many series carry no BodyPartExamined at all, and refusing them
    /// would refuse most head MR; the sandwich test still has to agree.
    pub fn allows_skull_estimate(self) -> bool {
        matches!(self, AnatomicRegion::Head | AnatomicRegion::Unknown)
    }
}

/// Everything the acquisition probe decided about one MR series.
///
/// The timing fields stay `Option`: a missing tag and a written zero must remain
/// distinguishable, or a log line cannot explain why the weighting came out
/// `Unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct MrAcquisition {
    pub weighting: SequenceWeighting,
    pub fat_suppressed: bool,
    pub region: AnatomicRegion,
    pub tr_ms: Option<f64>,
    pub te_ms: Option<f64>,
    pub ti_ms: Option<f64>,
}

impl MrAcquisition {
    /// One line, for the `[3D]` log — a bad render has to be explainable
    /// without a debugger.
    pub fn summary(&self) -> String {
        let ms = |v: Option<f64>| match v {
            Some(v) => format!("{v:.0}"),
            None => "-".to_string(),
        };
        format!(
            "{} region={} fat_sat={} TR={} TE={} TI={}",
            self.weighting.label(),
            self.region.label(),
            self.fat_suppressed,
            ms(self.tr_ms),
            ms(self.te_ms),
            ms(self.ti_ms),
        )
    }
}

// ── Thresholds ───────────────────────────────────────────────────────────────
//
// Milliseconds, all of them. Wide bands on purpose: they separate sequence
// families, they do not identify protocols.

/// Inversion times in this band are T1-preparation (MPRAGE, BRAVO, TFL).
const TI_T1_MIN: f64 = 700.0;
const TI_T1_MAX: f64 = 1300.0;
/// Short inversion — fat nulling.
const TI_STIR_MIN: f64 = 100.0;
const TI_STIR_MAX: f64 = 250.0;
/// Long inversion — fluid nulling.
const TI_FLAIR_MIN: f64 = 1500.0;
/// An inversion-recovery sequence repeats slowly; a short TR alongside a short
/// TI is not STIR.
const TR_LONG: f64 = 1500.0;
/// The TR/TE grid.
const TR_SHORT: f64 = 1000.0;
const TE_SHORT: f64 = 30.0;
const TE_LONG: f64 = 60.0;

// ── Vocabulary ───────────────────────────────────────────────────────────────
//
// Uppercase, one token per entry. Extend from series that classify wrongly;
// that is what these are for.

/// Fluid-nulled. `TIRM` and `dark fluid` are what Siemens writes instead of
/// FLAIR, and a TI-only rule would still catch them — these are for the
/// scanners that omit the inversion time.
const FLAIR_WORDS: &[&str] = &["FLAIR", "TIRM", "DARKFLUID"];
const STIR_WORDS: &[&str] = &["STIR"];
const T1_WORDS: &[&str] = &["T1", "T1W", "T1WI", "MPRAGE", "FSPGR", "BRAVO", "TFL"];
const T2_WORDS: &[&str] = &["T2", "T2W", "T2WI"];
const PD_WORDS: &[&str] = &["PD", "PDW"];

// Deliberately in no list: FSE, TSE, SPACE, VIBE, HASTE, GRE — readout trains
// and vendor sequence families, not contrast. A "T1 FSE" is T1-weighted and
// T1-SPACE exists, so mapping either to T2 is simply wrong. `IR` is absent too:
// it says a sequence inverted, not what the inversion was for.

/// Two words that only mean something as a pair.
const WEIGHTING_PHRASES: &[(&str, &str, SequenceWeighting)] = &[
    ("DARK", "FLUID", SequenceWeighting::Flair),
    ("PROTON", "DENSITY", SequenceWeighting::ProtonDensity),
];

/// Fat-suppression markers. `FS`/`FSAT`/`SFS` are ScanOptions defined terms;
/// the rest appear in descriptions.
const FATSAT_WORDS: &[&str] = &[
    "FS", "FSAT", "SFS", "FATSAT", "SPIR", "SPAIR", "STIR", "TIRM", "DIXON",
];
/// `FAT SAT` and `FAT SUPPRESSED` written apart.
const FATSAT_PHRASES: &[(&str, &str)] = &[("FAT", "SAT"), ("FAT", "SUPPRESSED")];

const HEAD_WORDS: &[&str] = &[
    "HEAD",
    "BRAIN",
    "SKULL",
    "CRANIUM",
    "CRANIAL",
    "CEREBRUM",
    "CEREBELLUM",
    "SELLA",
    "PITUITARY",
    "ORBIT",
    "ORBITS",
    "IAC",
    "TEMPORALBONE",
    "SINUS",
    "SINUSES",
    "FACE",
    "KOPF",
    "SCHAEDEL",
    "SCHÄDEL",
    "HIRN",
    "SCHAEDELBASIS",
    "HYPOPHYSE",
];
const NECK_WORDS: &[&str] = &[
    "NECK",
    "LARYNX",
    "PHARYNX",
    "THYROID",
    "PAROTID",
    "HALS",
    "KEHLKOPF",
    "SCHILDDRUESE",
    "SCHILDDRÜSE",
];
const SPINE_WORDS: &[&str] = &[
    "SPINE",
    "CSPINE",
    "TSPINE",
    "LSPINE",
    "SSPINE",
    "LSSPINE",
    "TLSPINE",
    "SPINAL",
    "VERTEBRA",
    "VERTEBRAE",
    "MYELON",
    "HWS",
    "BWS",
    "LWS",
    "WIRBELSAEULE",
    "WIRBELSÄULE",
];
/// Recognised, and definitely not a head. Only needs to be dense enough to
/// keep an obvious body part out of `Unknown`, because `Unknown` is permissive.
const OTHER_WORDS: &[&str] = &[
    "CHEST",
    "THORAX",
    "LUNG",
    "BREAST",
    "HEART",
    "CARDIAC",
    "ABDOMEN",
    "LIVER",
    "KIDNEY",
    "PANCREAS",
    "PELVIS",
    "PROSTATE",
    "UTERUS",
    "BLADDER",
    "RECTUM",
    "HIP",
    "KNEE",
    "ANKLE",
    "FOOT",
    "SHOULDER",
    "ELBOW",
    "WRIST",
    "HAND",
    "FEMUR",
    "TIBIA",
    "EXTREMITY",
    "BAUCH",
    "BECKEN",
    "LEBER",
    "NIERE",
    "KNIE",
    "SCHULTER",
    "HUEFTE",
    "HÜFTE",
];
/// Region names that only hold as a pair — the single words are ambiguous
/// enough to be absent above (`CERVICAL` is as often the cervix as the neck).
const REGION_PHRASES: &[(&str, &str, AnatomicRegion)] = &[
    ("CERVICAL", "SPINE", AnatomicRegion::Spine),
    ("THORACIC", "SPINE", AnatomicRegion::Spine),
    ("LUMBAR", "SPINE", AnatomicRegion::Spine),
    ("SACRAL", "SPINE", AnatomicRegion::Spine),
    ("WHOLE", "SPINE", AnatomicRegion::Spine),
    ("TEMPORAL", "BONE", AnatomicRegion::Head),
    ("INTERNAL", "AUDITORY", AnatomicRegion::Head),
];

// ── Token matching ───────────────────────────────────────────────────────────

/// Words of a label. Everything that is not a letter or a digit separates, so
/// `t2_tirm_tra_dark-fluid` splits into five tokens and `FS\PFP` into two.
///
/// Digits are kept — unlike the body-region matcher, whose vocabulary has none.
/// Here `T1` and `T2` *are* the vocabulary, and dropping the digit would erase
/// the whole distinction.
fn tokens(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
}

/// A token folded for comparison. Full Unicode uppercasing, not
/// `to_ascii_uppercase`, or the German half of the vocabulary would never match
/// a lower-case `ä`.
fn fold(token: &str) -> String {
    token.chars().flat_map(char::to_uppercase).collect()
}

/// Folded tokens of every string, in order, with the sources kept apart so a
/// phrase cannot straddle two of them.
fn folded_tokens<'a>(sources: impl IntoIterator<Item = &'a str>) -> Vec<Vec<String>> {
    sources
        .into_iter()
        .map(|s| tokens(s).map(fold).collect())
        .collect()
}

/// Whether any source contains one of `words` as a whole token.
fn has_word(sources: &[Vec<String>], words: &[&str]) -> bool {
    sources
        .iter()
        .flatten()
        .any(|t| words.contains(&t.as_str()))
}

/// Whether any source contains `a` immediately followed by `b`.
fn has_phrase(sources: &[Vec<String>], a: &str, b: &str) -> bool {
    sources
        .iter()
        .any(|src| src.windows(2).any(|w| w[0] == a && w[1] == b))
}

// ── Classification ───────────────────────────────────────────────────────────

/// Guess what an MR series is, from the tags a worker read off the first
/// decoded instance. Pure: no DICOM types, no I/O, no logging.
///
/// `scan_options` is (0018,0022), `scanning_sequence` (0018,0020),
/// `description` the Series Description (0008,103E) and `body_part`
/// BodyPartExamined (0018,0015). Any of them may be empty.
pub fn classify(
    tr_ms: Option<f64>,
    te_ms: Option<f64>,
    ti_ms: Option<f64>,
    scan_options: &str,
    scanning_sequence: &str,
    description: &str,
    body_part: &str,
) -> MrAcquisition {
    let desc = folded_tokens([description]);
    let opts = folded_tokens([scan_options, scanning_sequence]);

    let weighting = classify_weighting(tr_ms, te_ms, ti_ms, scanning_sequence, &desc);

    let fat_suppressed = weighting == SequenceWeighting::Stir
        || has_word(&opts, FATSAT_WORDS)
        || has_word(&desc, FATSAT_WORDS)
        || FATSAT_PHRASES
            .iter()
            .any(|(a, b)| has_phrase(&desc, a, b) || has_phrase(&opts, a, b));

    // BodyPartExamined is the intended field, but it is empty in a large share
    // of real series, so the description stands in when it says nothing.
    let mut region = classify_region(&folded_tokens([body_part]));
    if region == AnatomicRegion::Unknown {
        region = classify_region(&desc);
    }

    MrAcquisition {
        weighting,
        fat_suppressed,
        region,
        tr_ms,
        te_ms,
        ti_ms,
    }
}

/// The weighting cascade. Inversion time first, because it is the one timing
/// parameter that is unambiguous; the TR/TE grid second; text last.
fn classify_weighting(
    tr_ms: Option<f64>,
    te_ms: Option<f64>,
    ti_ms: Option<f64>,
    scanning_sequence: &str,
    desc: &[Vec<String>],
) -> SequenceWeighting {
    if let Some(ti) = ti_ms {
        // The single most important rule here. An MPRAGE or a BRAVO is as
        // T1-weighted as MR gets, but vendors write the *shot* TR (~1900-2300
        // ms) into (0018,0080), and a plain TR/TE cascade would call that
        // proton density.
        if (TI_T1_MIN..=TI_T1_MAX).contains(&ti) {
            return SequenceWeighting::T1;
        }
        // Short inversion nulls fat. A short TR alongside it is not STIR;
        // a missing TR is inconclusive rather than disqualifying.
        if (TI_STIR_MIN..=TI_STIR_MAX).contains(&ti) && tr_ms.is_none_or(|tr| tr >= TR_LONG) {
            return SequenceWeighting::Stir;
        }
        // On TI alone, not on TI *and* the word FLAIR: Siemens writes `TIRM`
        // or `dark-fluid` and would be missed.
        if ti >= TI_FLAIR_MIN {
            return SequenceWeighting::Flair;
        }
    }

    // An inversion-recovery sequence whose TI was not written has a TR that
    // describes the shot, not the contrast — the grid below would misread it,
    // so let the text speak first.
    let inversion_recovery = folded_tokens([scanning_sequence])
        .iter()
        .flatten()
        .any(|t| t == "IR");

    if !inversion_recovery && let (Some(tr), Some(te)) = (tr_ms, te_ms) {
        if tr < TR_SHORT && te < TE_SHORT {
            return SequenceWeighting::T1;
        }
        if tr >= TR_LONG && te >= TE_LONG {
            return SequenceWeighting::T2;
        }
        if tr >= TR_LONG && te < TE_SHORT {
            return SequenceWeighting::ProtonDensity;
        }
    }

    weighting_from_text(desc)
}

/// Text fallback. FLAIR and STIR are tested **before** T1/T2: `"T2 FLAIR"`
/// names both, and the fluid nulling is the contrast that matters.
fn weighting_from_text(desc: &[Vec<String>]) -> SequenceWeighting {
    for (a, b, w) in WEIGHTING_PHRASES {
        if has_phrase(desc, a, b) {
            return *w;
        }
    }
    for (words, w) in [
        (FLAIR_WORDS, SequenceWeighting::Flair),
        (STIR_WORDS, SequenceWeighting::Stir),
        (T1_WORDS, SequenceWeighting::T1),
        (T2_WORDS, SequenceWeighting::T2),
        (PD_WORDS, SequenceWeighting::ProtonDensity),
    ] {
        if has_word(desc, words) {
            return w;
        }
    }
    SequenceWeighting::Unknown
}

/// The region a set of folded tokens points at. Several may match — `HEAD_NECK`
/// is one string naming two — and the *narrower* answer wins, because every
/// consumer of this field uses it to decide whether to attempt something, and
/// abstaining costs a picture while overreaching costs a wrong one.
fn classify_region(sources: &[Vec<String>]) -> AnatomicRegion {
    let mut hit = [false; 4]; // Head, Neck, Spine, Other
    for (words, region) in [
        (HEAD_WORDS, AnatomicRegion::Head),
        (NECK_WORDS, AnatomicRegion::Neck),
        (SPINE_WORDS, AnatomicRegion::Spine),
        (OTHER_WORDS, AnatomicRegion::Other),
    ] {
        if has_word(sources, words) {
            hit[region as usize] = true;
        }
    }
    for (a, b, region) in REGION_PHRASES {
        if has_phrase(sources, a, b) {
            hit[*region as usize] = true;
        }
    }
    for region in [
        AnatomicRegion::Spine,
        AnatomicRegion::Other,
        AnatomicRegion::Neck,
        AnatomicRegion::Head,
    ] {
        if hit[region as usize] {
            return region;
        }
    }
    AnatomicRegion::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything unset — the shape most tests only vary one field of.
    fn classify_desc(description: &str) -> MrAcquisition {
        classify(None, None, None, "", "", description, "")
    }

    #[test]
    fn mprage_is_t1_despite_long_tr() {
        // The shot TR of an MPRAGE reads like proton density on a TR/TE grid.
        let a = classify(Some(2300.0), Some(3.0), Some(900.0), "", "GR\\IR", "", "");
        assert_eq!(a.weighting, SequenceWeighting::T1);
    }

    #[test]
    fn siemens_dark_fluid_is_flair() {
        let a = classify(
            Some(9000.0),
            Some(90.0),
            Some(2500.0),
            "",
            "SE\\IR",
            "t2_tirm_tra_dark-fluid",
            "",
        );
        assert_eq!(a.weighting, SequenceWeighting::Flair);
    }

    #[test]
    fn stir_sets_fat_suppressed() {
        let a = classify(Some(4000.0), Some(60.0), Some(160.0), "", "SE\\IR", "", "");
        assert_eq!(a.weighting, SequenceWeighting::Stir);
        assert!(a.fat_suppressed);
    }

    #[test]
    fn t2_flair_does_not_classify_as_t2() {
        // The `.contains()` trap: "T2 FLAIR" holds "T2".
        assert_eq!(
            classify_desc("T2 FLAIR").weighting,
            SequenceWeighting::Flair
        );
        assert_eq!(
            classify_desc("AX T2 FLAIR FS").weighting,
            SequenceWeighting::Flair
        );
    }

    #[test]
    fn fse_and_space_do_not_imply_t2() {
        // Readout trains say nothing about contrast.
        assert_eq!(classify_desc("T1 FSE").weighting, SequenceWeighting::T1);
        assert_eq!(classify_desc("T1_SPACE").weighting, SequenceWeighting::T1);
    }

    #[test]
    fn scan_options_fs_sets_fat_suppressed() {
        let a = classify(Some(500.0), Some(10.0), None, "FS\\PFP", "SE", "", "");
        assert!(a.fat_suppressed);
        assert_eq!(a.weighting, SequenceWeighting::T1);
        // And nothing in a plain series turns it on.
        assert!(!classify(Some(500.0), Some(10.0), None, "PFP", "SE", "", "").fat_suppressed);
    }

    #[test]
    fn region_falls_back_to_description_when_bodypart_is_blank() {
        let a = classify(None, None, None, "", "", "MR Brain axial", "");
        assert_eq!(a.region, AnatomicRegion::Head);
        // BodyPartExamined wins when it is there.
        let b = classify(None, None, None, "", "", "MR Brain axial", "LSPINE");
        assert_eq!(b.region, AnatomicRegion::Spine);
    }

    #[test]
    fn missing_tags_classify_as_unknown_not_zero() {
        let a = classify(None, None, None, "", "", "", "");
        assert_eq!(a.weighting, SequenceWeighting::Unknown);
        assert_eq!(a.region, AnatomicRegion::Unknown);
        assert!(!a.fat_suppressed);
        assert_eq!(a.tr_ms, None);
        assert_eq!(a.te_ms, None);
        assert_eq!(a.ti_ms, None);
        // Unknown is permissive for the skull gate; a named other region is not.
        assert!(a.region.allows_skull_estimate());
        assert!(
            !classify(None, None, None, "", "", "", "LSPINE")
                .region
                .allows_skull_estimate()
        );
    }

    #[test]
    fn plain_tr_te_grid() {
        let t1 = classify(Some(500.0), Some(10.0), None, "", "SE", "", "");
        assert_eq!(t1.weighting, SequenceWeighting::T1);
        let t2 = classify(Some(4000.0), Some(90.0), None, "", "SE", "", "");
        assert_eq!(t2.weighting, SequenceWeighting::T2);
        let pd = classify(Some(3000.0), Some(12.0), None, "", "SE", "", "");
        assert_eq!(pd.weighting, SequenceWeighting::ProtonDensity);
    }

    #[test]
    fn head_and_neck_takes_the_narrower_answer() {
        // Refusing a skull estimate costs a picture; attempting one on a neck
        // series costs a wrong picture.
        let a = classify(None, None, None, "", "", "", "HEAD_NECK");
        assert_eq!(a.region, AnatomicRegion::Neck);
        assert!(!a.region.allows_skull_estimate());
    }

    #[test]
    fn region_phrases_need_both_words() {
        assert_eq!(
            classify(None, None, None, "", "", "Sag CERVICAL SPINE", "").region,
            AnatomicRegion::Spine
        );
        // "Cervical" alone is as often the cervix as the neck — it abstains.
        assert_eq!(
            classify(None, None, None, "", "", "cervical", "").region,
            AnatomicRegion::Unknown
        );
    }
}
