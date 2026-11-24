//! Headless command-line mode (plan-75 §4.1): `dicom_browser rt2seg …`
//! converts an RT Structure Set to a binary Segmentation without opening a
//! window. `main` dispatches here before anything else — before the
//! single-instance hand-off (which would pass the arguments to a running
//! GUI as paths), before file logging under `config_dir()` and before any
//! eframe/wgpu setup. Nothing here reads `connections.toml` or the
//! filesystem index; logs go to stderr.
//!
//! Exit codes: 0 converted, 1 error (nothing written), 2 converted with
//! warnings (dropped contours, skipped ROIs, generic codes, an ignored
//! Frame of Reference mismatch).

use std::path::{Path, PathBuf};

use dicom_core::Tag;
use rayon::prelude::*;

use crate::app::rtstruct_to_seg::codes::CodeMap;
use crate::app::rtstruct_to_seg::grid::{ImageGrid, ImageHeader};
use crate::app::rtstruct_to_seg::{self as rt2seg, DEFAULT_SERIES_NUMBER, Options};
use crate::dicomhelper::open::{open_lenient, open_lenient_until};
use crate::dicomhelper::write::write_atomic;

/// The first argument that selects this mode.
pub const RT2SEG: &str = "rt2seg";

pub const EXIT_OK: i32 = 0;
pub const EXIT_ERROR: i32 = 1;
pub const EXIT_WARNINGS: i32 = 2;

const RT_STRUCTURE_SET_STORAGE: &str = "1.2.840.10008.5.1.4.1.1.481.3";
const TAG_SOP_CLASS_UID: Tag = Tag(0x0008, 0x0016);
const TAG_PIXEL_DATA: Tag = Tag(0x7FE0, 0x0010);

const HELP: &str = "\
dicom_browser rt2seg: convert an RT Structure Set to a binary DICOM Segmentation

USAGE:
    dicom_browser rt2seg --rtstruct RS.dcm --images <dir|file>... -o SEG.dcm [OPTIONS]

REQUIRED:
    --rtstruct <file>        the RT Structure Set to convert
    --images <dir|file>...   the referenced image series: folders (searched
                             recursively) and/or files; repeatable. Only images
                             of the series the RTSTRUCT references are used.
    -o, --output <file|dir>  where to write the SEG (written atomically); an
                             existing folder gets SEG_<SOP Instance UID>.dcm.
                             With --split: a folder (created if missing).

OPTIONS:
    --roi <name|number>      convert only this ROI (name case-insensitive);
                             repeatable. Default: every ROI with closed contours.
    --tolerance-mm <mm>      how far a contour may lie from an image plane
                             (default: half the slice spacing)
    --codes <file.toml>      segment codes by ROI name, e.g.
                               [roi.\"Parotid_L\"]
                               category = [\"123037004\", \"SCT\", \"Anatomical Structure\"]
                               type = [\"45289007\", \"SCT\", \"Parotid gland\"]
                               modifier = [\"7771000\", \"SCT\", \"Left\"]   # optional
    --series-number <n>      Series Number of the SEG (default 900)
    --ignore-for             convert even if the images' Frame of Reference
                             differs from the RTSTRUCT's (noted in the SEG)
    --split                  one SEG instance per ROI (all in one new series),
                             named SEG_<nn>_<ROI name>.dcm, instead of one
                             instance with every ROI as a segment
    --report <file.json>     also write the report as JSON
    -v, --verbose            more log output on stderr
    -h, --help               this help

EXIT CODES:
    0  converted
    1  error, nothing written
    2  converted with warnings (dropped contours, skipped ROIs, generic codes)

The report goes to stderr as text. A pixel is set when its centre lies inside
the even-odd union of the closed contours on its slice; POINT and OPEN
contours are skipped.
";

/// What the command line asks for.
#[derive(Debug, PartialEq)]
pub(crate) enum Command {
    Help,
    Run(Box<Rt2SegArgs>),
}

#[derive(Debug, PartialEq, Default)]
pub(crate) struct Rt2SegArgs {
    pub rtstruct: PathBuf,
    pub images: Vec<PathBuf>,
    pub output: PathBuf,
    pub rois: Vec<String>,
    pub tolerance_mm: Option<f64>,
    pub codes: Option<PathBuf>,
    pub series_number: Option<i64>,
    pub ignore_for: bool,
    pub split: bool,
    pub report: Option<PathBuf>,
    pub verbose: bool,
}

/// Parse the arguments after `rt2seg`. Options take their value as the next
/// argument or after `=`; `--images` takes every following argument up to
/// the next option.
pub(crate) fn parse_args(args: &[String]) -> Result<Command, String> {
    let mut a = Rt2SegArgs::default();
    let (mut rtstruct, mut output) = (None, None);
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        i += 1;
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_owned())),
            _ => (arg.as_str(), None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            if let Some(v) = inline.clone() {
                return Ok(v);
            }
            match args.get(i) {
                Some(v) if !v.starts_with('-') || v.parse::<f64>().is_ok() => {
                    i += 1;
                    Ok(v.clone())
                }
                _ => Err(format!("{name} needs a value")),
            }
        };
        match flag {
            "-h" | "--help" => return Ok(Command::Help),
            "--rtstruct" => rtstruct = Some(PathBuf::from(value(flag)?)),
            "-o" | "--output" => output = Some(PathBuf::from(value(flag)?)),
            "--images" => {
                let start = a.images.len();
                if let Some(v) = inline.clone() {
                    a.images.push(v.into());
                }
                while let Some(v) = args.get(i).filter(|v| !v.starts_with('-')) {
                    a.images.push(v.into());
                    i += 1;
                }
                if a.images.len() == start {
                    return Err("--images needs at least one folder or file".to_owned());
                }
            }
            "--roi" => a.rois.push(value(flag)?),
            "--tolerance-mm" => {
                let v = value(flag)?;
                let t: f64 = v
                    .parse()
                    .map_err(|_| format!("--tolerance-mm: not a number: {v}"))?;
                if !(t.is_finite() && t >= 0.0) {
                    return Err(format!("--tolerance-mm must be 0 or more, not {v}"));
                }
                a.tolerance_mm = Some(t);
            }
            "--codes" => a.codes = Some(value(flag)?.into()),
            "--series-number" => {
                let v = value(flag)?;
                a.series_number = Some(
                    v.parse()
                        .map_err(|_| format!("--series-number: not an integer: {v}"))?,
                );
            }
            "--ignore-for" => a.ignore_for = true,
            "--split" => a.split = true,
            "--report" => a.report = Some(value(flag)?.into()),
            "-v" | "--verbose" => a.verbose = true,
            other => return Err(format!("unknown argument: {other} (see --help)")),
        }
    }
    a.rtstruct = rtstruct.ok_or("--rtstruct is required (see --help)")?;
    a.output = output.ok_or("--output is required (see --help)")?;
    if a.images.is_empty() {
        return Err("--images is required (see --help)".to_owned());
    }
    Ok(Command::Run(Box::new(a)))
}

/// Run `dicom_browser rt2seg <args>`: the exit code.
pub fn main(args: &[String]) -> i32 {
    attach_parent_console();
    let command = match parse_args(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("rt2seg: {e}");
            return EXIT_ERROR;
        }
    };
    let a = match command {
        Command::Help => {
            // Not `print!`: it panics when the reader closes the pipe early.
            let _ = std::io::Write::write_all(&mut std::io::stdout(), HELP.as_bytes());
            return EXIT_OK;
        }
        Command::Run(a) => a,
    };
    init_stderr_logging(a.verbose);
    run(&a, &mut std::io::stderr())
}

/// Convert as `a` says, writing the text report to `out`: the exit code.
pub(crate) fn run(a: &Rt2SegArgs, out: &mut dyn std::io::Write) -> i32 {
    let result = convert(a);
    let (code, json) = match &result {
        Ok((conv, paths)) => {
            let code = if conv.report.has_warnings() {
                EXIT_WARNINGS
            } else {
                EXIT_OK
            };
            let _ = write!(out, "{}", conv.report.to_text());
            for path in paths {
                let _ = writeln!(out, "written: {}", path.display());
            }
            let mut json = serde_json::to_value(&conv.report).unwrap_or_default();
            if let Some(map) = json.as_object_mut() {
                map.insert("status".into(), status(code).into());
                map.insert("exit_code".into(), code.into());
                let outputs: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
                map.insert("outputs".into(), outputs.into());
            }
            (code, json)
        }
        Err(e) => {
            let _ = writeln!(out, "rt2seg: {e}");
            (
                EXIT_ERROR,
                serde_json::json!({
                    "status": status(EXIT_ERROR),
                    "exit_code": EXIT_ERROR,
                    "error": e,
                }),
            )
        }
    };
    if let Some(path) = &a.report {
        let text = serde_json::to_string_pretty(&json).unwrap_or_default();
        if let Err(e) = std::fs::write(path, text) {
            let _ = writeln!(out, "rt2seg: writing the report {}: {e}", path.display());
            return EXIT_ERROR.max(code);
        }
    }
    code
}

fn status(code: i32) -> &'static str {
    match code {
        EXIT_OK => "converted",
        EXIT_WARNINGS => "converted_with_warnings",
        _ => "error",
    }
}

/// The conversion and the files it was written to, in instance order.
fn convert(a: &Rt2SegArgs) -> Result<(rt2seg::Conversion, Vec<PathBuf>), String> {
    check_output(&a.output, a.split)?;
    let rtstruct =
        open_lenient(&a.rtstruct).map_err(|e| format!("reading {}: {e}", a.rtstruct.display()))?;
    let class = rtstruct
        .element_opt(TAG_SOP_CLASS_UID)
        .ok()
        .flatten()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim().trim_end_matches('\0').to_owned())
        .unwrap_or_default();
    if class != RT_STRUCTURE_SET_STORAGE {
        return Err(format!(
            "{} is not an RT Structure Set (SOP Class {class})",
            a.rtstruct.display()
        ));
    }
    let codes = a.codes.as_deref().map(CodeMap::load).transpose()?;

    let skip = [a.rtstruct.as_path(), a.output.as_path()];
    let files = image_files(&a.images, &skip)?;
    let headers: Vec<ImageHeader> = files
        .par_iter()
        .filter_map(|path| match open_lenient_until(path, TAG_PIXEL_DATA) {
            Ok(obj) => Some(ImageHeader::from_object(&obj)),
            Err(e) => {
                log::debug!("[RT2SEG] skipping {}: {e}", path.display());
                None
            }
        })
        .collect();
    if headers.is_empty() {
        return Err(format!("no DICOM files among the {} given", files.len()));
    }
    let not_dicom = files.len() - headers.len();
    let (images, ignored) = rt2seg::select_series(&rtstruct, headers)?;
    let grid = ImageGrid::from_headers(&images)?;
    let options = Options {
        rois: a.rois.clone(),
        tolerance_mm: a.tolerance_mm,
        codes,
        series_number: a.series_number.unwrap_or(DEFAULT_SERIES_NUMBER),
        ignore_for: a.ignore_for,
        split: a.split,
        now: chrono::Local::now().naive_local(),
    };
    let conv = rt2seg::convert(&rtstruct, &grid, ignored + not_dicom, &options)?;
    let paths: Vec<PathBuf> = if a.split {
        if !a.output.is_dir() {
            std::fs::create_dir(&a.output)
                .map_err(|e| format!("creating {}: {e}", a.output.display()))?;
        }
        conv.instances
            .iter()
            .map(|i| a.output.join(split_file_name(i.number, &i.rois.join("+"))))
            .collect()
    } else if a.output.is_dir() {
        conv.instances
            .iter()
            .map(|i| a.output.join(format!("SEG_{}.dcm", i.sop_instance_uid)))
            .collect()
    } else {
        vec![a.output.clone()]
    };
    // All or nothing: a failed write takes back the files already written.
    for (n, (inst, path)) in conv.instances.iter().zip(&paths).enumerate() {
        if let Err(e) = write_atomic(&inst.object, path) {
            for p in &paths[..n] {
                let _ = std::fs::remove_file(p);
            }
            return Err(e);
        }
    }
    Ok((conv, paths))
}

/// `SEG_<nn>_<ROI name>.dcm`, the name reduced to characters every file
/// system takes.
fn split_file_name(number: usize, roi: &str) -> String {
    let name: String = roi
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | '+') {
                c
            } else {
                '_'
            }
        })
        .take(60)
        .collect();
    let name = name.trim_matches('_');
    if name.is_empty() {
        format!("SEG_{number:03}.dcm")
    } else {
        format!("SEG_{number:03}_{name}.dcm")
    }
}

/// Fail before any work when the output cannot be written: its folder
/// must exist. An existing folder as the output is fine (the SEG goes
/// into it); with `split` it must be a folder, or not exist yet.
fn check_output(output: &Path, split: bool) -> Result<(), String> {
    if output.is_dir() {
        return Ok(());
    }
    if split && output.exists() {
        return Err(format!(
            "with --split, -o must be a folder: {} is a file",
            output.display()
        ));
    }
    match output.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(parent) if !parent.is_dir() => Err(format!(
            "the output folder {} does not exist",
            parent.display()
        )),
        _ => Ok(()),
    }
}

/// Every file under `paths` (folders recursively), except `skip`.
fn image_files(paths: &[PathBuf], skip: &[&Path]) -> Result<Vec<PathBuf>, String> {
    let same = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    };
    let mut out = Vec::new();
    for p in paths {
        if p.is_dir() {
            for e in walkdir::WalkDir::new(p).follow_links(true) {
                let e = e.map_err(|e| format!("reading {}: {e}", p.display()))?;
                if e.file_type().is_file() {
                    out.push(e.into_path());
                }
            }
        } else if p.is_file() {
            out.push(p.clone());
        } else {
            return Err(format!("{} does not exist", p.display()));
        }
    }
    out.retain(|f| !skip.iter().any(|s| same(f, s)));
    out.sort();
    out.dedup();
    Ok(out)
}

fn init_stderr_logging(verbose: bool) {
    use simplelog::{ColorChoice, ConfigBuilder, LevelFilter, TermLogger, TerminalMode};
    let level = if verbose {
        LevelFilter::Debug
    } else {
        LevelFilter::Warn
    };
    let cfg = ConfigBuilder::new()
        .add_filter_allow_str("dicom_browser")
        .build();
    let _ = TermLogger::init(level, cfg, TerminalMode::Stderr, ColorChoice::Never);
}

/// A release build is a Windows GUI program: started from a terminal it has
/// no console, so its output would go nowhere. Attach to the parent's
/// console unless a parent process already redirected stdio (how a gateway
/// would call it); those handles work as they are.
#[cfg(windows)]
fn attach_parent_console() {
    use std::ffi::c_void;

    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(n_std_handle: u32) -> *mut c_void;
        fn AttachConsole(dw_process_id: u32) -> i32;
    }

    // SAFETY: plain Win32 calls without pointers passed in; a null or
    // invalid handle only means "no stderr", and AttachConsole failing
    // (no parent console) leaves the process as it was.
    unsafe {
        let handle = GetStdHandle(STD_ERROR_HANDLE);
        if handle.is_null() || handle as isize == -1 {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

#[cfg(not(windows))]
fn attach_parent_console() {}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_full_command_line_parses() {
        let c = parse_args(&args(&[
            "--rtstruct",
            "RS.dcm",
            "--images",
            "ct",
            "more/CT1.dcm",
            "-o",
            "SEG.dcm",
            "--roi",
            "PTV",
            "--roi=7",
            "--tolerance-mm",
            "1.5",
            "--codes=map.toml",
            "--series-number",
            "-5",
            "--ignore-for",
            "--split",
            "--report",
            "r.json",
            "--images=extra",
        ]))
        .unwrap();
        assert_eq!(
            c,
            Command::Run(Box::new(Rt2SegArgs {
                rtstruct: "RS.dcm".into(),
                images: vec!["ct".into(), "more/CT1.dcm".into(), "extra".into()],
                output: "SEG.dcm".into(),
                rois: vec!["PTV".into(), "7".into()],
                tolerance_mm: Some(1.5),
                codes: Some("map.toml".into()),
                series_number: Some(-5),
                ignore_for: true,
                split: true,
                report: Some("r.json".into()),
                verbose: false,
            }))
        );
    }

    #[test]
    fn split_file_names_are_safe() {
        assert_eq!(
            split_file_name(3, "GTV 01 F1 re +2.0 mm"),
            "SEG_003_GTV_01_F1_re_+2_0_mm.dcm"
        );
        assert_eq!(split_file_name(12, r"a/b\c:d*?"), "SEG_012_a_b_c_d.dcm");
        assert_eq!(split_file_name(1, "///"), "SEG_001.dcm");
        assert_eq!(split_file_name(1, "Hirnstamm ö"), "SEG_001_Hirnstamm_ö.dcm");
    }

    #[test]
    fn help_and_errors() {
        assert_eq!(parse_args(&args(&["--help"])).unwrap(), Command::Help);
        assert_eq!(
            parse_args(&args(&["--rtstruct", "a", "-h"])).unwrap(),
            Command::Help
        );
        let err = |s: &[&str]| parse_args(&args(s)).err().unwrap();
        assert!(err(&["--images", "ct", "-o", "x"]).contains("--rtstruct"));
        assert!(err(&["--rtstruct", "a", "--images", "ct"]).contains("--output"));
        assert!(err(&["--rtstruct", "a", "-o", "x"]).contains("--images"));
        assert!(err(&["--rtstruct", "a", "-o", "x", "--images"]).contains("at least one"));
        assert!(err(&["--rtstruct"]).contains("needs a value"));
        assert!(err(&["--frobnicate"]).contains("unknown"));
        assert!(err(&["--tolerance-mm", "abc"]).contains("not a number"));
        assert!(err(&["--tolerance-mm", "-1"]).contains("0 or more"));
        assert!(err(&["--series-number", "1.5"]).contains("integer"));
    }

    /// Test 8: the entry function on a phantom export written to a folder —
    /// exit code, the written SEG and the report JSON.
    #[test]
    fn rt2seg_converts_a_phantom_export_on_disk() {
        use crate::app::rtstruct_to_seg::tests::coarse_phantom_export_on_disk;

        let dir = std::env::temp_dir().join(format!("dcmb-rt2seg-cli-{}", uuid::Uuid::new_v4()));
        let (rtstruct, ct_dir) = coarse_phantom_export_on_disk(&dir);
        // A stray non-DICOM file among the images is ignored.
        std::fs::write(ct_dir.join("notes.txt"), "not dicom").unwrap();
        let output = dir.join("SEG.dcm");
        let report = dir.join("report.json");
        let a = Rt2SegArgs {
            rtstruct,
            images: vec![dir.clone()],
            output: output.clone(),
            report: Some(report.clone()),
            ..Default::default()
        };
        let mut text = Vec::new();
        let code = run(&a, &mut text);
        let text = String::from_utf8(text).unwrap();
        assert!(code == EXIT_OK || code == EXIT_WARNINGS, "{text}");
        assert!(output.is_file());
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap();
        assert_eq!(json["exit_code"], code);
        assert_eq!(json["status"], status(code));
        assert!(json["segments"].as_u64().unwrap() > 3);
        assert!(
            json["rois"].as_array().unwrap().len() >= json["segments"].as_u64().unwrap() as usize
        );
        assert_eq!(
            json["images_ignored"], 1,
            "the RTSTRUCT is skipped, the .txt ignored"
        );
        assert!(text.contains("written:"));

        // An existing folder as the output: the SEG goes into it.
        let out_dir = dir.join("out");
        std::fs::create_dir_all(&out_dir).unwrap();
        let a_dir = Rt2SegArgs {
            rtstruct: a.rtstruct.clone(),
            images: a.images.clone(),
            output: out_dir.clone(),
            report: Some(report.clone()),
            ..Default::default()
        };
        assert_ne!(run(&a_dir, &mut Vec::new()), EXIT_ERROR);
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap();
        assert_eq!(json["outputs"].as_array().unwrap().len(), 1);
        let written = PathBuf::from(json["outputs"][0].as_str().unwrap());
        assert_eq!(written.parent(), Some(out_dir.as_path()));
        assert!(written.is_file());
        assert!(
            written
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("SEG_2.25.")
        );

        // --split: one file per segment in a new folder.
        let split_dir = dir.join("split");
        let a_split = Rt2SegArgs {
            rtstruct: a.rtstruct.clone(),
            images: a.images.clone(),
            output: split_dir.clone(),
            split: true,
            report: Some(report.clone()),
            ..Default::default()
        };
        assert_ne!(run(&a_split, &mut Vec::new()), EXIT_ERROR);
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap();
        let outputs = json["outputs"].as_array().unwrap();
        assert_eq!(outputs.len() as u64, json["segments"].as_u64().unwrap());
        assert_eq!(
            json["seg_sop_instance_uids"].as_array().unwrap().len(),
            outputs.len()
        );
        assert_eq!(
            std::fs::read_dir(&split_dir).unwrap().count(),
            outputs.len()
        );
        assert!(outputs[0].as_str().unwrap().contains("SEG_001_"));
        // A file is no folder for --split.
        let a_file = Rt2SegArgs {
            output: output.clone(),
            ..a_split
        };
        let mut text = Vec::new();
        assert_eq!(run(&a_file, &mut text), EXIT_ERROR);
        assert!(
            String::from_utf8(text)
                .unwrap()
                .contains("must be a folder")
        );

        // A missing output folder fails before any work.
        let a_missing = Rt2SegArgs {
            rtstruct: a.rtstruct.clone(),
            images: a.images.clone(),
            output: dir.join("no").join("such").join("SEG.dcm"),
            ..Default::default()
        };
        let mut text = Vec::new();
        assert_eq!(run(&a_missing, &mut text), EXIT_ERROR);
        assert!(String::from_utf8(text).unwrap().contains("does not exist"));

        // An unknown ROI: exit 1, nothing written, the error in the report.
        let missing = dir.join("none.dcm");
        let a = Rt2SegArgs {
            output: missing.clone(),
            rois: vec!["No such ROI".into()],
            ..a
        };
        let mut text = Vec::new();
        assert_eq!(run(&a, &mut text), EXIT_ERROR);
        assert!(!missing.exists());
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap();
        assert_eq!(json["status"], "error");
        assert!(json["error"].as_str().unwrap().contains("No such ROI"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Opt-in: `RTSTRUCT_TEST_FILE` and `RTSTRUCT_TEST_IMAGES` name a
    /// clinical structure set and its images; checks success and a sane
    /// report. No-op when unset.
    #[test]
    fn rt2seg_converts_a_clinical_file_when_given() {
        let (Ok(rs), Ok(images)) = (
            std::env::var("RTSTRUCT_TEST_FILE"),
            std::env::var("RTSTRUCT_TEST_IMAGES"),
        ) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("dcmb-rt2seg-clin-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = Rt2SegArgs {
            rtstruct: rs.into(),
            images: vec![images.into()],
            output: dir.join("SEG.dcm"),
            report: Some(dir.join("report.json")),
            ..Default::default()
        };
        let mut text = Vec::new();
        let code = run(&a, &mut text);
        let text = String::from_utf8(text).unwrap();
        eprintln!("{text}");
        assert!(code == EXIT_OK || code == EXIT_WARNINGS, "{text}");
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("report.json")).unwrap())
                .unwrap();
        assert!(json["segments"].as_u64().unwrap() > 0);
        assert!(json["frames"].as_u64().unwrap() > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
