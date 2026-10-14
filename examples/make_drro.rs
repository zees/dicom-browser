//! Dev tool (plan-51): write a synthetic IHE-RO DRRO Deformable Spatial
//! Registration that registers an image series to itself with a known field.
//! Not shipped; for the manual GUI test of the deformable REG viewer.
//!
//! ```text
//! cargo run --example make_drro -- <series dir> <out.dcm> [shift|sine] [amplitude mm] [pre-shift-x mm]
//! ```
//!
//! * `shift` (default): Δ = (A, 0, 0) everywhere.
//! * `sine`: Δ = (A·sin(2π·z/120), A·sin(2π·x/120), 0) — smooth bending.
//! * `pre-shift-x`: an optional RIGID pre-deformation matrix translating by
//!   that much along x (maps Registered → Source, added to Δ).
//!
//! The field is a pull-back, `x_source = M_pre · x + Δ(x)`: the pixel at `x`
//! shows Source content from `x + Δ`, so the Source *appears moved by −Δ*.
//! With the default `shift 10` the amber copy sits 10 mm towards −x (patient
//! right), i.e. to the screen left in an axial view in radiological
//! convention.
//!
//! The grid follows the series' IOP and covers its extent with ~10 mm cells.
//! Both items share the series' frame of reference, so the viewer's
//! grid-presence side detection is exercised.

use std::path::{Path, PathBuf};

use dicom_core::value::{C, DataSetSequence};
use dicom_core::{DataElement, PrimitiveValue, Tag, VR, value::Value as DicomValue};
use dicom_object::{FileMetaTableBuilder, InMemDicomObject, OpenFileOptions};

const SOP_REG_DEFORMABLE: &str = "1.2.840.10008.5.1.4.1.1.66.3";
const CELL_MM: f32 = 10.0;

struct Image {
    sop_class: String,
    sop_uid: String,
    ipp: [f32; 3],
    header: InMemDicomObject,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!(
            "usage: make_drro <series dir> <out.dcm> [shift|sine] [amplitude mm] [pre-shift-x mm]"
        );
        std::process::exit(2);
    }
    let dir = PathBuf::from(&args[0]);
    let out = PathBuf::from(&args[1]);
    let mode = args.get(2).map(String::as_str).unwrap_or("shift");
    let amp: f32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(10.0);
    let pre_x: f32 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(0.0);
    if !matches!(mode, "shift" | "sine") {
        eprintln!("mode must be shift or sine");
        std::process::exit(2);
    }
    if let Err(e) = run(&dir, &out, mode, amp, pre_x) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run(dir: &Path, out: &Path, mode: &str, amp: f32, pre_x: f32) -> Result<(), String> {
    let images = read_series(dir)?;
    let first = &images[0].header;
    let iop = floats(first, Tag(0x0020, 0x0037), 6)?;
    let spacing = floats(first, Tag(0x0028, 0x0030), 2)?; // row\col spacing
    let rows = num(first, Tag(0x0028, 0x0010))? as f32;
    let cols = num(first, Tag(0x0028, 0x0011))? as f32;
    let row_dir = [iop[0], iop[1], iop[2]];
    let col_dir = [iop[3], iop[4], iop[5]];
    let normal = cross(row_dir, col_dir);

    // Extent: in-plane from the image size, through-plane from the IPPs.
    let ts: Vec<f32> = images.iter().map(|i| dot(i.ipp, normal)).collect();
    let (t0, t1) = ts
        .iter()
        .fold((f32::MAX, f32::MIN), |(a, b), &t| (a.min(t), b.max(t)));
    let lowest = &images[ts.iter().position(|&t| t == t0).unwrap()];
    let origin = lowest.ipp;
    let extent = [
        (cols - 1.0) * spacing[1],
        (rows - 1.0) * spacing[0],
        t1 - t0,
    ];
    let dims: [u32; 3] = std::array::from_fn(|a| ((extent[a] / CELL_MM).ceil() as u32 + 1).max(2));
    let res: [f32; 3] = std::array::from_fn(|a| (extent[a] / (dims[a] - 1) as f32).max(0.1));

    let n = (dims[0] * dims[1] * dims[2]) as usize;
    let mut data: Vec<f32> = Vec::with_capacity(3 * n);
    let two_pi = std::f32::consts::TAU;
    for k in 0..dims[2] {
        for j in 0..dims[1] {
            for i in 0..dims[0] {
                let p: [f32; 3] = std::array::from_fn(|n| {
                    origin[n]
                        + i as f32 * res[0] * row_dir[n]
                        + j as f32 * res[1] * col_dir[n]
                        + k as f32 * res[2] * normal[n]
                });
                let d = match mode {
                    "sine" => [
                        amp * (two_pi * p[2] / 120.0).sin(),
                        amp * (two_pi * p[0] / 120.0).sin(),
                        0.0,
                    ],
                    _ => [amp, 0.0, 0.0],
                };
                data.extend_from_slice(&d);
            }
        }
    }

    let frame = text(first, Tag(0x0020, 0x0052));
    if frame.is_empty() {
        return Err("the series has no Frame of Reference UID".into());
    }
    let study_uid = text(first, Tag(0x0020, 0x000D));
    let series_uid = text(first, Tag(0x0020, 0x000E));
    let sop_uid = new_uid();
    let now = chrono::Local::now();
    let (date, time) = (
        now.format("%Y%m%d").to_string(),
        now.format("%H%M%S").to_string(),
    );

    let mut obj = InMemDicomObject::new_empty();
    put(&mut obj, Tag(0x0008, 0x0016), VR::UI, SOP_REG_DEFORMABLE);
    put(&mut obj, Tag(0x0008, 0x0018), VR::UI, &sop_uid);
    for tag in [
        Tag(0x0008, 0x0020), // Study Date
        Tag(0x0008, 0x0030), // Study Time
        Tag(0x0008, 0x0050), // Accession Number
        Tag(0x0008, 0x0090), // Referring Physician
        Tag(0x0010, 0x0010), // Patient Name
        Tag(0x0010, 0x0020), // Patient ID
        Tag(0x0010, 0x0030), // Birth Date
        Tag(0x0010, 0x0040), // Sex
        Tag(0x0020, 0x000D), // Study Instance UID
        Tag(0x0020, 0x0010), // Study ID
    ] {
        if let Ok(e) = first.element(tag) {
            obj.put(e.clone());
        }
    }
    put(&mut obj, Tag(0x0008, 0x0021), VR::DA, &date);
    put(&mut obj, Tag(0x0008, 0x0023), VR::DA, &date);
    put(&mut obj, Tag(0x0008, 0x0031), VR::TM, &time);
    put(&mut obj, Tag(0x0008, 0x0033), VR::TM, &time);
    put(&mut obj, Tag(0x0008, 0x0060), VR::CS, "REG");
    put(
        &mut obj,
        Tag(0x0008, 0x0070),
        VR::LO,
        "dicom-browser make_drro",
    );
    put(
        &mut obj,
        Tag(0x0008, 0x103E),
        VR::LO,
        &format!("Synthetic DVF ({mode} {amp} mm)"),
    );
    put(&mut obj, Tag(0x0020, 0x000E), VR::UI, &new_uid());
    put(&mut obj, Tag(0x0020, 0x0011), VR::IS, "9051");
    put(&mut obj, Tag(0x0020, 0x0013), VR::IS, "1");
    put(&mut obj, Tag(0x0020, 0x0052), VR::UI, &frame);
    put(&mut obj, Tag(0x0070, 0x0080), VR::CS, "SYNTH_DVF");
    put(
        &mut obj,
        Tag(0x0070, 0x0081),
        VR::LO,
        &format!("Synthetic self-registration: {mode}, amplitude {amp} mm, pre-shift x {pre_x} mm"),
    );
    put(&mut obj, Tag(0x0070, 0x0084), VR::PN, "make_drro");

    // Common Instance Reference: Referenced Series Sequence.
    let refs: Vec<InMemDicomObject> = images
        .iter()
        .map(|i| {
            let mut r = InMemDicomObject::new_empty();
            put(&mut r, Tag(0x0008, 0x1150), VR::UI, &i.sop_class);
            put(&mut r, Tag(0x0008, 0x1155), VR::UI, &i.sop_uid);
            r
        })
        .collect();
    let mut ref_series = InMemDicomObject::new_empty();
    put(&mut ref_series, Tag(0x0020, 0x000E), VR::UI, &series_uid);
    put_seq(&mut ref_series, Tag(0x0008, 0x114A), refs.clone());
    put_seq(&mut obj, Tag(0x0008, 0x1115), vec![ref_series]);

    let mut registered = InMemDicomObject::new_empty();
    put(&mut registered, Tag(0x0064, 0x0003), VR::UI, &frame);
    put_seq(&mut registered, Tag(0x0008, 0x1140), refs.clone());
    put_seq(
        &mut registered,
        Tag(0x0070, 0x030D),
        vec![code("125021", "Frame of Reference Identity")],
    );

    let mut grid = InMemDicomObject::new_empty();
    put(&mut grid, Tag(0x0020, 0x0032), VR::DS, &ds(&origin));
    put(&mut grid, Tag(0x0020, 0x0037), VR::DS, &ds(&iop));
    grid.put(DataElement::new(
        Tag(0x0064, 0x0007),
        VR::UL,
        PrimitiveValue::U32(C::from_slice(&dims)),
    ));
    grid.put(DataElement::new(
        Tag(0x0064, 0x0008),
        VR::FD,
        PrimitiveValue::F64(res.iter().map(|&r| r as f64).collect()),
    ));
    grid.put(DataElement::new(
        Tag(0x0064, 0x0009),
        VR::OF,
        PrimitiveValue::F32(C::from_vec(data)),
    ));

    let mut source = InMemDicomObject::new_empty();
    put(&mut source, Tag(0x0064, 0x0003), VR::UI, &frame);
    put_seq(&mut source, Tag(0x0008, 0x1140), refs);
    put_seq(
        &mut source,
        Tag(0x0070, 0x030D),
        vec![code("125024", "Image Content-based Alignment")],
    );
    if pre_x != 0.0 {
        let mut pre = InMemDicomObject::new_empty();
        put(&mut pre, Tag(0x0070, 0x030C), VR::CS, "RIGID");
        put(
            &mut pre,
            Tag(0x3006, 0x00C6),
            VR::DS,
            &ds(&[
                1.0, 0.0, 0.0, pre_x, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
            ]),
        );
        put_seq(&mut source, Tag(0x0064, 0x000F), vec![pre]);
    }
    put_seq(&mut source, Tag(0x0064, 0x0005), vec![grid]);

    put_seq(&mut obj, Tag(0x0064, 0x0002), vec![registered, source]);

    let file = obj
        .with_meta(
            FileMetaTableBuilder::new()
                .media_storage_sop_class_uid(SOP_REG_DEFORMABLE)
                .media_storage_sop_instance_uid(&sop_uid)
                .transfer_syntax("1.2.840.10008.1.2.1"),
        )
        .map_err(|e| format!("meta: {e}"))?;
    file.write_to_file(out)
        .map_err(|e| format!("write {}: {e}", out.display()))?;
    println!(
        "wrote {} — study {study_uid}, series {series_uid}, {} images, grid {}×{}×{} @ \
         {:.1}×{:.1}×{:.1} mm",
        out.display(),
        images.len(),
        dims[0],
        dims[1],
        dims[2],
        res[0],
        res[1],
        res[2]
    );
    Ok(())
}

/// The largest series (by instance count) among the image files in `dir`.
fn read_series(dir: &Path) -> Result<Vec<Image>, String> {
    let mut by_series: std::collections::HashMap<String, Vec<Image>> = Default::default();
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Ok(obj) = OpenFileOptions::new()
            .read_until(Tag(0x7FE0, 0x0010))
            .open_file(&path)
        else {
            continue;
        };
        let header: InMemDicomObject = obj.into_inner();
        let Ok(ipp) = floats(&header, Tag(0x0020, 0x0032), 3) else {
            continue;
        };
        if floats(&header, Tag(0x0020, 0x0037), 6).is_err() {
            continue;
        }
        by_series
            .entry(text(&header, Tag(0x0020, 0x000E)))
            .or_default()
            .push(Image {
                sop_class: text(&header, Tag(0x0008, 0x0016)),
                sop_uid: text(&header, Tag(0x0008, 0x0018)),
                ipp: [ipp[0], ipp[1], ipp[2]],
                header,
            });
    }
    by_series
        .into_values()
        .max_by_key(|v| v.len())
        .filter(|v| v.len() >= 2)
        .ok_or_else(|| format!("no image series with ≥ 2 slices in {}", dir.display()))
}

fn code(value: &str, meaning: &str) -> InMemDicomObject {
    let mut c = InMemDicomObject::new_empty();
    put(&mut c, Tag(0x0008, 0x0100), VR::SH, value);
    put(&mut c, Tag(0x0008, 0x0102), VR::SH, "DCM");
    put(&mut c, Tag(0x0008, 0x0104), VR::LO, meaning);
    c
}

fn put(obj: &mut InMemDicomObject, tag: Tag, vr: VR, v: &str) {
    obj.put(DataElement::new(tag, vr, PrimitiveValue::from(v)));
}

fn put_seq(obj: &mut InMemDicomObject, tag: Tag, items: Vec<InMemDicomObject>) {
    obj.put(DataElement::new(
        tag,
        VR::SQ,
        DicomValue::Sequence(DataSetSequence::from(items)),
    ));
}

fn text(obj: &InMemDicomObject, tag: Tag) -> String {
    obj.element(tag)
        .ok()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim().trim_end_matches('\0').to_owned())
        .unwrap_or_default()
}

fn floats(obj: &InMemDicomObject, tag: Tag, n: usize) -> Result<Vec<f32>, String> {
    let v: Vec<f32> = text(obj, tag)
        .split('\\')
        .filter_map(|s| s.trim().parse().ok())
        .collect();
    if v.len() < n {
        return Err(format!("{tag}: expected {n} values"));
    }
    Ok(v)
}

fn num(obj: &InMemDicomObject, tag: Tag) -> Result<u32, String> {
    obj.element(tag)
        .ok()
        .and_then(|e| e.to_int::<u32>().ok())
        .ok_or_else(|| format!("{tag} missing"))
}

/// DS values, backslash-separated, each within 16 characters.
fn ds(v: &[f32]) -> String {
    v.iter()
        .map(|x| {
            let s = format!("{x:.6}");
            let s = s.trim_end_matches('0').trim_end_matches('.');
            let s = if s == "-0" { "0" } else { s };
            s.chars().take(16).collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\\")
}

/// A `2.25.` UID from a random UUID.
fn new_uid() -> String {
    format!("2.25.{}", uuid::Uuid::new_v4().as_u128())
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
