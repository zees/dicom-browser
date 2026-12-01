//! The MetaImage import manifest (plan-79 Phase 3c): a JSON file the DICOM
//! Browser defines, next to the `.mha` / `.mhd` files, that says which patient
//! and study each file belongs to and which DICOM attributes its series gets.
//!
//! Dataset-specific metadata (a cohort's demographics table, say) is turned
//! into this format outside the app, by a script or an AI working from
//! `doc/metaimage_manifest.md`. The app only reads this one format, and reads
//! it strictly: every problem is an error with the place it was found, so a
//! generated manifest can be corrected from the list of errors.
//!
//! Attributes are DICOM keywords from a short allowlist ([`SPECS`]), each at
//! its information-entity level; geometry, pixels, UIDs and the
//! de-identification attributes stay the converter's.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::SystemTime;

use dicom_core::dictionary::DataDictionary;
use dicom_core::{PrimitiveValue, Tag, VR};
use dicom_dictionary_std::{StandardDataDictionary, tags};
use serde::Deserialize;
use serde_json::{Map, Value};

use super::dicom_edit::value_warnings;
use crate::model::metaimage::{MAX_LABEL_VALUE, ModalityChoice, is_metaimage_path};

/// The manifest's file name, in the folder of the files it describes.
pub const MANIFEST_FILE: &str = "dicom-browser-manifest.json";
/// The `format` value of a manifest.
pub const FORMAT: &str = "dicom-browser/metaimage-manifest";
/// The `version` this app reads.
pub const VERSION: u32 = 1;
/// Larger files are not read (a manifest is a few KB per thousand files).
const MAX_BYTES: u64 = 16 << 20;

/// The information-entity level an attribute belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Patient,
    Study,
    Series,
}

impl Level {
    fn block(self) -> &'static str {
        match self {
            Self::Patient => "a patient's",
            Self::Study => "a study's",
            Self::Series => "a series'",
        }
    }
}

/// An attribute a manifest may set.
pub struct Spec {
    pub keyword: &'static str,
    pub tag: Tag,
    pub vr: VR,
    pub level: Level,
    /// Takes a JSON array of values.
    pub multi: bool,
    /// The only values allowed, if the attribute is enumerated.
    pub values: &'static [&'static str],
    /// A patient characteristic (DCM 113108, *Retain Patient Characteristics
    /// Option*, when a converted series carries it).
    pub characteristic: bool,
}

const fn spec(keyword: &'static str, tag: Tag, vr: VR, level: Level) -> Spec {
    Spec {
        keyword,
        tag,
        vr,
        level,
        multi: false,
        values: &[],
        characteristic: false,
    }
}

const fn trait_of(mut s: Spec) -> Spec {
    s.characteristic = true;
    s
}

/// Every attribute a manifest may set. `PatientBirthDate` is not among them:
/// converted series say `PatientIdentityRemoved = YES`.
pub const SPECS: &[Spec] = &[
    spec("PatientID", tags::PATIENT_ID, VR::LO, Level::Patient),
    spec(
        "IssuerOfPatientID",
        tags::ISSUER_OF_PATIENT_ID,
        VR::LO,
        Level::Patient,
    ),
    spec("PatientName", tags::PATIENT_NAME, VR::PN, Level::Patient),
    Spec {
        values: &["M", "F", "O"],
        ..trait_of(spec(
            "PatientSex",
            tags::PATIENT_SEX,
            VR::CS,
            Level::Patient,
        ))
    },
    Spec {
        multi: true,
        ..trait_of(spec(
            "EthnicGroups",
            tags::ETHNIC_GROUPS,
            VR::UC,
            Level::Patient,
        ))
    },
    spec(
        "PatientComments",
        tags::PATIENT_COMMENTS,
        VR::LT,
        Level::Patient,
    ),
    trait_of(spec("PatientAge", tags::PATIENT_AGE, VR::AS, Level::Study)),
    trait_of(spec(
        "PatientSize",
        tags::PATIENT_SIZE,
        VR::DS,
        Level::Study,
    )),
    trait_of(spec(
        "PatientWeight",
        tags::PATIENT_WEIGHT,
        VR::DS,
        Level::Study,
    )),
    spec(
        "StudyDescription",
        tags::STUDY_DESCRIPTION,
        VR::LO,
        Level::Study,
    ),
    spec("StudyID", tags::STUDY_ID, VR::SH, Level::Study),
    spec(
        "AccessionNumber",
        tags::ACCESSION_NUMBER,
        VR::SH,
        Level::Study,
    ),
    spec("StudyDate", tags::STUDY_DATE, VR::DA, Level::Study),
    spec("StudyTime", tags::STUDY_TIME, VR::TM, Level::Study),
    spec(
        "SeriesDescription",
        tags::SERIES_DESCRIPTION,
        VR::LO,
        Level::Series,
    ),
    spec("SeriesNumber", tags::SERIES_NUMBER, VR::IS, Level::Series),
    spec(
        "BodyPartExamined",
        tags::BODY_PART_EXAMINED,
        VR::CS,
        Level::Series,
    ),
    spec("ProtocolName", tags::PROTOCOL_NAME, VR::LO, Level::Series),
    spec(
        "ContrastBolusAgent",
        tags::CONTRAST_BOLUS_AGENT,
        VR::LO,
        Level::Series,
    ),
];

/// One validated attribute.
#[derive(Clone, Debug)]
pub struct Attr {
    pub keyword: &'static str,
    pub tag: Tag,
    pub vr: VR,
    pub value: PrimitiveValue,
    pub characteristic: bool,
}

impl Attr {
    /// The value as text (multiple values joined by `\`).
    pub fn text(&self) -> String {
        self.value.to_str().into_owned()
    }
}

/// The value of `keyword` among `attrs`, as text.
pub fn text_of(attrs: &[Attr], keyword: &str) -> Option<String> {
    attrs.iter().find(|a| a.keyword == keyword).map(Attr::text)
}

#[derive(Debug)]
pub struct Manifest {
    pub path: PathBuf,
    pub source: Option<String>,
    pub patients: Vec<ManifestPatient>,
    /// Listed series files that are not in the folder (when it was read).
    pub missing: Vec<String>,
    /// What does not stop the manifest from being used: those files, and
    /// label maps that don't exist. Each with where it was found.
    pub warnings: Vec<String>,
}

#[derive(Debug)]
pub struct ManifestPatient {
    pub id: String,
    /// Empty when the manifest gives none.
    pub name: String,
    pub attributes: Vec<Attr>,
    pub studies: Vec<ManifestStudy>,
}

#[derive(Debug)]
pub struct ManifestStudy {
    pub attributes: Vec<Attr>,
    pub series: Vec<ManifestSeries>,
}

#[derive(Debug)]
pub struct ManifestSeries {
    /// A file name in the manifest's folder.
    pub file: String,
    /// `None`: the list tab's choice.
    pub modality: Option<ModalityChoice>,
    pub attributes: Vec<Attr>,
    pub label_maps: Vec<ManifestLabelMap>,
}

/// A label map on a series' grid (plan-79 Phase 3d uses these).
#[derive(Debug)]
pub struct ManifestLabelMap {
    /// Relative to the manifest's folder.
    pub file: PathBuf,
    pub segments: BTreeMap<u32, ManifestSegment>,
}

#[derive(Debug)]
pub struct ManifestSegment {
    pub label: String,
    pub code: Option<ManifestCode>,
}

#[derive(Debug)]
pub struct ManifestCode {
    pub scheme: String,
    pub value: String,
    pub meaning: String,
}

/// Where one file sits in a manifest.
#[derive(Clone, Copy)]
pub struct ManifestEntry<'a> {
    pub patient: &'a ManifestPatient,
    pub study: &'a ManifestStudy,
    pub series: &'a ManifestSeries,
    /// The study's position among its patient's studies.
    pub study_index: usize,
    /// The series' position in its study.
    pub series_index: usize,
}

impl ManifestEntry<'_> {
    /// Every attribute of the patient, the study and the series, in that
    /// order.
    pub fn attributes(&self) -> impl Iterator<Item = &Attr> {
        self.patient
            .attributes
            .iter()
            .chain(&self.study.attributes)
            .chain(&self.series.attributes)
    }

    /// One line per attribute, for a tooltip.
    pub fn describe(&self) -> String {
        self.attributes()
            .map(|a| format!("{}: {}", a.keyword, a.text()))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl Manifest {
    /// The entry of the file named `file_name` (exact, else ignoring ASCII
    /// case, as Windows names files).
    pub fn entry(&self, file_name: &str) -> Option<ManifestEntry<'_>> {
        let find = |same: &dyn Fn(&str) -> bool| {
            self.patients.iter().find_map(|patient| {
                patient
                    .studies
                    .iter()
                    .enumerate()
                    .find_map(|(study_index, study)| {
                        study
                            .series
                            .iter()
                            .enumerate()
                            .find_map(|(series_index, series)| {
                                same(&series.file).then_some(ManifestEntry {
                                    patient,
                                    study,
                                    series,
                                    study_index,
                                    series_index,
                                })
                            })
                    })
            })
        };
        find(&|f| f == file_name).or_else(|| find(&|f| f.eq_ignore_ascii_case(file_name)))
    }

    /// The number of series (files) the manifest lists.
    pub fn series_count(&self) -> usize {
        self.patients
            .iter()
            .flat_map(|p| &p.studies)
            .map(|s| s.series.len())
            .sum()
    }
}

/// The manifest of `folder`: `None` when it has none, else the manifest or
/// every error found in it.
pub fn load(folder: &Path) -> Option<Result<Manifest, Vec<String>>> {
    let path = folder.join(MANIFEST_FILE);
    let meta = std::fs::metadata(&path).ok()?;
    if meta.len() > MAX_BYTES {
        return Some(Err(vec![format!(
            "{} bytes; a manifest is read up to {MAX_BYTES}",
            meta.len()
        )]));
    }
    Some(
        std::fs::read_to_string(&path)
            .map_err(|e| vec![format!("cannot read: {e}")])
            .and_then(|text| parse(&text, folder)),
    )
}

/// A manifest as [`load`] read it, shared.
pub type Loaded = Arc<Result<Manifest, Vec<String>>>;

/// [`load`], kept per folder until the manifest file changes (size or
/// modification time). For the viewer, which looks up a file's patient on
/// every open. The list tab reads afresh, so *Refresh* checks the files again.
pub fn load_cached(folder: &Path) -> Option<Loaded> {
    type Stamp = (u64, Option<SystemTime>);
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, (Stamp, Loaded)>>> =
        LazyLock::new(Default::default);
    let meta = std::fs::metadata(folder.join(MANIFEST_FILE)).ok();
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(meta) = meta else {
        cache.remove(folder);
        return None;
    };
    let stamp = (meta.len(), meta.modified().ok());
    if let Some((s, loaded)) = cache.get(folder)
        && *s == stamp
    {
        return Some(Arc::clone(loaded));
    }
    let loaded = Arc::new(load(folder)?);
    cache.insert(folder.to_path_buf(), (stamp, Arc::clone(&loaded)));
    Some(loaded)
}

/// Parse and check `text`, a manifest of the files in `folder`.
pub fn parse(text: &str, folder: &Path) -> Result<Manifest, Vec<String>> {
    let raw: RawManifest = serde_json::from_str(text).map_err(|e| vec![format!("JSON: {e}")])?;
    let mut v = Validator {
        folder,
        errors: Vec::new(),
        warnings: Vec::new(),
        missing: Vec::new(),
        patient_ids: HashSet::new(),
        files: HashSet::new(),
    };
    if raw.format != FORMAT {
        v.error(
            "format",
            format!("is {:?}, expected {FORMAT:?}", raw.format),
        );
    }
    if raw.version != VERSION {
        v.error(
            "version",
            format!("is {}; this app reads version {VERSION}", raw.version),
        );
    }
    if raw.patients.is_empty() {
        v.error("patients", "is empty".to_owned());
    }
    let patients: Vec<ManifestPatient> = raw
        .patients
        .into_iter()
        .enumerate()
        .map(|(p, raw)| v.patient(&format!("patients[{p}]"), raw))
        .collect();
    if v.errors.is_empty() {
        Ok(Manifest {
            path: folder.join(MANIFEST_FILE),
            source: raw.source,
            patients,
            missing: v.missing,
            warnings: v.warnings,
        })
    } else {
        Err(v.errors)
    }
}

// The JSON as written. `deny_unknown_fields` everywhere: a misspelt key is an
// error, never silently ignored.

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    format: String,
    version: u32,
    #[serde(default)]
    source: Option<String>,
    patients: Vec<RawPatient>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPatient {
    attributes: Map<String, Value>,
    studies: Vec<RawStudy>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStudy {
    #[serde(default)]
    attributes: Map<String, Value>,
    series: Vec<RawSeries>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSeries {
    file: String,
    #[serde(default)]
    modality: Option<String>,
    #[serde(default)]
    attributes: Map<String, Value>,
    #[serde(default)]
    label_maps: Vec<RawLabelMap>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLabelMap {
    file: String,
    #[serde(default)]
    segments: BTreeMap<String, RawSegment>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSegment {
    label: String,
    #[serde(default)]
    code: Option<RawCode>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCode {
    scheme: String,
    value: String,
    meaning: String,
}

struct Validator<'a> {
    folder: &'a Path,
    errors: Vec<String>,
    warnings: Vec<String>,
    missing: Vec<String>,
    patient_ids: HashSet<String>,
    files: HashSet<String>,
}

impl Validator<'_> {
    fn error(&mut self, at: &str, msg: String) {
        self.errors.push(format!("{at}: {msg}"));
    }

    fn patient(&mut self, at: &str, raw: RawPatient) -> ManifestPatient {
        let attributes =
            self.attributes(&format!("{at}.attributes"), Level::Patient, raw.attributes);
        let id = text_of(&attributes, "PatientID").unwrap_or_default();
        if id.is_empty() {
            // An invalid PatientID has its own error already.
            if !self
                .errors
                .iter()
                .any(|e| e.starts_with(&format!("{at}.attributes.PatientID")))
            {
                self.error(
                    &format!("{at}.attributes"),
                    "PatientID is required".to_owned(),
                );
            }
        } else if !self.patient_ids.insert(id.clone()) {
            self.error(
                &format!("{at}.attributes.PatientID"),
                format!("{id:?} is given to another patient as well"),
            );
        }
        if raw.studies.is_empty() {
            self.error(&format!("{at}.studies"), "is empty".to_owned());
        }
        let studies = raw
            .studies
            .into_iter()
            .enumerate()
            .map(|(s, raw)| self.study(&format!("{at}.studies[{s}]"), raw))
            .collect();
        ManifestPatient {
            name: text_of(&attributes, "PatientName").unwrap_or_default(),
            id,
            attributes,
            studies,
        }
    }

    fn study(&mut self, at: &str, raw: RawStudy) -> ManifestStudy {
        let attributes = self.attributes(&format!("{at}.attributes"), Level::Study, raw.attributes);
        if raw.series.is_empty() {
            self.error(&format!("{at}.series"), "is empty".to_owned());
        }
        let series = raw
            .series
            .into_iter()
            .enumerate()
            .map(|(s, raw)| self.series(&format!("{at}.series[{s}]"), raw))
            .collect();
        ManifestStudy { attributes, series }
    }

    fn series(&mut self, at: &str, raw: RawSeries) -> ManifestSeries {
        let file_at = format!("{at}.file");
        let file = raw.file;
        if file.is_empty() || file.contains(['/', '\\']) {
            self.error(
                &file_at,
                format!("{file:?} is not a file name (the file must be in the manifest's folder)"),
            );
        } else if !is_metaimage_path(Path::new(&file)) {
            self.error(&file_at, format!("{file:?} is not a .mha or .mhd file"));
        } else if !self.files.insert(file.to_lowercase()) {
            self.error(&file_at, format!("{file:?} is listed more than once"));
        } else if !self.folder.join(&file).is_file() {
            // Not an error: a cohort is often downloaded in parts. A misspelt
            // name still shows, here and as a file the manifest doesn't list.
            self.missing.push(file.clone());
            self.warnings
                .push(format!("{file_at}: {file:?} is not in the folder"));
        }
        let modality = match raw.modality.as_deref() {
            None => None,
            Some("CT") => Some(ModalityChoice::Ct),
            Some("MR") => Some(ModalityChoice::Mr),
            Some(other) => {
                self.error(
                    &format!("{at}.modality"),
                    format!("{other:?}; a converted series is \"CT\" or \"MR\""),
                );
                None
            }
        };
        let attributes =
            self.attributes(&format!("{at}.attributes"), Level::Series, raw.attributes);
        let label_maps = raw
            .label_maps
            .into_iter()
            .enumerate()
            .map(|(l, raw)| self.label_map(&format!("{at}.label_maps[{l}]"), raw))
            .collect();
        ManifestSeries {
            file,
            modality,
            attributes,
            label_maps,
        }
    }

    fn label_map(&mut self, at: &str, raw: RawLabelMap) -> ManifestLabelMap {
        let file = PathBuf::from(&raw.file);
        let relative =
            !raw.file.is_empty() && file.components().all(|c| matches!(c, Component::Normal(_)));
        if !relative {
            self.error(
                &format!("{at}.file"),
                format!("{:?} is not a path inside the manifest's folder", raw.file),
            );
        } else if !is_metaimage_path(&file) {
            self.error(
                &format!("{at}.file"),
                format!("{:?} is not a .mha or .mhd file", raw.file),
            );
        } else if !self.folder.join(&file).is_file() {
            self.warnings
                .push(format!("{at}.file: {:?} does not exist", raw.file));
        }
        let mut segments = BTreeMap::new();
        for (key, seg) in raw.segments {
            let seg_at = format!("{at}.segments.{key}");
            let value = key
                .parse::<u32>()
                .ok()
                .filter(|&v| v >= 1 && v as f32 <= MAX_LABEL_VALUE && v.to_string() == key);
            let Some(value) = value else {
                self.error(
                    &seg_at,
                    "the key is not a label value (an integer from 1)".to_owned(),
                );
                continue;
            };
            self.text(&format!("{seg_at}.label"), &seg.label, VR::LO);
            let code = seg.code.map(|c| {
                self.text(&format!("{seg_at}.code.scheme"), &c.scheme, VR::SH);
                self.text(&format!("{seg_at}.code.value"), &c.value, VR::SH);
                self.text(&format!("{seg_at}.code.meaning"), &c.meaning, VR::LO);
                ManifestCode {
                    scheme: c.scheme,
                    value: c.value,
                    meaning: c.meaning,
                }
            });
            segments.insert(
                value,
                ManifestSegment {
                    label: seg.label,
                    code,
                },
            );
        }
        ManifestLabelMap { file, segments }
    }

    /// A required single text value under `vr`.
    fn text(&mut self, at: &str, value: &str, vr: VR) {
        if let Err(e) = check_value(value, vr) {
            self.error(at, e);
        }
    }

    fn attributes(&mut self, at: &str, level: Level, raw: Map<String, Value>) -> Vec<Attr> {
        let mut out = Vec::new();
        for (keyword, value) in raw {
            let key_at = format!("{at}.{keyword}");
            let Some(spec) = SPECS.iter().find(|s| s.keyword == keyword) else {
                let msg = if StandardDataDictionary.by_name(&keyword).is_some() {
                    "a manifest cannot set this attribute (the converter writes it, \
                     or it is not supported)"
                } else {
                    "not a DICOM keyword"
                };
                self.error(&key_at, msg.to_owned());
                continue;
            };
            if spec.level != level {
                self.error(
                    &key_at,
                    format!("belongs in {} attributes", spec.level.block()),
                );
                continue;
            }
            match attr_value(spec, &value) {
                Ok(value) => out.push(Attr {
                    keyword: spec.keyword,
                    tag: spec.tag,
                    vr: spec.vr,
                    value,
                    characteristic: spec.characteristic,
                }),
                Err(e) => self.error(&key_at, e),
            }
        }
        out
    }
}

/// The DICOM value of a JSON `value` for `spec`.
fn attr_value(spec: &Spec, value: &Value) -> Result<PrimitiveValue, String> {
    let one = |v: &Value| -> Result<String, String> {
        let s = match v {
            Value::String(s) => s.clone(),
            Value::Number(n) if matches!(spec.vr, VR::DS | VR::IS) => n.to_string(),
            Value::Number(_) => return Err("a number; this attribute takes a string".to_owned()),
            other => return Err(format!("{}; expected a string", json_kind(other))),
        };
        if !spec.values.is_empty() && !spec.values.contains(&s.as_str()) {
            return Err(format!("{s:?} is not one of {}", spec.values.join(", ")));
        }
        check_value(&s, spec.vr)?;
        Ok(s)
    };
    match value {
        Value::Array(items) if spec.multi => {
            if items.is_empty() {
                return Err("an empty list; leave the attribute out instead".to_owned());
            }
            let values = items
                .iter()
                .enumerate()
                .map(|(i, v)| one(v).map_err(|e| format!("value {}: {e}", i + 1)))
                .collect::<Result<Vec<String>, String>>()?;
            Ok(PrimitiveValue::Strs(values.into()))
        }
        Value::Array(_) => Err("a list; this attribute takes one value".to_owned()),
        Value::String(_) | Value::Number(_) if spec.multi => {
            Err("one value; this attribute takes a list, e.g. [\"…\"]".to_owned())
        }
        v => one(v).map(PrimitiveValue::from),
    }
}

/// One value under `vr`: not empty, no `\`, no control characters (but line
/// breaks and tabs in LT), and whatever `dicom_edit::value_warnings` checks.
fn check_value(s: &str, vr: VR) -> Result<(), String> {
    if s.trim().is_empty() {
        return Err("empty; leave the attribute out instead".to_owned());
    }
    if s.contains('\\') {
        return Err("contains '\\', the DICOM value separator".to_owned());
    }
    let allowed = |c: char| vr == VR::LT && matches!(c, '\n' | '\r' | '\t');
    if s.chars().any(|c| c.is_control() && !allowed(c)) {
        return Err("contains a control character".to_owned());
    }
    let problems: Vec<String> = value_warnings(vr, s)
        .into_iter()
        .map(|w| w.trim_start_matches("value 1: ").to_owned())
        .collect();
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!("{s:?}: {}", problems.join("; ")))
    }
}

fn json_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "true/false",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "a list",
        Value::Object(_) => "an object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);
    impl Dir {
        fn with(files: &[&str]) -> Self {
            let p = std::env::temp_dir().join(format!("dcmb-manifest-{}", uuid::Uuid::new_v4()));
            for f in files {
                let path = p.join(f);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, "").unwrap();
            }
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A manifest with `patient`, `study` and `series` spliced into one
    /// patient / study / series of `a.mha`.
    fn one(patient: &str, study: &str, series: &str) -> String {
        format!(
            r#"{{"format": "{FORMAT}", "version": 1, "patients": [{{
                "attributes": {{ "PatientID": "P1" {patient} }},
                "studies": [{{ "attributes": {{ {study} }},
                    "series": [{{ "file": "a.mha" {series} }}] }}] }}] }}"#
        )
    }

    fn errors(text: &str, dir: &Dir) -> Vec<String> {
        match parse(text, &dir.0) {
            Ok(_) => Vec::new(),
            Err(e) => e,
        }
    }

    #[test]
    fn a_valid_manifest_reads() {
        let dir = Dir::with(&["00001_CT.mha", "b.mhd", "labels/seg.mha"]);
        let text = format!(
            r#"{{
              "format": "{FORMAT}", "version": 1, "source": "test",
              "patients": [{{
                "attributes": {{ "PatientID": "1", "PatientName": "Test^One",
                                 "PatientSex": "M", "EthnicGroups": ["Group A", "Group B"] }},
                "studies": [{{
                  "attributes": {{ "PatientAge": "036M", "PatientWeight": 14.5,
                                   "StudyDescription": "Head CT" }},
                  "series": [
                    {{ "file": "00001_CT.mha", "modality": "CT",
                       "attributes": {{ "SeriesNumber": 3, "BodyPartExamined": "HEAD" }},
                       "label_maps": [{{ "file": "labels/seg.mha",
                          "segments": {{ "1": {{ "label": "Brain",
                             "code": {{ "scheme": "SCT", "value": "12738006", "meaning": "Brain" }} }} }} }}] }},
                    {{ "file": "b.mhd" }}
                  ]
                }}]
              }}]
            }}"#
        );
        let m = parse(&text, &dir.0).expect("valid");
        assert_eq!(m.series_count(), 2);
        let e = m.entry("00001_ct.MHA").expect("found ignoring case");
        assert_eq!(e.patient.id, "1");
        assert_eq!(e.patient.name, "Test^One");
        assert_eq!(e.series.modality, Some(ModalityChoice::Ct));
        assert_eq!(
            text_of(&e.study.attributes, "PatientWeight").as_deref(),
            Some("14.5")
        );
        assert_eq!(
            text_of(&e.series.attributes, "SeriesNumber").as_deref(),
            Some("3")
        );
        let groups = e
            .patient
            .attributes
            .iter()
            .find(|a| a.keyword == "EthnicGroups")
            .unwrap();
        assert_eq!(groups.value.multiplicity(), 2);
        assert!(groups.characteristic);
        assert_eq!(e.series.label_maps[0].segments[&1].label, "Brain");
        let b = m.entry("b.mhd").unwrap();
        assert_eq!((b.study_index, b.series_index), (0, 1));
        assert_eq!(b.series.modality, None);
        assert!(m.entry("c.mha").is_none());
    }

    #[test]
    fn errors_say_where_and_why() {
        let dir = Dir::with(&["a.mha"]);
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                r#", "PatientAge": "036M""#,
                "",
                "",
                "PatientAge: belongs in a study's",
            ),
            (
                "",
                r#""PatientSex": "M""#,
                "",
                "PatientSex: belongs in a patient's",
            ),
            (
                r#", "PatientSex": "Male""#,
                "",
                "",
                r#""Male" is not one of M, F, O"#,
            ),
            (
                "",
                r#""PatientAge": "1099D""#,
                "",
                "PatientAge: \"1099D\": ",
            ),
            ("", r#""PatientAge": "36M""#, "", "AS is nnnD"),
            (r#", "EthnicGroups": "X""#, "", "", "takes a list"),
            (
                r#", "PatientBirthDate": "20200101""#,
                "",
                "",
                "cannot set this attribute",
            ),
            (
                r#", "PatientFoo": "x""#,
                "",
                "",
                "PatientFoo: not a DICOM keyword",
            ),
            ("", r#""StudyDescription": """#, "", "empty"),
            ("", r#""StudyDate": "20261340""#, "", "not a calendar date"),
            ("", "", r#", "modality": "PT""#, "\"CT\" or \"MR\""),
            (
                "",
                "",
                r#", "attributes": { "SeriesNumber": "x" }"#,
                "not an integer",
            ),
            ("", "", r#", "colour": "red""#, "unknown field `colour`"),
            (
                "",
                "",
                r#", "label_maps": [{ "file": "../x.mha" }]"#,
                "not a path inside",
            ),
            (
                "",
                "",
                r#", "label_maps": [{ "file": "a.mha", "segments": { "0": { "label": "x" } } }]"#,
                "not a label value",
            ),
        ];
        for (patient, study, series, want) in cases {
            let errs = errors(&one(patient, study, series), &dir);
            assert!(
                errs.iter().any(|e| e.contains(want)),
                "{want:?} not in {errs:?}"
            );
        }
        assert!(
            errors(&one("", "", ""), &dir).is_empty(),
            "the base case is valid"
        );
    }

    #[test]
    fn files_and_ids_are_checked() {
        let dir = Dir::with(&["a.mha", "b.mha"]);
        let text = format!(
            r#"{{"format": "{FORMAT}", "version": 1, "patients": [
                {{ "attributes": {{ "PatientID": "P1" }}, "studies": [{{ "series": [
                    {{ "file": "a.mha" }}, {{ "file": "A.mha" }}, {{ "file": "sub/b.mha" }},
                    {{ "file": "missing.mha" }}, {{ "file": "a.txt" }} ] }}] }},
                {{ "attributes": {{ "PatientID": "P1" }}, "studies": [{{ "series": [
                    {{ "file": "b.mha" }} ] }}] }},
                {{ "attributes": {{ "PatientName": "No^Id" }}, "studies": [] }}
            ]}}"#
        );
        let errs = errors(&text, &dir);
        for want in [
            "series[1].file: \"A.mha\" is listed more than once",
            "series[2].file: \"sub/b.mha\" is not a file name",
            "series[4].file: \"a.txt\" is not a .mha or .mhd file",
            "patients[1].attributes.PatientID: \"P1\" is given to another patient",
            "patients[2].attributes: PatientID is required",
            "patients[2].studies: is empty",
        ] {
            assert!(
                errs.iter().any(|e| e.contains(want)),
                "{want:?} not in {errs:?}"
            );
        }
        assert!(
            !errs.iter().any(|e| e.contains("missing.mha")),
            "a missing file is no error: {errs:?}"
        );
        let wrong = errors(r#"{"format": "x", "version": 2, "patients": []}"#, &dir);
        assert_eq!(wrong.len(), 3, "{wrong:?}");
        assert!(errors("{", &dir)[0].starts_with("JSON:"));
    }

    #[test]
    fn load_finds_the_manifest_or_none() {
        let dir = Dir::with(&["a.mha"]);
        assert!(load(&dir.0).is_none());
        std::fs::write(dir.0.join(MANIFEST_FILE), one("", "", "")).unwrap();
        assert!(matches!(load(&dir.0), Some(Ok(_))));
    }

    /// Files listed but not (yet) in the folder: warnings, and the manifest
    /// is used for the others.
    #[test]
    fn missing_files_are_warnings() {
        let dir = Dir::with(&["a.mha"]);
        let text = format!(
            r#"{{"format": "{FORMAT}", "version": 1, "patients": [
                {{ "attributes": {{ "PatientID": "P1" }}, "studies": [{{ "series": [
                    {{ "file": "a.mha",
                       "label_maps": [{{ "file": "labels/a.mha" }}] }} ] }}] }},
                {{ "attributes": {{ "PatientID": "P2" }}, "studies": [{{ "series": [
                    {{ "file": "b.mha" }} ] }}] }}
            ]}}"#
        );
        let m = parse(&text, &dir.0).expect("usable");
        assert_eq!(m.missing, ["b.mha"]);
        assert_eq!(m.warnings.len(), 2, "{:?}", m.warnings);
        assert!(m.warnings[0].contains("label_maps[0].file: \"labels/a.mha\" does not exist"));
        assert!(m.warnings[1].contains("patients[1].studies[0].series[0].file"));
        assert_eq!(m.entry("a.mha").unwrap().patient.id, "P1");
    }

    /// The cache answers until the file changes, and forgets a removed one.
    #[test]
    fn the_cache_follows_the_file() {
        let dir = Dir::with(&["a.mha"]);
        assert!(load_cached(&dir.0).is_none());
        let path = dir.0.join(MANIFEST_FILE);
        std::fs::write(&path, one("", "", "")).unwrap();
        let first = load_cached(&dir.0).expect("found");
        assert!(Arc::ptr_eq(&first, &load_cached(&dir.0).unwrap()), "cached");
        // A different size is a change, whatever the clock's resolution.
        std::fs::write(&path, one(r#", "PatientSex": "F""#, "", "")).unwrap();
        let second = load_cached(&dir.0).unwrap();
        assert!(!Arc::ptr_eq(&first, &second), "re-read");
        let sex = second.as_ref().as_ref().unwrap().patients[0]
            .attributes
            .len();
        assert_eq!(sex, 2);
        std::fs::remove_file(&path).unwrap();
        assert!(load_cached(&dir.0).is_none());
    }

    /// Opt-in: `METAIMAGE_MANIFEST_DIR` names a folder whose manifest must
    /// be valid (a generated one, say). No-op when unset.
    #[test]
    fn manifest_from_env_is_valid() {
        let Ok(dir) = std::env::var("METAIMAGE_MANIFEST_DIR") else {
            return;
        };
        match load(Path::new(&dir)) {
            None => panic!("no {MANIFEST_FILE} in {dir}"),
            Some(Err(errors)) => panic!("{} errors:\n{}", errors.len(), errors.join("\n")),
            Some(Ok(m)) => eprintln!(
                "{}: {} patients, {} files, {} of them not in the folder",
                m.path.display(),
                m.patients.len(),
                m.series_count(),
                m.missing.len()
            ),
        }
    }

    /// The schema published for manifest writers lists exactly [`SPECS`],
    /// each at its level.
    #[test]
    fn schema_matches_the_allowlist() {
        let schema: Value =
            serde_json::from_str(include_str!("../../doc/metaimage_manifest.schema.json"))
                .expect("the schema is JSON");
        for (level, def) in [
            (Level::Patient, "patientAttributes"),
            (Level::Study, "studyAttributes"),
            (Level::Series, "seriesAttributes"),
        ] {
            let props = schema["$defs"][def]["properties"]
                .as_object()
                .unwrap_or_else(|| panic!("$defs.{def}.properties"));
            let mut in_schema: Vec<&str> = props.keys().map(String::as_str).collect();
            let mut in_code: Vec<&str> = SPECS
                .iter()
                .filter(|s| s.level == level)
                .map(|s| s.keyword)
                .collect();
            in_schema.sort();
            in_code.sort();
            assert_eq!(in_schema, in_code, "{def}");
        }
        assert_eq!(schema["properties"]["format"]["const"], FORMAT);
        assert_eq!(schema["properties"]["version"]["const"], VERSION);
    }
}
