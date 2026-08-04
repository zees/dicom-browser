//! Which part of the patient a plan treats — guessed from the words the plan
//! carries (plan-27).
//!
//! The linac room ([`super::linac_room`]) has to put the isocenter *somewhere*
//! on the mannequin. Nothing in an RT Plan states that geometrically: the
//! isocenter is a point in patient space and the mannequin is a drawing, and no
//! coordinate relates them. What a plan usually does carry is the site's
//! *name*, in one or more of half a dozen free-text fields.
//!
//! So this is a guess, made explicitly and cheaply:
//!
//! 1. A **Treatment Site Code Sequence** entry that classifies decides it
//!    outright — a coded field beats every keyword.
//! 2. Otherwise the text sources are scored, each source class contributing to
//!    a region **at most once**, so twelve abdominal organ contours cannot
//!    outvote one `PTV_Prostate`.
//! 3. A tie or a blank returns `None`, and the room keeps the placement it had
//!    before any of this existed.
//!
//! Being wrong costs a picture, not a number: the MLC pane's angle read-out and
//! the beam-plane image behind the badge remain the authority.
//!
//! Matching is on **whole tokens**, never substrings. `EAR` is a substring of
//! `HEART` and `HIP` of `WHIPPLE`; that class of bug is the reason the
//! vocabulary is compared token by token, with a short list of two-word phrases
//! for the terms that need them.

use crate::model::{PlanSite, RtPlan, Structure3D};

/// The three positions the figure can take on the couch.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum BodyRegion {
    Head,
    Torso,
    Pelvis,
}

// ---------------------------------------------------------------------------
// Vocabulary
// ---------------------------------------------------------------------------

// Uppercase, one word per entry, English and German side by side — the labels
// in real plans are frequently German. Expect to extend these from plans that
// classify wrongly; that is what they are for.

const HEAD_WORDS: &[&str] = &[
    "BRAIN",
    "CEREBRUM",
    "CEREBELLUM",
    "BRAINSTEM",
    "CHIASM",
    "OPTIC",
    "EYE",
    "EYES",
    "LENS",
    "RETINA",
    "ORBIT",
    "COCHLEA",
    "EAR",
    "PAROTID",
    "PITUITARY",
    "HYPOPHYSIS",
    "SKULL",
    "CRANIUM",
    "CRANIAL",
    "SCALP",
    "GLIOMA",
    "GLIOBLASTOMA",
    "GBM",
    "MENINGIOMA",
    "HIRN",
    "GEHIRN",
    "KLEINHIRN",
    "HIRNSTAMM",
    "KOPF",
    "AUGE",
    "AUGEN",
    "LINSE",
    "SCHAEDEL",
    "SCHÄDEL",
    "SEHNERV",
    "OHR",
    "HYPOPHYSE",
];

const TORSO_WORDS: &[&str] = &[
    "LUNG",
    "LUNGS",
    "PULMO",
    "PULMONARY",
    "HEART",
    "CARDIAC",
    "LIVER",
    "HEPAR",
    "HEPATIC",
    "PANCREAS",
    "KIDNEY",
    "KIDNEYS",
    "RENAL",
    "STOMACH",
    "GASTRIC",
    "SPLEEN",
    "OESOPHAGUS",
    "ESOPHAGUS",
    "AORTA",
    "MEDIASTINUM",
    "MEDIASTINAL",
    "THORAX",
    "THORACIC",
    "BREAST",
    "MAMMA",
    "RIB",
    "RIBS",
    "DIAPHRAGM",
    "ABDOMEN",
    "ABDOMINAL",
    "DUODENUM",
    "GALLBLADDER",
    "ADRENAL",
    "BRONCHUS",
    "TRACHEA",
    "LUNGE",
    "LUNGEN",
    "HERZ",
    "LEBER",
    "NIERE",
    "NIEREN",
    "MAGEN",
    "MILZ",
    "BAUCH",
    "SPEISEROEHRE",
    "SPEISERÖHRE",
    "BRUST",
    "ZWERCHFELL",
    "BAUCHSPEICHELDRUESE",
    "BAUCHSPEICHELDRÜSE",
];

const PELVIS_WORDS: &[&str] = &[
    "PROSTATE",
    "PROSTATA",
    "BLADDER",
    "RECTUM",
    "RECTAL",
    "URETHRA",
    "SEMINAL",
    "VESICLE",
    "HIP",
    "FEMUR",
    "FEMORAL",
    "FEMORALHEAD",
    "UTERUS",
    "CERVIX",
    "OVARY",
    "OVARIES",
    "VAGINA",
    "VULVA",
    "ANAL",
    "ANUS",
    "SIGMOID",
    "COCCYX",
    "SACRUM",
    "SACRAL",
    "PELVIS",
    "PELVIC",
    "TESTIS",
    "PENILE",
    "BLASE",
    "HARNBLASE",
    "REKTUM",
    "ENDDARM",
    "HUEFTE",
    "HÜFTE",
    "GEBAERMUTTER",
    "GEBÄRMUTTER",
    "BECKEN",
    "EIERSTOCK",
    "HODEN",
    "STEISSBEIN",
];

/// Stems matched **inside** a token, for the compounds German writes as one
/// word: `Prostatakarzinom`, `Hirnmetastasen`, `Schädelbasis`, `Lungen-CA`.
///
/// This is the substring matching the rest of the module forbids, so every
/// entry is deliberate and the rules are narrow: at least five characters, and
/// checked against the compounds it could wrongly land inside. `BLASE` is
/// absent for exactly that reason — it sits inside *Gallenblase*, which is a
/// liver-side organ, so bladder stays a whole-token match. `HIRN` is four
/// characters and admitted anyway: it is the single most common German head
/// stem, and no word in this domain contains it accidentally.
const STEMS: &[(&str, BodyRegion)] = &[
    ("HIRN", BodyRegion::Head),
    ("SCHÄDEL", BodyRegion::Head),
    ("GLIOBLASTOM", BodyRegion::Head),
    ("MENINGEOM", BodyRegion::Head),
    ("MENINGIOM", BodyRegion::Head),
    ("CEREBR", BodyRegion::Head),
    ("KRANIO", BodyRegion::Head),
    ("LEBER", BodyRegion::Torso),
    ("LUNGE", BodyRegion::Torso),
    ("NIERE", BodyRegion::Torso),
    ("MAGEN", BodyRegion::Torso),
    ("PANKREAS", BodyRegion::Torso),
    ("MAMMA", BodyRegion::Torso),
    ("OESOPHAG", BodyRegion::Torso),
    ("ESOPHAG", BodyRegion::Torso),
    ("THORA", BodyRegion::Torso),
    ("ABDOMIN", BodyRegion::Torso),
    ("PROSTAT", BodyRegion::Pelvis),
    ("BECKEN", BodyRegion::Pelvis),
    ("REKTUM", BodyRegion::Pelvis),
    ("REKTAL", BodyRegion::Pelvis),
    ("HARNBLASE", BodyRegion::Pelvis),
    ("GEBÄRMUTT", BodyRegion::Pelvis),
    ("ZERVIX", BodyRegion::Pelvis),
];

/// Terms that only mean something as a pair. The single words in them are
/// deliberately absent from the lists above (`STEM`, `EQUINA`, `SEMINALIS`).
const PHRASES: &[(&str, &str, BodyRegion)] = &[
    ("BRAIN", "STEM", BodyRegion::Head),
    ("OPTIC", "NERVE", BodyRegion::Head),
    ("HEAD", "NECK", BodyRegion::Head),
    ("CAUDA", "EQUINA", BodyRegion::Torso),
    ("SPINAL", "CANAL", BodyRegion::Torso),
    ("FEMORAL", "HEAD", BodyRegion::Pelvis),
    ("VESICULA", "SEMINALIS", BodyRegion::Pelvis),
];

// Deliberately in no list: SPINE, CORD, SPINALCORD, NODE, LN, PTV, CTV, GTV,
// ITV, BODY, EXTERNAL, SKIN, MARKER, ISO, BOOST. They span the whole patient or
// say nothing about the site, and a word that is ambiguous should abstain
// rather than vote. `HEAD` alone is in no list either — it is half of "femoral
// head" as often as it is half of "head and neck", so it only counts as a
// phrase.

// ---------------------------------------------------------------------------
// Matching
// ---------------------------------------------------------------------------

/// Words of a label. Everything that is not a letter separates — digits
/// included, so a dose glued onto a name still splits: `PTV_Brain60` → `PTV`,
/// `Brain`. No entry in the vocabulary contains a digit, so nothing is lost.
fn tokens(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphabetic())
        .filter(|t| !t.is_empty())
}

/// A token folded for comparison. Full Unicode uppercasing, not
/// `to_ascii_uppercase`, or the German half of the vocabulary would never match
/// a lower-case `ä`.
fn fold(token: &str) -> String {
    token.chars().flat_map(char::to_uppercase).collect()
}

/// Which regions one string points at. A string can point at several — `Lung`
/// and `Liver` in one label is a real thing — and each is counted.
fn regions_in(s: &str, hit: &mut [bool; 3]) {
    let mut prev: Option<String> = None;
    for token in tokens(s) {
        let token = fold(token);
        for (region, words) in [
            (BodyRegion::Head, HEAD_WORDS),
            (BodyRegion::Torso, TORSO_WORDS),
            (BodyRegion::Pelvis, PELVIS_WORDS),
        ] {
            if words.contains(&token.as_str()) {
                hit[region as usize] = true;
            }
        }
        for (stem, region) in STEMS {
            if token.contains(stem) {
                hit[*region as usize] = true;
            }
        }
        if let Some(prev) = &prev {
            for (a, b, region) in PHRASES {
                if prev == a && token == *b {
                    hit[*region as usize] = true;
                }
            }
        }
        prev = Some(token);
    }
}

/// Regions any of `strings` points at, as one set — this is what makes a source
/// class count **once**: a hundred organ names still cast one vote per region.
fn regions_in_all<'a>(strings: impl IntoIterator<Item = &'a str>) -> [bool; 3] {
    let mut hit = [false; 3];
    for s in strings {
        regions_in(s, &mut hit);
    }
    hit
}

// ---------------------------------------------------------------------------
// Evidence
// ---------------------------------------------------------------------------

/// Everything the guess is made from, borrowed from the loaded plan and
/// structure set.
pub(super) struct SiteEvidence<'a> {
    site: Option<&'a PlanSite>,
    /// Plan label, description, beam names and descriptions, dose reference
    /// descriptions.
    plan_text: Vec<&'a str>,
    /// ROI names whose interpreted type (or name) says target.
    target_rois: Vec<&'a str>,
    other_rois: Vec<&'a str>,
    series_description: Option<&'a str>,
}

/// True for an ROI that is a target rather than an organ at risk.
/// RTROIInterpretedType is the DICOM answer; the name's first word catches the
/// structure sets that leave it empty, which is most of them.
fn is_target(name: &str, interpreted_type: &str) -> bool {
    const TARGET_TYPES: [&str; 4] = ["PTV", "CTV", "GTV", "ITV"];
    let ty = interpreted_type.trim();
    TARGET_TYPES.iter().any(|t| ty.eq_ignore_ascii_case(t))
        || tokens(name)
            .next()
            .is_some_and(|first| TARGET_TYPES.contains(&fold(first).as_str()))
}

impl<'a> SiteEvidence<'a> {
    pub(super) fn gather(
        plan: Option<&'a RtPlan>,
        structures: &'a [Structure3D],
        series_description: Option<&'a str>,
    ) -> Self {
        let mut plan_text: Vec<&str> = Vec::new();
        let mut site = None;
        if let Some(plan) = plan {
            site = Some(&plan.site);
            plan_text.push(plan.label.as_str());
            plan_text.push(plan.description.as_str());
            for beam in &plan.beams {
                plan_text.push(beam.name.as_str());
                plan_text.push(beam.description.as_str());
            }
            for point in &plan.dose_ref_points {
                plan_text.push(point.description.as_str());
            }
        }
        let (target_rois, other_rois) = structures
            .iter()
            .partition::<Vec<_>, _>(|s| is_target(&s.name, &s.interpreted_type));
        Self {
            site,
            plan_text,
            target_rois: target_rois.iter().map(|s| s.name.as_str()).collect(),
            other_rois: other_rois.iter().map(|s| s.name.as_str()).collect(),
            series_description,
        }
    }
}

// ---------------------------------------------------------------------------
// Classification
// ---------------------------------------------------------------------------

/// Weight per source class. Treatment Site tops the list not out of deference
/// to the standard, but because a field whose whole purpose is to name the
/// treated site — filled in by someone who meant it — is worth more than a
/// label that happens to contain a site word.
const W_SITE: u32 = 6;
const W_TARGET_ROI: u32 = 4;
const W_PLAN_TEXT: u32 = 3;
const W_OTHER_ROI: u32 = 1;
const W_SERIES: u32 = 1;

/// The region the plan is treating, or `None` when the words do not say.
pub(super) fn classify(ev: &SiteEvidence) -> Option<BodyRegion> {
    // A coded site decides it, before any scoring. The code's *meaning* is what
    // is matched: it is a controlled vocabulary, so it tokenises cleanly, and
    // it needs no table of code values transcribed by hand — which is the kind
    // of table that misclassifies silently when one digit is wrong. Codes whose
    // meaning does not classify are logged, so a value table can be added later
    // from codes that were actually seen.
    if let Some(site) = ev.site {
        for code in &site.codes {
            let hit = regions_in_all([code.meaning.as_str()]);
            match single(hit) {
                Some(region) => return Some(region),
                None => log::debug!(
                    "[body-region] treatment site code {}:{} '{}' did not classify",
                    code.scheme,
                    code.value,
                    code.meaning
                ),
            }
        }
    }

    let mut score = [0u32; 3];
    let mut add = |hit: [bool; 3], weight: u32| {
        for i in 0..3 {
            if hit[i] {
                score[i] += weight;
            }
        }
    };
    if let Some(site) = ev.site {
        add(regions_in_all(site.text.iter().map(String::as_str)), W_SITE);
    }
    add(regions_in_all(ev.target_rois.iter().copied()), W_TARGET_ROI);
    add(regions_in_all(ev.plan_text.iter().copied()), W_PLAN_TEXT);
    add(regions_in_all(ev.other_rois.iter().copied()), W_OTHER_ROI);
    add(regions_in_all(ev.series_description), W_SERIES);

    let best = *score.iter().max()?;
    if best == 0 || score.iter().filter(|s| **s == best).count() > 1 {
        return None;
    }
    score.iter().position(|s| *s == best).map(from_index)
}

/// The one region in a hit set, or `None` if it names none or several.
fn single(hit: [bool; 3]) -> Option<BodyRegion> {
    match hit.iter().filter(|h| **h).count() {
        1 => hit.iter().position(|h| *h).map(from_index),
        _ => None,
    }
}

fn from_index(i: usize) -> BodyRegion {
    match i {
        0 => BodyRegion::Head,
        1 => BodyRegion::Torso,
        _ => BodyRegion::Pelvis,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PlanSiteCode;

    fn ev<'a>(
        site: Option<&'a PlanSite>,
        plan_text: &[&'a str],
        targets: &[&'a str],
        others: &[&'a str],
    ) -> SiteEvidence<'a> {
        SiteEvidence {
            site,
            plan_text: plan_text.to_vec(),
            target_rois: targets.to_vec(),
            other_rois: others.to_vec(),
            series_description: None,
        }
    }

    fn text_site(s: &str) -> PlanSite {
        PlanSite {
            text: vec![s.to_owned()],
            codes: Vec::new(),
        }
    }

    fn coded_site(meaning: &str) -> PlanSite {
        PlanSite {
            text: Vec::new(),
            codes: vec![PlanSiteCode {
                scheme: "SCT".into(),
                value: "12738006".into(),
                meaning: meaning.to_owned(),
            }],
        }
    }

    /// The bug the whole matcher is shaped around.
    #[test]
    fn ear_does_not_match_heart() {
        let mut hit = [false; 3];
        regions_in("Heart", &mut hit);
        assert_eq!(hit, [false, true, false], "HEART must not score as EAR");
        let mut hit = [false; 3];
        regions_in("Whipple", &mut hit);
        assert_eq!(hit, [false; 3], "WHIPPLE must not score as HIP");
    }

    #[test]
    fn tokens_survive_the_usual_roi_punctuation() {
        for name in ["PTV_Brain60", "PTV-Brain 60Gy", "ptv.brain", "Brain_PTV"] {
            let mut hit = [false; 3];
            regions_in(name, &mut hit);
            assert!(hit[BodyRegion::Head as usize], "{name}");
        }
    }

    #[test]
    fn phrases_need_both_words() {
        let mut hit = [false; 3];
        regions_in("Stem", &mut hit);
        assert_eq!(hit, [false; 3], "STEM alone says nothing");
        let mut hit = [false; 3];
        regions_in("Brain Stem", &mut hit);
        assert!(hit[BodyRegion::Head as usize]);
        // HEAD alone abstains: it is as often half of "femoral head".
        let mut hit = [false; 3];
        regions_in("Head", &mut hit);
        assert_eq!(hit, [false; 3]);
    }

    #[test]
    fn ambiguous_words_abstain() {
        for word in [
            "Spine",
            "SpinalCord",
            "Cord",
            "Node",
            "Body",
            "External",
            "PTV",
        ] {
            let mut hit = [false; 3];
            regions_in(word, &mut hit);
            assert_eq!(hit, [false; 3], "{word} spans the body and must not vote");
        }
    }

    /// The scoring rule that matters: an OAR list is body-wide, and a structure
    /// set full of abdominal organs must not outvote the one target.
    #[test]
    fn abdominal_oars_do_not_outvote_a_prostate_target() {
        let region = classify(&ev(
            None,
            &["Plan1"],
            &["PTV_Prostate"],
            &[
                "Bowel", "Kidney_L", "Kidney_R", "Liver", "Stomach", "Aorta", "Lung_L", "Lung_R",
            ],
        ));
        assert_eq!(region, Some(BodyRegion::Pelvis));
    }

    #[test]
    fn the_treatment_site_outranks_the_rest() {
        let site = text_site("Brain");
        // Plan text and OARs all say pelvis; the site field says head.
        let region = classify(&ev(
            Some(&site),
            &["Prostate IMRT"],
            &[],
            &["Bladder", "Rectum"],
        ));
        assert_eq!(region, Some(BodyRegion::Head));
    }

    #[test]
    fn a_code_meaning_decides_it_outright() {
        let site = coded_site("Brain structure");
        let region = classify(&ev(Some(&site), &["Prostate IMRT"], &["PTV_Prostate"], &[]));
        assert_eq!(region, Some(BodyRegion::Head));
        // An unrecognised meaning falls through to the scored sources.
        let site = coded_site("Unspecified site");
        let region = classify(&ev(Some(&site), &["Prostate IMRT"], &["PTV_Prostate"], &[]));
        assert_eq!(region, Some(BodyRegion::Pelvis));
    }

    /// The "changed nothing for most plans" guarantee: no site words anywhere
    /// means no shift, and the room draws exactly what it drew before plan-27.
    #[test]
    fn nothing_recognisable_abstains() {
        assert_eq!(
            classify(&ev(None, &["Plan1", "Feld 1", "ARC"], &[], &[])),
            None
        );
        assert_eq!(classify(&ev(None, &[], &[], &[])), None);
    }

    #[test]
    fn a_tie_abstains() {
        // One target each side, same weight: no answer is better than a coin toss.
        assert_eq!(
            classify(&ev(None, &[], &["PTV_Lung", "PTV_Prostate"], &[])),
            None
        );
    }

    /// German writes compounds as one word, so the whole-token rule alone would
    /// miss most real labels here.
    #[test]
    fn german_labels_and_compounds_classify() {
        for (label, want) in [
            ("Hirn Mets", BodyRegion::Head),
            ("Hirnmetastasen", BodyRegion::Head),
            ("Schädelbasis", BodyRegion::Head),
            ("Leber SBRT", BodyRegion::Torso),
            ("Lungenkarzinom li", BodyRegion::Torso),
            ("Mammakarzinom rechts", BodyRegion::Torso),
            ("Prostatakarzinom", BodyRegion::Pelvis),
            ("Becken Lymphabfluss", BodyRegion::Pelvis),
            ("Hüfte rechts", BodyRegion::Pelvis),
        ] {
            let site = text_site(label);
            assert_eq!(
                classify(&ev(Some(&site), &[], &[], &[])),
                Some(want),
                "{label}"
            );
        }
    }

    /// The stems are substring matches, which is what the rest of the module
    /// forbids — so pin the collisions that decided which words are stems.
    #[test]
    fn stems_do_not_collide() {
        // *Gallenblase* is a torso organ; it is why BLASE is a whole-token
        // entry and not a stem. Abstaining is the correct outcome here.
        let mut hit = [false; 3];
        regions_in("Gallenblase", &mut hit);
        assert!(
            !hit[BodyRegion::Pelvis as usize],
            "BLASE must not be a stem"
        );
        // Hippocampus is a head structure and must not be pulled into the
        // pelvis by HIP.
        let mut hit = [false; 3];
        regions_in("Hippocampus", &mut hit);
        assert!(!hit[BodyRegion::Pelvis as usize]);
        for (stem, _) in STEMS {
            assert!(
                stem.chars().count() >= 4 && &fold(stem) == stem,
                "stem {stem} must be folded and long enough to be safe"
            );
        }
    }

    #[test]
    fn a_target_is_recognised_by_type_or_by_name() {
        assert!(is_target("Sphere", "GTV"), "the DICOM type alone is enough");
        assert!(is_target("PTV_Brain", ""), "so is the name's first word");
        assert!(!is_target("Brain_PTV", ""), "but only the *first* word");
        assert!(!is_target("Bladder", "ORGAN"));
    }
}
