//! Headless command-line mode (plan-75 §4.1): `dicom_browser rt2seg …`
//! converts an RT Structure Set to a binary Segmentation without opening a
//! window. `main` dispatches here before anything else — before the
//! single-instance hand-off (which would pass the arguments to a running
//! GUI as paths), before file logging under `config_dir()` and before any
//! eframe/wgpu setup. Nothing here reads `connections.toml` or the
//! filesystem index; logs go to stderr.
//!
//! The SEG goes to files (`-o`), to C-STORE SCPs (`--c-store`) and/or to
//! STOW-RS servers (`--stow-rs`). Files are written first, all or nothing;
//! a send cannot be taken back, so a failed one is reported per instance.
//!
//! Exit codes: 0 converted, 1 error (nothing written or sent), 2 converted
//! with warnings (dropped contours, skipped ROIs, generic codes, an ignored
//! Frame of Reference mismatch), 3 converted but not every instance was
//! sent.

use std::path::{Path, PathBuf};

use rayon::prelude::*;
use serde::Serialize;

use crate::app::rtstruct_to_seg::codes::CodeMap;
use crate::app::rtstruct_to_seg::grid::{ImageGrid, ImageHeader};
use crate::app::rtstruct_to_seg::{
    self as rt2seg, DEFAULT_SERIES_NUMBER, Options, RT_STRUCTURE_SET_STORAGE,
};
use crate::dicomhelper::open::{open_lenient, open_lenient_until};
use crate::dicomhelper::write::write_atomic;
use dicom_dictionary_std::tags;

/// The first argument that selects this mode.
pub const RT2SEG: &str = "rt2seg";

pub const EXIT_OK: i32 = 0;
pub const EXIT_ERROR: i32 = 1;
pub const EXIT_WARNINGS: i32 = 2;
pub const EXIT_SEND_FAILED: i32 = 3;

const HELP: &str = "\
dicom_browser rt2seg: convert an RT Structure Set to a binary DICOM Segmentation

USAGE:
    dicom_browser rt2seg --rtstruct RS.dcm --images <dir|file>... -o SEG.dcm [OPTIONS]
    dicom_browser rt2seg --rtstruct RS.dcm --images <dir|file>... --c-store PACS@host:104
    dicom_browser rt2seg --rtstruct RS.dcm --images <dir|file>... --stow-rs http://host/dicom-web

REQUIRED:
    --rtstruct <file>        the RT Structure Set to convert
    --images <dir|file>...   the referenced image series: folders (searched
                             recursively) and/or files; repeatable. Only images
                             of the series the RTSTRUCT references are used.

DESTINATIONS (at least one; they combine, each is repeatable):
    -o, --output <file|dir>  where to write the SEG (written atomically); an
                             existing folder gets SEG_<SOP Instance UID>.dcm.
                             With --split: a folder (created if missing).
    --c-store <AET@host:port>  send by C-STORE to this SCP
    --stow-rs <url>          send by STOW-RS to this DICOMweb base URL (the
                             instances are POSTed to <url>/studies)
    --calling-aet <AET>      Calling AE title for --c-store (default
                             DICOM_BROWSER)
    Files are written first. A destination that fails an instance gets no
    further ones; instances already stored there stay stored.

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
    --rle                    encode the SEG as RLE Lossless (1.2.840.10008.1.2.5)
                             instead of uncompressed; the images' column count
                             must be a multiple of 8. A C-STORE SCP that refuses
                             it gets the uncompressed SEG instead.
    --report <file.json>     also write the report as JSON
    -v, --verbose            more log output on stderr
    -h, --help               this help

EXIT CODES:
    0  converted
    1  error, nothing written or sent
    2  converted with warnings (dropped contours, skipped ROIs, generic codes)
    3  converted (and written), but not every instance was sent

The report goes to stdout as text; errors and the log go to stderr. A pixel is set when its centre lies inside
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
    pub output: Option<PathBuf>,
    /// `AET@host:port` of each C-STORE SCP.
    pub c_store: Vec<String>,
    /// DICOMweb base URL of each STOW-RS server.
    pub stow_rs: Vec<String>,
    pub calling_aet: Option<String>,
    pub rois: Vec<String>,
    pub tolerance_mm: Option<f64>,
    pub codes: Option<PathBuf>,
    pub series_number: Option<i64>,
    pub ignore_for: bool,
    pub split: bool,
    pub rle: bool,
    pub report: Option<PathBuf>,
    pub verbose: bool,
}

/// Parse the arguments after `rt2seg`. Options take their value as the next
/// argument or after `=`; `--images` takes every following argument up to
/// the next option.
pub(crate) fn parse_args(args: &[String]) -> Result<Command, String> {
    let mut a = Rt2SegArgs::default();
    let mut rtstruct = None;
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
            "-o" | "--output" => {
                if a.output.is_some() {
                    return Err("-o may be given once".to_owned());
                }
                a.output = Some(PathBuf::from(value(flag)?));
            }
            "--c-store" => a.c_store.push(c_store_address(&value(flag)?)?),
            "--stow-rs" => {
                let v = value(flag)?;
                let lower = v.to_ascii_lowercase();
                if !(lower.starts_with("http://") || lower.starts_with("https://")) {
                    return Err(format!("--stow-rs needs an http(s):// URL, not {v}"));
                }
                a.stow_rs.push(v.trim_end_matches('/').to_owned());
            }
            "--calling-aet" => a.calling_aet = Some(ae_title(&value(flag)?, flag)?),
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
            "--rle" => a.rle = true,
            "--report" => a.report = Some(value(flag)?.into()),
            "-v" | "--verbose" => a.verbose = true,
            other => return Err(format!("unknown argument: {other} (see --help)")),
        }
    }
    a.rtstruct = rtstruct.ok_or("--rtstruct is required (see --help)")?;
    if a.output.is_none() && a.c_store.is_empty() && a.stow_rs.is_empty() {
        return Err("give a destination: -o, --c-store or --stow-rs (see --help)".to_owned());
    }
    if a.images.is_empty() {
        return Err("--images is required (see --help)".to_owned());
    }
    Ok(Command::Run(Box::new(a)))
}

/// An AE title: 1–16 characters, no backslash or control characters.
fn ae_title(v: &str, flag: &str) -> Result<String, String> {
    let t = v.trim();
    if t.is_empty() || t.len() > 16 || t.chars().any(|c| c == '\\' || c.is_control()) {
        return Err(format!("{flag}: not an AE title (1-16 characters): {v}"));
    }
    Ok(t.to_owned())
}

/// Check an `AET@host:port` C-STORE destination.
fn c_store_address(v: &str) -> Result<String, String> {
    let bad = || format!("--c-store needs AET@host:port, not {v}");
    let (aet, host_port) = v.split_once('@').ok_or_else(bad)?;
    ae_title(aet, "--c-store").map_err(|_| bad())?;
    let (host, port) = host_port.rsplit_once(':').ok_or_else(bad)?;
    if host.is_empty() || host.contains(['/', '\\']) {
        return Err(bad());
    }
    match port.parse::<u16>() {
        Ok(p) if p > 0 => Ok(v.trim().to_owned()),
        _ => Err(bad()),
    }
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
    run(&a, &mut std::io::stdout(), &mut std::io::stderr())
}

/// Convert as `a` says: the text report goes to `out`, errors and
/// per-instance send problems to `err` (the log, too, is on stderr).
/// Returns the exit code.
pub(crate) fn run(
    a: &Rt2SegArgs,
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
) -> i32 {
    let result = convert(a);
    let (code, json) = match &result {
        Ok(Converted { conv, rle, paths }) => {
            let _ = write!(out, "{}", conv.report.to_text());
            let native_bytes: usize = conv.instances.iter().map(|i| pixel_bytes(&i.object)).sum();
            if let Some(rle) = rle {
                let rle_bytes: usize = rle.iter().map(pixel_bytes).sum();
                let _ = writeln!(
                    out,
                    "encoding: RLE Lossless, Pixel Data {rle_bytes} bytes ({:.1} % of {native_bytes})",
                    100.0 * rle_bytes as f64 / native_bytes.max(1) as f64
                );
            }
            for path in paths {
                let _ = writeln!(out, "written: {}", path.display());
            }
            let _ = out.flush();
            let sent = send(a, conv, rle.as_deref(), out, err);
            let code = if sent.iter().any(|s| s.status != SendStatus::Stored) {
                EXIT_SEND_FAILED
            } else if conv.report.has_warnings() {
                EXIT_WARNINGS
            } else {
                EXIT_OK
            };
            let mut json = serde_json::to_value(&conv.report).unwrap_or_default();
            if let Some(map) = json.as_object_mut() {
                map.insert("status".into(), status(code).into());
                map.insert("exit_code".into(), code.into());
                let outputs: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
                map.insert("outputs".into(), outputs.into());
                map.insert("encoding".into(), encoding_name(rle.is_some()).into());
                map.insert(
                    "sent".into(),
                    serde_json::to_value(&sent).unwrap_or_default(),
                );
            }
            (code, json)
        }
        Err(e) => {
            let _ = writeln!(err, "rt2seg: {e}");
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
            let _ = writeln!(err, "rt2seg: writing the report {}: {e}", path.display());
            return EXIT_ERROR.max(code);
        }
    }
    code
}

fn status(code: i32) -> &'static str {
    match code {
        EXIT_OK => "converted",
        EXIT_WARNINGS => "converted_with_warnings",
        EXIT_SEND_FAILED => "send_failed",
        _ => "error",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum SendStatus {
    Stored,
    Failed,
    /// Not tried: an earlier instance failed on this destination.
    NotSent,
}

/// What became of one instance at one destination.
#[derive(Debug, Serialize)]
struct Sent {
    /// `C-STORE AET@host:port` or `STOW-RS <url>`.
    destination: String,
    sop_instance_uid: String,
    instance_number: usize,
    status: SendStatus,
    /// The encoding that was stored: `rle` or `native`.
    #[serde(skip_serializing_if = "Option::is_none")]
    encoding: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn encoding_name(rle: bool) -> &'static str {
    if rle { "rle" } else { "native" }
}

/// Bytes of Pixel Data: native, or the sum of the fragments.
fn pixel_bytes(obj: &dicom_object::DefaultDicomObject) -> usize {
    let Ok(e) = obj.element(tags::PIXEL_DATA) else {
        return 0;
    };
    match e.value().fragments() {
        Some(fragments) => fragments.iter().map(Vec::len).sum(),
        None => e.to_bytes().map(|b| b.len()).unwrap_or(0),
    }
}

/// Send every instance to every `--c-store` and `--stow-rs` destination, in
/// instance order, one after another. A destination that fails an instance
/// gets no further ones: whatever made it fail (unreachable, the SOP class
/// refused, …) would most likely fail them all, each after its own timeout.
///
/// With `rle`, those instances are sent. A C-STORE that fails one retries
/// it once uncompressed: the SCP may not accept RLE for a SEG, and the
/// association offers only the object's own transfer syntax (dicom-rs
/// cannot transcode 1-bit RLE). STOW-RS sends what it is given.
fn send(
    a: &Rt2SegArgs,
    conv: &rt2seg::Conversion,
    rle: Option<&[dicom_object::DefaultDicomObject]>,
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
) -> Vec<Sent> {
    use crate::config::{Connection, DicomWebConfig, DimseConfig};

    // (label, connection, may fall back to the native encoding)
    let mut destinations: Vec<(String, Connection, bool)> = Vec::new();
    for addr in &a.c_store {
        let mut cfg = DimseConfig::new(addr.clone());
        if let Some(aet) = &a.calling_aet {
            cfg.calling_ae_title = aet.clone();
        }
        destinations.push((format!("C-STORE {addr}"), Connection::Dimse(cfg), true));
    }
    for url in &a.stow_rs {
        destinations.push((
            format!("STOW-RS {url}"),
            Connection::DicomWeb(DicomWebConfig::new(url.clone())),
            false,
        ));
    }

    let mut sent = Vec::new();
    for (label, connection, fallback) in destinations {
        let backend = crate::backend::build_backend(connection).backend;
        let mut failed = false;
        let mut stored = 0;
        for (n, inst) in conv.instances.iter().enumerate() {
            let (status, encoding, error) = if failed {
                (SendStatus::NotSent, None, None)
            } else {
                let encoded = rle.map(|r| &r[n]);
                let mut result = backend
                    .store_instance_object(encoded.unwrap_or(&inst.object))
                    .map(|()| encoding_name(encoded.is_some()));
                if let (Err(e), true, true) = (&result, encoded.is_some(), fallback) {
                    let _ = writeln!(
                        err,
                        "{label}: instance {} as RLE failed ({e}); sending it uncompressed",
                        inst.number
                    );
                    result = backend
                        .store_instance_object(&inst.object)
                        .map(|()| encoding_name(false));
                }
                match result {
                    Ok(encoding) => {
                        stored += 1;
                        (SendStatus::Stored, Some(encoding), None)
                    }
                    Err(e) => {
                        failed = true;
                        let _ = writeln!(err, "{label}: instance {} failed: {e}", inst.number);
                        (SendStatus::Failed, None, Some(e.0))
                    }
                }
            };
            sent.push(Sent {
                destination: label.clone(),
                sop_instance_uid: inst.sop_instance_uid.clone(),
                instance_number: inst.number,
                status,
                encoding,
                error,
            });
        }
        let _ = writeln!(
            out,
            "{label}: {stored} of {} instance(s) stored",
            conv.instances.len()
        );
    }
    sent
}

/// What `convert` produced.
struct Converted {
    conv: rt2seg::Conversion,
    /// With `--rle`: the instances RLE-encoded, in instance order.
    rle: Option<Vec<dicom_object::DefaultDicomObject>>,
    /// The files written, in instance order.
    paths: Vec<PathBuf>,
}

/// Convert, encode and write the files.
fn convert(a: &Rt2SegArgs) -> Result<Converted, String> {
    if let Some(output) = &a.output {
        check_output(output, a.split)?;
    }
    let rtstruct =
        open_lenient(&a.rtstruct).map_err(|e| format!("reading {}: {e}", a.rtstruct.display()))?;
    let class = rtstruct
        .element_opt(tags::SOP_CLASS_UID)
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

    let mut skip = vec![a.rtstruct.as_path()];
    skip.extend(a.output.as_deref());
    let files = image_files(&a.images, &skip)?;
    let headers: Vec<ImageHeader> = files
        .par_iter()
        .filter_map(|path| match open_lenient_until(path, tags::PIXEL_DATA) {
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
    let rle = if a.rle {
        Some(
            conv.instances
                .par_iter()
                .map(|i| rt2seg::rle::encode_seg(&i.object))
                .collect::<Result<Vec<_>, _>>()?,
        )
    } else {
        None
    };
    let Some(output) = &a.output else {
        return Ok(Converted {
            conv,
            rle,
            paths: Vec::new(),
        });
    };
    let paths: Vec<PathBuf> = if a.split {
        if !output.is_dir() {
            std::fs::create_dir(output)
                .map_err(|e| format!("creating {}: {e}", output.display()))?;
        }
        conv.instances
            .iter()
            .map(|i| output.join(split_file_name(i.number, &i.rois.join("+"))))
            .collect()
    } else if output.is_dir() {
        conv.instances
            .iter()
            .map(|i| output.join(format!("SEG_{}.dcm", i.sop_instance_uid)))
            .collect()
    } else {
        vec![output.clone()]
    };
    // All or nothing: a failed write takes back the files already written.
    for (n, (inst, path)) in conv.instances.iter().zip(&paths).enumerate() {
        let obj = rle.as_ref().map_or(&inst.object, |r| &r[n]);
        if let Err(e) = write_atomic(obj, path) {
            for p in &paths[..n] {
                let _ = std::fs::remove_file(p);
            }
            return Err(e);
        }
    }
    Ok(Converted { conv, rle, paths })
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
/// no console, so its output would go nowhere. When stdout or stderr has no
/// handle, attach to the parent's console; a stream the parent already
/// redirected (`> report.txt`, `2> log.txt`, a gateway's pipes) keeps its
/// handle.
#[cfg(windows)]
fn attach_parent_console() {
    use std::ffi::c_void;

    const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(n_std_handle: u32) -> *mut c_void;
        fn SetStdHandle(n_std_handle: u32, h_handle: *mut c_void) -> i32;
        fn AttachConsole(dw_process_id: u32) -> i32;
    }

    let valid = |h: *mut c_void| !h.is_null() && h as isize != -1;
    // SAFETY: plain Win32 calls; the only pointers passed are handles that
    // GetStdHandle returned. AttachConsole failing (no parent console)
    // leaves the process as it was.
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        let err = GetStdHandle(STD_ERROR_HANDLE);
        if valid(out) && valid(err) {
            return;
        }
        if AttachConsole(ATTACH_PARENT_PROCESS) != 0 {
            // Attaching may point every std handle at the console: put the
            // redirected ones back.
            if valid(out) {
                SetStdHandle(STD_OUTPUT_HANDLE, out);
            }
            if valid(err) {
                SetStdHandle(STD_ERROR_HANDLE, err);
            }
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
            "--c-store",
            "PACS@pacs.example:104",
            "--c-store=OTHER@10.0.0.1:11112",
            "--stow-rs",
            "https://host/dicom-web/",
            "--calling-aet",
            "RT2SEG",
            "--rle",
        ]))
        .unwrap();
        assert_eq!(
            c,
            Command::Run(Box::new(Rt2SegArgs {
                rtstruct: "RS.dcm".into(),
                images: vec!["ct".into(), "more/CT1.dcm".into(), "extra".into()],
                output: Some("SEG.dcm".into()),
                c_store: vec![
                    "PACS@pacs.example:104".into(),
                    "OTHER@10.0.0.1:11112".into()
                ],
                stow_rs: vec!["https://host/dicom-web".into()],
                calling_aet: Some("RT2SEG".into()),
                rois: vec!["PTV".into(), "7".into()],
                tolerance_mm: Some(1.5),
                codes: Some("map.toml".into()),
                series_number: Some(-5),
                ignore_for: true,
                split: true,
                rle: true,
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
        assert!(err(&["--rtstruct", "a", "--images", "ct"]).contains("destination"));
        assert!(err(&["-o", "a", "-o", "b"]).contains("once"));
        for bad in [
            "host:104",
            "PACS@host",
            "PACS@host:x",
            "PACS@host:0",
            "PACS@:104",
            "@host:104",
            "SEVENTEEN_CHARS_X@host:104",
            r"C:\Users\a@b.com\out",
        ] {
            assert!(err(&["--c-store", bad]).contains("AET@host:port"), "{bad}");
        }
        assert!(err(&["--stow-rs", "host/dicom-web"]).contains("http"));
        assert!(err(&["--calling-aet", "A\\B"]).contains("AE title"));
        // A destination alone is enough; -o is not required.
        assert!(matches!(
            parse_args(&args(&[
                "--rtstruct",
                "a",
                "--images",
                "ct",
                "--stow-rs",
                "http://h"
            ])),
            Ok(Command::Run(_))
        ));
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
            output: Some(output.clone()),
            report: Some(report.clone()),
            ..Default::default()
        };
        let (code, text, err) = run_captured(&a);
        assert!(code == EXIT_OK || code == EXIT_WARNINGS, "{text}{err}");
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
        assert!(text.contains("written:"), "the report goes to stdout");
        assert!(!err.contains("written:"));

        // An existing folder as the output: the SEG goes into it.
        let out_dir = dir.join("out");
        std::fs::create_dir_all(&out_dir).unwrap();
        let a_dir = Rt2SegArgs {
            rtstruct: a.rtstruct.clone(),
            images: a.images.clone(),
            output: Some(out_dir.clone()),
            report: Some(report.clone()),
            ..Default::default()
        };
        assert_ne!(run_captured(&a_dir).0, EXIT_ERROR);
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
            output: Some(split_dir.clone()),
            split: true,
            report: Some(report.clone()),
            ..Default::default()
        };
        assert_ne!(run_captured(&a_split).0, EXIT_ERROR);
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
            output: Some(output.clone()),
            ..a_split
        };
        let (code, text, err) = run_captured(&a_file);
        assert_eq!(code, EXIT_ERROR);
        assert!(err.contains("must be a folder"), "errors go to stderr");
        assert!(text.is_empty(), "{text}");

        // A missing output folder fails before any work.
        let a_missing = Rt2SegArgs {
            rtstruct: a.rtstruct.clone(),
            images: a.images.clone(),
            output: Some(dir.join("no").join("such").join("SEG.dcm")),
            ..Default::default()
        };
        let (code, _, err) = run_captured(&a_missing);
        assert_eq!(code, EXIT_ERROR);
        assert!(err.contains("does not exist"), "{err}");

        // An unknown ROI: exit 1, nothing written, the error in the report.
        let missing = dir.join("none.dcm");
        let a = Rt2SegArgs {
            output: Some(missing.clone()),
            rois: vec!["No such ROI".into()],
            ..a
        };
        assert_eq!(run_captured(&a).0, EXIT_ERROR);
        assert!(!missing.exists());
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&report).unwrap()).unwrap();
        assert_eq!(json["status"], "error");
        assert!(json["error"].as_str().unwrap().contains("No such ROI"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A minimal HTTP server answering every request with `status`. Returns
    /// its DICOMweb base URL and, per request, (path, content type, body
    /// length) — sent before the answer, so it is there when the client
    /// returns.
    fn stow_server(status: u16) -> (String, std::sync::mpsc::Receiver<(String, String, usize)>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for sock in listener.incoming() {
                let Ok(sock) = sock else { return };
                let mut reader = BufReader::new(sock);
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
                let (mut len, mut content_type) = (0usize, String::new());
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    let (k, v) = h.split_once(':').unwrap_or(("", ""));
                    match k.to_ascii_lowercase().as_str() {
                        "content-length" => len = v.trim().parse().unwrap_or(0),
                        "content-type" => content_type = v.trim().to_owned(),
                        _ => {}
                    }
                }
                let mut body = vec![0; len];
                let _ = reader.read_exact(&mut body);
                if tx.send((path, content_type, len)).is_err() {
                    return;
                }
                let mut sock = reader.into_inner();
                let _ = write!(
                    sock,
                    "HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
            }
        });
        (format!("http://{addr}/dicom-web"), rx)
    }

    /// `run`, with stdout and stderr captured: (exit code, stdout, stderr).
    fn run_captured(a: &Rt2SegArgs) -> (i32, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(a, &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn read_json(path: &Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// STOW-RS without -o: every instance POSTed to `<url>/studies`, nothing
    /// written; a refused first instance stops that destination (exit 3).
    /// And an unreachable C-STORE SCP: exit 3, the conversion still reported.
    #[test]
    fn rt2seg_sends_by_stow_rs_and_reports_failed_sends() {
        use crate::app::rtstruct_to_seg::tests::coarse_phantom_export_on_disk;

        let dir = std::env::temp_dir().join(format!("dcmb-rt2seg-send-{}", uuid::Uuid::new_v4()));
        let (rtstruct, _) = coarse_phantom_export_on_disk(&dir);
        let report = dir.join("report.json");
        let (url, rx) = stow_server(200);
        let a = Rt2SegArgs {
            rtstruct,
            images: vec![dir.clone()],
            stow_rs: vec![url],
            split: true,
            report: Some(report.clone()),
            ..Default::default()
        };
        let (code, text, err) = run_captured(&a);
        assert!(code == EXIT_OK || code == EXIT_WARNINGS, "{text}{err}");
        let json = read_json(&report);
        let n = json["seg_sop_instance_uids"].as_array().unwrap().len();
        assert!(n > 1);
        let requests: Vec<_> = rx.try_iter().collect();
        assert_eq!(requests.len(), n);
        for (path, content_type, len) in &requests {
            assert_eq!(path, "/dicom-web/studies");
            assert!(
                content_type.starts_with("multipart/related"),
                "{content_type}"
            );
            assert!(*len > 1000);
        }
        let sent = json["sent"].as_array().unwrap();
        assert_eq!(sent.len(), n);
        assert!(sent.iter().all(|s| s["status"] == "stored"), "{sent:?}");
        assert!(json["outputs"].as_array().unwrap().is_empty());
        assert!(
            text.contains(&format!("{n} of {n} instance(s) stored")),
            "{text}"
        );

        let (url, rx) = stow_server(400);
        let a = Rt2SegArgs {
            stow_rs: vec![url],
            ..a
        };
        let (code, text, err) = run_captured(&a);
        assert_eq!(code, EXIT_SEND_FAILED);
        assert!(err.contains("instance 1 failed"), "{err}");
        assert!(
            text.contains(&format!("0 of {n} instance(s) stored")),
            "{text}"
        );
        assert_eq!(
            rx.try_iter().count(),
            1,
            "no further instance after a refusal"
        );
        let json = read_json(&report);
        assert_eq!(json["status"], "send_failed");
        let sent = json["sent"].as_array().unwrap();
        assert_eq!(sent[0]["status"], "failed");
        assert!(sent[0]["error"].as_str().unwrap().contains("400"));
        assert!(sent[1..].iter().all(|s| s["status"] == "not_sent"));

        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let a = Rt2SegArgs {
            stow_rs: Vec::new(),
            c_store: vec![format!("NOBODY@127.0.0.1:{port}")],
            split: false,
            ..a
        };
        assert_eq!(run_captured(&a).0, EXIT_SEND_FAILED);
        let json = read_json(&report);
        assert!(json["segments"].as_u64().unwrap() > 1);
        assert_eq!(json["sent"][0]["status"], "failed");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `--rle`: the written files are RLE Lossless and STOW-RS gets the
    /// same; the report says so.
    #[test]
    fn rt2seg_writes_and_sends_rle() {
        use crate::app::rtstruct_to_seg::tests::{coarse_width8, phantom_export_on_disk};

        let dir = std::env::temp_dir().join(format!("dcmb-rt2seg-rle-{}", uuid::Uuid::new_v4()));
        let (rtstruct, _) = phantom_export_on_disk(&dir, coarse_width8);
        let report = dir.join("report.json");
        let out_dir = dir.join("rle");
        let (url, rx) = stow_server(200);
        let a = Rt2SegArgs {
            rtstruct,
            images: vec![dir.join("CT")],
            output: Some(out_dir.clone()),
            stow_rs: vec![url],
            split: true,
            rle: true,
            report: Some(report.clone()),
            ..Default::default()
        };
        let (code, text, err) = run_captured(&a);
        assert!(code == EXIT_OK || code == EXIT_WARNINGS, "{text}{err}");
        assert!(text.contains("encoding: RLE Lossless"), "{text}");
        let json = read_json(&report);
        assert_eq!(json["encoding"], "rle");
        let outputs = json["outputs"].as_array().unwrap();
        assert!(outputs.len() > 1);
        for path in outputs {
            let obj = dicom_object::open_file(path.as_str().unwrap()).unwrap();
            assert_eq!(
                obj.meta().transfer_syntax().trim_end_matches('\0'),
                rt2seg::rle::RLE_LOSSLESS
            );
            assert!(
                obj.element(tags::PIXEL_DATA)
                    .unwrap()
                    .value()
                    .fragments()
                    .is_some()
            );
        }
        let sent = json["sent"].as_array().unwrap();
        assert_eq!(sent.len(), outputs.len());
        assert!(sent.iter().all(|s| s["encoding"] == "rle"), "{sent:?}");
        // The POSTed bodies are the RLE files' size, not the native ones'.
        let posted: usize = rx.try_iter().map(|(_, _, len)| len).sum();
        let on_disk: u64 = outputs
            .iter()
            .map(|p| std::fs::metadata(p.as_str().unwrap()).unwrap().len())
            .sum();
        assert!(
            (posted as u64) < on_disk + 4096 * outputs.len() as u64,
            "{posted} vs {on_disk}"
        );

        // The 45-column coarse export: refused before anything is written.
        let narrow = dir.join("narrow");
        let (rtstruct, ct) =
            crate::app::rtstruct_to_seg::tests::coarse_phantom_export_on_disk(&narrow);
        let a = Rt2SegArgs {
            rtstruct,
            images: vec![ct],
            output: Some(narrow.join("SEG.dcm")),
            rle: true,
            ..Default::default()
        };
        let (code, _, err) = run_captured(&a);
        assert_eq!(code, EXIT_ERROR);
        assert!(err.contains("multiple of 8"), "{err}");
        assert!(!narrow.join("SEG.dcm").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// C-STORE end to end against dcmtk's `storescp` (must be on PATH):
    /// `cargo test rt2seg_sends_by_c_store -- --ignored`
    #[test]
    #[ignore = "requires dcmtk storescp on PATH"]
    fn rt2seg_sends_by_c_store() {
        use crate::app::rtstruct_to_seg::tests::coarse_phantom_export_on_disk;

        let dir = std::env::temp_dir().join(format!("dcmb-rt2seg-cstore-{}", uuid::Uuid::new_v4()));
        let (rtstruct, _) = coarse_phantom_export_on_disk(&dir);
        let received = dir.join("received");
        std::fs::create_dir_all(&received).unwrap();
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let mut scp = std::process::Command::new("storescp")
            .arg("--output-directory")
            .arg(&received)
            .arg(port.to_string())
            .spawn()
            .expect("spawn storescp");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "storescp did not start"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let a = Rt2SegArgs {
            rtstruct,
            images: vec![dir.clone()],
            c_store: vec![format!("STORESCP@127.0.0.1:{port}")],
            calling_aet: Some("RT2SEG_TEST".into()),
            split: true,
            report: Some(dir.join("report.json")),
            ..Default::default()
        };
        let (code, text, err) = run_captured(&a);
        let stored = std::fs::read_dir(&received).unwrap().count();
        scp.kill().ok();
        scp.wait().ok();
        assert!(code == EXIT_OK || code == EXIT_WARNINGS, "{text}{err}");
        let json = read_json(&dir.join("report.json"));
        assert_eq!(
            stored,
            json["seg_sop_instance_uids"].as_array().unwrap().len()
        );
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
            output: Some(dir.join("SEG.dcm")),
            report: Some(dir.join("report.json")),
            ..Default::default()
        };
        let (code, text, err) = run_captured(&a);
        eprintln!("{text}{err}");
        assert!(code == EXIT_OK || code == EXIT_WARNINGS, "{text}{err}");
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("report.json")).unwrap())
                .unwrap();
        assert!(json["segments"].as_u64().unwrap() > 0);
        assert!(json["frames"].as_u64().unwrap() > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
