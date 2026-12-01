//! MetaImage (`.mha` / `.mhd`) reader (plan-79).
//!
//! A text header of `Key = Value` lines, ending at `ElementDataFile`, followed
//! by the voxels: inline (`ElementDataFile = LOCAL`, the usual `.mha`) or in a
//! separate file (`.mhd` + `.raw` / `.zraw`). MetaImage physical space is LPS,
//! the same as DICOM patient space, so no axis flips are needed.
//!
//! A label map on the same grid becomes one voxel-mask structure per label
//! ([`label_structures`]).
//!
//! Pure: no dicom-rs, no UI. The app turns the result into an MPR tab
//! (`app/metaimage_worker.rs`).

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use ndarray::{Array3, Axis};
use rayon::prelude::*;

use super::structures::fallback_color;
use super::{ImageVolume, SegMask, Structure3D, StructureGeometry, StructureSource};

/// A header larger than this is not a MetaImage header.
const MAX_HEADER_BYTES: u64 = 1 << 20;
/// Direction cosines farther than this from orthonormal are rejected.
const ORTHO_TOL: f64 = 1e-4;
/// Bytes decoded between two cancellation checks.
const CANCEL_CHUNK: usize = 8 << 20;

/// Voxel types of `ElementType`. Sizes follow MetaIO's `MET_ValueTypeSize`:
/// `MET_LONG` / `MET_ULONG` are 4 bytes, `MET_LONG_LONG` 8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElementType {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
}

impl ElementType {
    fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_uppercase().as_str() {
            "MET_CHAR" => Self::I8,
            "MET_UCHAR" => Self::U8,
            "MET_SHORT" => Self::I16,
            "MET_USHORT" => Self::U16,
            "MET_INT" | "MET_LONG" => Self::I32,
            "MET_UINT" | "MET_ULONG" => Self::U32,
            "MET_LONG_LONG" => Self::I64,
            "MET_ULONG_LONG" => Self::U64,
            "MET_FLOAT" => Self::F32,
            "MET_DOUBLE" => Self::F64,
            _ => return None,
        })
    }

    pub fn size(self) -> usize {
        match self {
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::I64 | Self::U64 | Self::F64 => 8,
        }
    }

    pub fn is_signed(self) -> bool {
        !matches!(self, Self::U8 | Self::U16 | Self::U32 | Self::U64)
    }

    /// The `ElementType` spelling, for display.
    pub fn name(self) -> &'static str {
        match self {
            Self::I8 => "MET_CHAR",
            Self::U8 => "MET_UCHAR",
            Self::I16 => "MET_SHORT",
            Self::U16 => "MET_USHORT",
            Self::I32 => "MET_INT",
            Self::U32 => "MET_UINT",
            Self::I64 => "MET_LONG_LONG",
            Self::U64 => "MET_ULONG_LONG",
            Self::F32 => "MET_FLOAT",
            Self::F64 => "MET_DOUBLE",
        }
    }

    /// Decode one little- or big-endian value.
    fn decode(self, b: &[u8], msb: bool) -> f32 {
        macro_rules! num {
            ($t:ty, $n:literal) => {{
                let a: [u8; $n] = b[..$n].try_into().expect("chunk has the element size");
                (if msb {
                    <$t>::from_be_bytes(a)
                } else {
                    <$t>::from_le_bytes(a)
                }) as f32
            }};
        }
        match self {
            Self::I8 => b[0] as i8 as f32,
            Self::U8 => b[0] as f32,
            Self::I16 => num!(i16, 2),
            Self::U16 => num!(u16, 2),
            Self::I32 => num!(i32, 4),
            Self::U32 => num!(u32, 4),
            Self::I64 => num!(i64, 8),
            Self::U64 => num!(u64, 8),
            Self::F32 => num!(f32, 4),
            Self::F64 => num!(f64, 8),
        }
    }
}

/// Where the voxel bytes are.
#[derive(Clone, Debug, PartialEq)]
pub enum DataLocation {
    /// In the header file, starting at this byte offset (`ElementDataFile = LOCAL`).
    Inline { offset: u64 },
    /// In a separate file. `header_size`: bytes to skip; `-1` means the data
    /// are the last bytes of the file.
    External { path: PathBuf, header_size: i64 },
}

/// A parsed MetaImage header, with the geometry already normalised to a
/// right-handed slice stack (see [`read_header`]).
#[derive(Clone, Debug)]
pub struct MetaImageHeader {
    /// `nx, ny, nz` (x fastest in the data).
    pub dims: [usize; 3],
    /// `dx, dy, dz` in mm.
    pub spacing: [f64; 3],
    /// Patient position (LPS mm) of voxel `(0, 0, 0)`, after any z reversal.
    pub offset: [f64; 3],
    /// Unit direction of the x, y and z index axes. Always right-handed:
    /// `z = x × y`.
    pub direction: [[f64; 3]; 3],
    pub element: ElementType,
    pub msb: bool,
    pub compressed: bool,
    /// Byte count of the compressed stream, when the header gives it.
    pub compressed_size: Option<u64>,
    pub data: DataLocation,
    /// The file's slice axis pointed along `-(x × y)`: the slices are read in
    /// reverse so the volume is right-handed, and `offset` is the last slice's.
    pub z_reversed: bool,
    /// `Modality` (`MET_MOD_CT`, `MET_MOD_MR`, …) if given.
    pub modality_hint: Option<String>,
    /// Problems that did not stop the read, for the user.
    pub notices: Vec<String>,
}

impl MetaImageHeader {
    pub fn voxel_count(&self) -> usize {
        self.dims.iter().product()
    }

    /// Size of the uncompressed voxel data in bytes.
    pub fn data_bytes(&self) -> usize {
        self.voxel_count() * self.element.size()
    }

    /// `iop` as [`ImageVolume::iop`] wants it: x direction, then y direction.
    pub fn iop(&self) -> [f32; 6] {
        let [x, y, _] = self.direction;
        [
            x[0] as f32,
            x[1] as f32,
            x[2] as f32,
            y[0] as f32,
            y[1] as f32,
            y[2] as f32,
        ]
    }

    /// Whether the grid is aligned with the patient axes (each index axis
    /// parallel to one of L, P, S).
    pub fn is_axis_aligned(&self) -> bool {
        self.direction
            .iter()
            .all(|d| d.iter().filter(|c| c.abs() > 1.0 - ORTHO_TOL).count() == 1)
    }

    /// A one-line summary: dims, spacing, element type.
    pub fn summary(&self) -> String {
        let [nx, ny, nz] = self.dims;
        let [dx, dy, dz] = self.spacing;
        format!(
            "{nx}×{ny}×{nz}, {dx:.3}×{dy:.3}×{dz:.3} mm, {}{}",
            self.element.name(),
            if self.compressed { ", compressed" } else { "" }
        )
    }
}

#[derive(Debug)]
pub struct MetaImageError(pub String);

impl fmt::Display for MetaImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for MetaImageError {}

fn err<T>(msg: impl Into<String>) -> Result<T, MetaImageError> {
    Err(MetaImageError(msg.into()))
}

/// Whether `path` names a MetaImage header by its extension.
pub fn is_metaimage_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("mha") || e.eq_ignore_ascii_case("mhd"))
}

/// Read and validate the header of `path`, without touching the voxels.
pub fn read_header(path: &Path) -> Result<MetaImageHeader, MetaImageError> {
    let file = File::open(path).map_err(|e| MetaImageError(format!("cannot open: {e}")))?;
    // Bounded, so a large binary file without newlines is never read whole.
    let mut reader = BufReader::new(file).take(MAX_HEADER_BYTES);
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut consumed: u64 = 0;
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = reader
            .read_until(b'\n', &mut line)
            .map_err(|e| MetaImageError(format!("cannot read header: {e}")))?;
        if n == 0 {
            return err("no ElementDataFile line: not a MetaImage header");
        }
        consumed += n as u64;
        let text = String::from_utf8_lossy(&line);
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let Some((key, value)) = text.split_once('=') else {
            if fields.is_empty() {
                return err("not a MetaImage header (no `Key = Value` line)");
            }
            log::debug!("[MHA] skipping header line {text:?}");
            continue;
        };
        let key = key.trim().to_owned();
        let value = value.trim().to_owned();
        let last = key.eq_ignore_ascii_case("ElementDataFile");
        fields.push((key, value));
        if last {
            break;
        }
    }
    parse_fields(path, &fields, consumed)
}

fn parse_fields(
    path: &Path,
    fields: &[(String, String)],
    header_end: u64,
) -> Result<MetaImageHeader, MetaImageError> {
    let get = |names: &[&str]| -> Option<&str> {
        names.iter().find_map(|n| {
            fields
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(n))
                .map(|(_, v)| v.as_str())
        })
    };
    let floats = |s: &str| -> Option<Vec<f64>> {
        s.split_whitespace()
            .map(|t| t.parse::<f64>().ok())
            .collect()
    };
    let yes = |s: Option<&str>| {
        s.is_some_and(|v| {
            v.eq_ignore_ascii_case("true") || v == "1" || v.eq_ignore_ascii_case("yes")
        })
    };
    let mut notices = Vec::new();

    if let Some(t) = get(&["ObjectType"])
        && !t.eq_ignore_ascii_case("Image")
    {
        notices.push(format!("ObjectType is {t:?}, read as an image"));
    }
    let ndims: usize = match get(&["NDims"]).map(str::parse) {
        Some(Ok(n)) => n,
        Some(Err(_)) => return err("NDims is not a number"),
        None => return err("no NDims"),
    };
    match ndims {
        3 => {}
        2 => return err("a 2-D image (NDims = 2): no volume to show"),
        n => return err(format!("NDims = {n}: only 3-D volumes are supported")),
    }
    let channels = get(&["ElementNumberOfChannels"]).unwrap_or("1");
    if channels.trim() != "1" {
        return err(format!(
            "{channels} channels per voxel (a vector image, e.g. a deformation field): not supported"
        ));
    }
    let dims: Vec<usize> = get(&["DimSize"])
        .and_then(|s| s.split_whitespace().map(|t| t.parse().ok()).collect())
        .ok_or_else(|| MetaImageError("no or bad DimSize".into()))?;
    if dims.len() != 3 || dims.contains(&0) {
        return err(format!("DimSize {dims:?} is not three non-zero sizes"));
    }
    let dims = [dims[0], dims[1], dims[2]];
    let spacing = get(&["ElementSpacing", "ElementSize"])
        .and_then(floats)
        .ok_or_else(|| MetaImageError("no or bad ElementSpacing".into()))?;
    if spacing.len() != 3 || spacing.iter().any(|s| !s.is_finite() || *s <= 0.0) {
        return err(format!(
            "ElementSpacing {spacing:?} is not three positive values"
        ));
    }
    let spacing = [spacing[0], spacing[1], spacing[2]];
    let offset = match get(&["Offset", "Position", "Origin"]).map(floats) {
        Some(Some(v)) if v.len() == 3 && v.iter().all(|x| x.is_finite()) => [v[0], v[1], v[2]],
        Some(_) => {
            notices.push("Offset is not three numbers; using 0 0 0".into());
            [0.0; 3]
        }
        None => {
            notices.push("no Offset; using 0 0 0".into());
            [0.0; 3]
        }
    };
    // MetaIO stores the direction of index axis i in values[3i .. 3i+3]
    // (ITK `MetaImageIO` reads it into `SetDirection(i, …)`).
    let identity = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let direction = match get(&["TransformMatrix", "Rotation", "Orientation"]).map(floats) {
        Some(Some(v)) if v.len() == 9 && v.iter().all(|x| x.is_finite()) => {
            [[v[0], v[1], v[2]], [v[3], v[4], v[5]], [v[6], v[7], v[8]]]
        }
        Some(_) => {
            notices.push("TransformMatrix is not nine numbers; using identity".into());
            identity
        }
        None => identity,
    };
    let element = match get(&["ElementType"]) {
        Some(t) => ElementType::parse(t)
            .ok_or_else(|| MetaImageError(format!("unsupported ElementType {t}")))?,
        None => return err("no ElementType"),
    };
    let msb = yes(get(&["BinaryDataByteOrderMSB", "ElementByteOrderMSB"]));
    let compressed = yes(get(&["CompressedData"]));
    let compressed_size = get(&["CompressedDataSize"]).and_then(|s| s.parse().ok());
    let data_file = get(&["ElementDataFile"]).unwrap_or("LOCAL");
    let data = if data_file.eq_ignore_ascii_case("LOCAL") {
        DataLocation::Inline { offset: header_end }
    } else if data_file.eq_ignore_ascii_case("LIST")
        || data_file.contains(char::is_whitespace) && data_file.contains('%')
    {
        return err(format!(
            "ElementDataFile = {data_file}: per-slice data files are not supported"
        ));
    } else {
        let dir = path.parent().unwrap_or(Path::new("."));
        let header_size = match get(&["HeaderSize"]).map(str::parse::<i64>) {
            Some(Ok(n)) => n,
            Some(Err(_)) => {
                notices.push("HeaderSize is not a number; using 0".into());
                0
            }
            None => 0,
        };
        DataLocation::External {
            path: dir.join(data_file),
            header_size,
        }
    };
    let modality_hint = get(&["Modality"]).map(str::to_owned);

    let (direction, z_reversed) = normalise_direction(direction)?;
    let offset = if z_reversed {
        let k = (dims[2] - 1) as f64 * spacing[2];
        // `direction[2]` is already flipped: the last file slice lies at
        // `offset - k · new_z`.
        [
            offset[0] - k * direction[2][0],
            offset[1] - k * direction[2][1],
            offset[2] - k * direction[2][2],
        ]
    } else {
        offset
    };
    for n in &notices {
        log::warn!("[MHA] {}: {n}", path.display());
    }
    Ok(MetaImageHeader {
        dims,
        spacing,
        offset,
        direction,
        element,
        msb,
        compressed,
        compressed_size,
        data,
        z_reversed,
        modality_hint,
        notices,
    })
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Check the direction cosines are orthonormal, and make the stack
/// right-handed: `ImageVolume` has no separate slice direction (its normal is
/// `x × y`), so a left-handed file is read with its slices reversed.
fn normalise_direction(d: [[f64; 3]; 3]) -> Result<([[f64; 3]; 3], bool), MetaImageError> {
    for (i, a) in d.iter().enumerate() {
        if (dot(*a, *a) - 1.0).abs() > ORTHO_TOL * 10.0 {
            return err(format!("TransformMatrix axis {i} is not a unit vector"));
        }
        for b in &d[i + 1..] {
            if dot(*a, *b).abs() > ORTHO_TOL * 10.0 {
                return err("TransformMatrix is not orthogonal (sheared grid)");
            }
        }
    }
    let n = cross(d[0], d[1]);
    let s = dot(n, d[2]);
    if s > 0.0 {
        Ok((d, false))
    } else {
        Ok(([d[0], d[1], [-d[2][0], -d[2][1], -d[2][2]]], true))
    }
}

/// Read the voxels of `h` as `f32`, unscaled, in file order (x fastest), with
/// the slices reversed when `h.z_reversed`. Stops with an error once `cancel`
/// is set.
pub fn read_voxels(
    path: &Path,
    h: &MetaImageHeader,
    cancel: &AtomicBool,
) -> Result<Vec<f32>, MetaImageError> {
    let bytes = read_data_bytes(path, h, cancel)?;
    let size = h.element.size();
    let [nx, ny, nz] = h.dims;
    let slice_voxels = nx * ny;
    let slice_bytes = slice_voxels * size;
    let mut out = vec![0f32; h.voxel_count()];
    out.par_chunks_mut(slice_voxels)
        .enumerate()
        .for_each(|(k, dst)| {
            let src_k = if h.z_reversed { nz - 1 - k } else { k };
            let src = &bytes[src_k * slice_bytes..(src_k + 1) * slice_bytes];
            for (o, b) in dst.iter_mut().zip(src.chunks_exact(size)) {
                *o = h.element.decode(b, h.msb);
            }
        });
    if cancel.load(Ordering::Relaxed) {
        return err("cancelled");
    }
    Ok(out)
}

fn read_data_bytes(
    path: &Path,
    h: &MetaImageHeader,
    cancel: &AtomicBool,
) -> Result<Vec<u8>, MetaImageError> {
    let want = h.data_bytes();
    let io = |what: &str, e: std::io::Error| MetaImageError(format!("{what}: {e}"));
    let (mut file, start, data_path) = match &h.data {
        DataLocation::Inline { offset } => (
            File::open(path).map_err(|e| io("cannot open", e))?,
            *offset,
            path.to_path_buf(),
        ),
        DataLocation::External {
            path: p,
            header_size,
        } => {
            let f = File::open(p).map_err(|e| io(&format!("cannot open {}", p.display()), e))?;
            let len = f
                .metadata()
                .map_err(|e| io("cannot stat data file", e))?
                .len();
            let start = if *header_size >= 0 {
                *header_size as u64
            } else if h.compressed {
                0
            } else {
                len.checked_sub(want as u64).ok_or_else(|| {
                    MetaImageError(format!(
                        "data file holds {len} bytes, the image needs {want}"
                    ))
                })?
            };
            (f, start, p.clone())
        }
    };
    file.seek(SeekFrom::Start(start))
        .map_err(|e| io("cannot seek to the data", e))?;
    let mut buf = vec![0u8; want];
    let short = |got: usize| {
        MetaImageError(format!(
            "{} ends after {got} of {want} data bytes",
            data_path.display()
        ))
    };
    if h.compressed {
        let src: Box<dyn Read> = match h.compressed_size {
            Some(n) => Box::new(BufReader::new(file).take(n)),
            None => Box::new(BufReader::new(file)),
        };
        let mut z = flate2::read::ZlibDecoder::new(src);
        fill(&mut z, &mut buf, cancel).map_err(|e| match e {
            Fill::Short(got) => short(got),
            Fill::Io(e) => io("cannot decompress the data", e),
            Fill::Cancelled => MetaImageError("cancelled".into()),
        })?;
    } else {
        fill(&mut file, &mut buf, cancel).map_err(|e| match e {
            Fill::Short(got) => short(got),
            Fill::Io(e) => io("cannot read the data", e),
            Fill::Cancelled => MetaImageError("cancelled".into()),
        })?;
    }
    Ok(buf)
}

enum Fill {
    Short(usize),
    Io(std::io::Error),
    Cancelled,
}

/// Fill `buf` from `r` in chunks, checking `cancel` between them.
fn fill(r: &mut dyn Read, buf: &mut [u8], cancel: &AtomicBool) -> Result<(), Fill> {
    let mut done = 0;
    while done < buf.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err(Fill::Cancelled);
        }
        let end = (done + CANCEL_CHUNK).min(buf.len());
        match r.read(&mut buf[done..end]) {
            Ok(0) => return Err(Fill::Short(done)),
            Ok(n) => done += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(Fill::Io(e)),
        }
    }
    Ok(())
}

/// How to read a file's values: guessed, or as the user picked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModalityChoice {
    #[default]
    Auto,
    Ct,
    Mr,
}

impl ModalityChoice {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Ct, Self::Mr];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Ct => "CT",
            Self::Mr => "MR",
        }
    }

    /// The modality to show `voxels` as.
    pub fn resolve(self, h: &MetaImageHeader, voxels: &[f32]) -> &'static str {
        match self {
            Self::Auto => guess_modality(h, voxels),
            Self::Ct => "CT",
            Self::Mr => "MR",
        }
    }
}

/// What the values most likely are: `"CT"` or `"MR"`. The header's
/// `Modality` wins; otherwise CT when the data reach air (≤ −900) and stay
/// within the HU range a CT produces.
pub fn guess_modality(h: &MetaImageHeader, voxels: &[f32]) -> &'static str {
    if let Some(m) = &h.modality_hint {
        let m = m.to_ascii_uppercase();
        if m.contains("CT") {
            return "CT";
        }
        if m.contains("MR") {
            return "MR";
        }
    }
    let sample = sample_sorted(voxels, |_| true);
    let (Some(min), Some(p99)) = (sample.first(), percentile(&sample, 0.99)) else {
        return "MR";
    };
    if *min <= -900.0 && p99 <= 4000.0 {
        "CT"
    } else {
        "MR"
    }
}

/// Initial window `(centre, width)`: a soft-tissue window for CT, the 1st to
/// 99th percentile of the non-zero voxels otherwise.
pub fn initial_window(modality: &str, voxels: &[f32]) -> (f64, f64) {
    if modality == "CT" {
        return (40.0, 400.0);
    }
    let sample = sample_sorted(voxels, |v| v != 0.0);
    match (percentile(&sample, 0.01), percentile(&sample, 0.99)) {
        (Some(lo), Some(hi)) if hi > lo => {
            let (lo, hi) = (lo as f64, hi as f64);
            ((lo + hi) / 2.0, hi - lo)
        }
        (Some(v), _) => (v as f64, 1.0_f64.max(v.abs() as f64)),
        _ => (0.0, 1.0),
    }
}

/// At most ~1 M finite voxels passing `keep`, evenly strided, sorted.
fn sample_sorted(voxels: &[f32], keep: impl Fn(f32) -> bool) -> Vec<f32> {
    let step = (voxels.len() / 1_000_000).max(1);
    let mut s: Vec<f32> = voxels
        .iter()
        .step_by(step)
        .copied()
        .filter(|v| v.is_finite() && keep(*v))
        .collect();
    s.sort_unstable_by(f32::total_cmp);
    s
}

fn percentile(sorted: &[f32], p: f64) -> Option<f32> {
    if sorted.is_empty() {
        return None;
    }
    let i = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted.get(i).copied()
}

/// The voxels as the viewer's volume (`[nz, ny, nx]`, values as read).
pub fn to_image_volume(h: &MetaImageHeader, voxels: Vec<f32>, modality: &str) -> ImageVolume {
    let [nx, ny, nz] = h.dims;
    let data = Array3::from_shape_vec((nz, ny, nx), voxels).expect("voxel count matches DimSize");
    debug_assert_eq!(data.len_of(Axis(0)), nz);
    let [dx, dy, dz] = h.spacing;
    ImageVolume::uniform(
        data,
        (dz as f32, dy as f32, dx as f32),
        h.offset.map(|v| v as f32),
        Some(h.iop()),
        Some(modality.to_owned()),
    )
}

// ---------------------------------------------------------------------------
// Label maps (plan-79 Phase 2): an integer volume on the image's grid, one
// structure per non-zero value.
// ---------------------------------------------------------------------------

/// A label map holds at most this many distinct non-zero labels.
pub const MAX_LABELS: usize = 255;
/// Grids closer than this (mm, and direction cosines) are the same grid.
const GRID_TOL: f64 = 1e-3;
/// With more labels than this, they start hidden (the meshes build on demand).
const VISIBLE_LABELS: usize = 32;
/// Labels are compared as `f32`: integers above this are not exact.
pub const MAX_LABEL_VALUE: f32 = 16_777_216.0;

fn fmt_dims([nx, ny, nz]: [usize; 3]) -> String {
    format!("{nx}×{ny}×{nz}")
}

/// Whether label map `labels` lies on `image`'s grid (dims, spacing, origin
/// and direction equal within 1e-3); the reason otherwise. Resampling is not
/// supported (plan-79 §9 O7).
pub fn check_same_grid(image: &MetaImageHeader, labels: &MetaImageHeader) -> Result<(), String> {
    if image.dims != labels.dims {
        return Err(format!(
            "the label map is {} voxels, the image {}",
            fmt_dims(labels.dims),
            fmt_dims(image.dims)
        ));
    }
    if image
        .spacing
        .iter()
        .zip(&labels.spacing)
        .any(|(a, b)| (a - b).abs() > GRID_TOL)
    {
        let s = |v: [f64; 3]| format!("{:.3}×{:.3}×{:.3} mm", v[0], v[1], v[2]);
        return Err(format!(
            "the label map's spacing is {}, the image's {}",
            s(labels.spacing),
            s(image.spacing)
        ));
    }
    let shift = (0..3)
        .map(|i| (image.offset[i] - labels.offset[i]).powi(2))
        .sum::<f64>()
        .sqrt();
    if shift > GRID_TOL {
        return Err(format!(
            "the label map's origin is {shift:.3} mm from the image's"
        ));
    }
    let turned = image
        .direction
        .iter()
        .flatten()
        .zip(labels.direction.iter().flatten())
        .any(|(a, b)| (a - b).abs() > GRID_TOL);
    if turned {
        return Err("the label map's orientation differs from the image's".into());
    }
    Ok(())
}

/// A voxel value as a label: a non-negative integer.
fn as_label(v: f32) -> Result<u32, String> {
    if v.is_finite() && v >= 0.0 && v.fract() == 0.0 && v <= MAX_LABEL_VALUE {
        Ok(v as u32)
    } else {
        Err(format!(
            "not a label map: it holds the value {v} (labels are non-negative integers)"
        ))
    }
}

/// Inclusive voxel bounding box, `[x, y, z]` index axes.
#[derive(Clone, Copy)]
struct Bbox {
    min: [usize; 3],
    max: [usize; 3],
}

impl Bbox {
    fn at(p: [usize; 3]) -> Self {
        Self { min: p, max: p }
    }
    fn add(&mut self, p: [usize; 3]) {
        for (a, v) in p.into_iter().enumerate() {
            self.min[a] = self.min[a].min(v);
            self.max[a] = self.max[a].max(v);
        }
    }
    fn union(&mut self, o: &Self) {
        self.add(o.min);
        self.add(o.max);
    }
}

/// One structure per non-zero label of `labels` (the voxels of a label map
/// on grid `h`, as [`read_voxels`] returns them), in label order, named
/// `Label <n>`. Masks are cropped to each label's bounding box, patient-axis
/// aligned, with `origin_mm` in MPR-local mm (patient mm − `h.offset`, the
/// volume origin): the one place a label map changes frame.
///
/// An axis-aligned grid may still be flipped or permuted (direction
/// `diag(-1, -1, 1)` is common): the mask is re-indexed so increasing index
/// means increasing patient coordinate, as [`SegMask`] requires. Oblique
/// grids are refused (that needs resampling, plan-79 §9 O7).
pub fn label_structures(
    h: &MetaImageHeader,
    labels: &[f32],
    source: &StructureSource,
) -> Result<Vec<Structure3D>, String> {
    if !h.is_axis_aligned() {
        return Err("the grid is oblique; label maps are only shown on axis-aligned grids".into());
    }
    let [nx, ny, _] = h.dims;
    if labels.len() != h.voxel_count() {
        return Err(format!(
            "{} voxels read, the grid has {}",
            labels.len(),
            h.voxel_count()
        ));
    }
    let slice = nx * ny;
    let too_many = || format!("more than {MAX_LABELS} distinct labels: not a label map");

    // Bounding boxes, slice by slice.
    let per_slice = labels
        .par_chunks(slice)
        .enumerate()
        .map(|(k, s)| {
            let mut boxes: HashMap<u32, Bbox> = HashMap::new();
            for (n, &v) in s.iter().enumerate() {
                if v == 0.0 {
                    continue;
                }
                let p = [n % nx, n / nx, k];
                boxes
                    .entry(as_label(v)?)
                    .and_modify(|b| b.add(p))
                    .or_insert_with(|| Bbox::at(p));
                if boxes.len() > MAX_LABELS {
                    return Err(too_many());
                }
            }
            Ok(boxes)
        })
        .collect::<Result<Vec<_>, String>>()?;
    let mut boxes: BTreeMap<u32, Bbox> = BTreeMap::new();
    for m in per_slice {
        for (label, b) in m {
            boxes.entry(label).and_modify(|e| e.union(&b)).or_insert(b);
        }
    }
    if boxes.len() > MAX_LABELS {
        return Err(too_many());
    }
    if boxes.is_empty() {
        return Err("the label map has no non-zero voxels".into());
    }

    // Index axis a runs along patient axis `axis[a]`, in direction `pos[a]`.
    let mut axis = [0usize; 3];
    let mut pos = [true; 3];
    for a in 0..3 {
        let d = h.direction[a];
        axis[a] = (0..3)
            .max_by(|&p, &q| d[p].abs().total_cmp(&d[q].abs()))
            .expect("three components");
        pos[a] = d[axis[a]] > 0.0;
    }
    let visible = boxes.len() <= VISIBLE_LABELS;

    Ok(boxes
        .into_iter()
        .collect::<Vec<_>>()
        .into_par_iter()
        .enumerate()
        .map(|(n, (label, b))| {
            // Per patient axis p: extent, spacing and MPR-local min corner.
            let mut dims = [0usize; 3];
            let mut spacing = [0f32; 3];
            let mut origin = [0f32; 3];
            for a in 0..3 {
                let p = axis[a];
                let sp = h.spacing[a];
                dims[p] = b.max[a] - b.min[a] + 1;
                spacing[p] = sp as f32;
                origin[p] = if pos[a] {
                    (b.min[a] as f64 * sp) as f32
                } else {
                    (-(b.max[a] as f64) * sp) as f32
                };
            }
            let [px, py, pz] = dims;
            let mut occupancy = vec![false; px * py * pz];
            let value = label as f32;
            for k in b.min[2]..=b.max[2] {
                for j in b.min[1]..=b.max[1] {
                    let row = k * slice + j * nx;
                    for i in b.min[0]..=b.max[0] {
                        if labels[row + i] != value {
                            continue;
                        }
                        let idx = [i, j, k];
                        let mut q = [0usize; 3];
                        for a in 0..3 {
                            q[axis[a]] = if pos[a] {
                                idx[a] - b.min[a]
                            } else {
                                b.max[a] - idx[a]
                            };
                        }
                        occupancy[q[2] * py * px + q[1] * px + q[0]] = true;
                    }
                }
            }
            Structure3D {
                name: format!("Label {label}"),
                interpreted_type: String::new(),
                roi_number: None,
                color: fallback_color(n),
                visible,
                geometry: StructureGeometry::VoxelMask(SegMask {
                    origin_mm: origin,
                    spacing: (spacing[2], spacing[1], spacing[0]),
                    dims: (pz, py, px),
                    occupancy,
                }),
                source: source.clone(),
            }
        })
        .collect())
}

// ---------------------------------------------------------------------------
// Pixel encoding for DICOM conversion (plan-79 Phase 3)
// ---------------------------------------------------------------------------

/// How the voxel values go into 16-bit stored pixels:
/// `value = stored · slope + intercept`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PixelEncoding {
    /// Pixel Representation 1 (two's complement) or 0.
    pub signed: bool,
    pub slope: f64,
    pub intercept: f64,
    /// The values did not fit 16-bit integers: they are quantised, to steps
    /// of `slope`.
    pub lossy: bool,
}

impl PixelEncoding {
    /// The encoding for `voxels`: as they are when every value is an integer
    /// within `i16` or `u16`, else quantised to `i16` over the data range.
    /// Non-finite values count as 0.
    pub fn for_values(voxels: &[f32]) -> Self {
        let (min, max, integral) = voxels
            .par_iter()
            .fold(
                || (f64::INFINITY, f64::NEG_INFINITY, true),
                |(lo, hi, int), &v| {
                    let v = if v.is_finite() { v as f64 } else { 0.0 };
                    (lo.min(v), hi.max(v), int && v.fract() == 0.0)
                },
            )
            .reduce(
                || (f64::INFINITY, f64::NEG_INFINITY, true),
                |a, b| (a.0.min(b.0), a.1.max(b.1), a.2 && b.2),
            );
        let (min, max) = if min <= max { (min, max) } else { (0.0, 0.0) };
        let exact = |signed| Self {
            signed,
            slope: 1.0,
            intercept: 0.0,
            lossy: false,
        };
        if integral && min >= i16::MIN as f64 && max <= i16::MAX as f64 {
            exact(true)
        } else if integral && min >= 0.0 && max <= u16::MAX as f64 {
            exact(false)
        } else {
            let slope = if max > min {
                (max - min) / u16::MAX as f64
            } else {
                1.0
            };
            Self {
                signed: true,
                slope,
                intercept: min - i16::MIN as f64 * slope,
                lossy: true,
            }
        }
    }

    /// The stored 16-bit pattern of `v`.
    pub fn stored(&self, v: f32) -> u16 {
        let v = if v.is_finite() { v as f64 } else { 0.0 };
        let s = ((v - self.intercept) / self.slope).round();
        if self.signed {
            s.clamp(i16::MIN as f64, i16::MAX as f64) as i16 as u16
        } else {
            s.clamp(0.0, u16::MAX as f64) as u16
        }
    }

    /// The value stored pattern `s` stands for.
    pub fn value(&self, s: u16) -> f64 {
        let s = if self.signed {
            s as i16 as f64
        } else {
            s as f64
        };
        s * self.slope + self.intercept
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("dcmb-mha-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    static NO: AtomicBool = AtomicBool::new(false);

    fn header(extra: &str, dims: [usize; 3], element: &str, data_file: &str) -> String {
        format!(
            "ObjectType = Image\nNDims = 3\nBinaryData = True\n{extra}DimSize = {} {} {}\n\
             ElementSpacing = 0.5 0.75 2\nElementType = {element}\nElementDataFile = {data_file}\n",
            dims[0], dims[1], dims[2]
        )
    }

    /// A ramp `v = x + 10·y + 100·z` in `element`'s encoding.
    fn ramp(dims: [usize; 3], enc: impl Fn(f64) -> Vec<u8>) -> (Vec<u8>, Vec<f32>) {
        let mut bytes = Vec::new();
        let mut values = Vec::new();
        for z in 0..dims[2] {
            for y in 0..dims[1] {
                for x in 0..dims[0] {
                    let v = (x + 10 * y + 100 * z) as f64;
                    bytes.extend(enc(v));
                    values.push(v as f32);
                }
            }
        }
        (bytes, values)
    }

    fn write_mha(dir: &Dir, name: &str, header: &str, data: &[u8]) -> PathBuf {
        let p = dir.path(name);
        let mut f = File::create(&p).unwrap();
        f.write_all(header.as_bytes()).unwrap();
        f.write_all(data).unwrap();
        p
    }

    fn load(p: &Path) -> (MetaImageHeader, Vec<f32>) {
        let h = read_header(p).unwrap();
        let v = read_voxels(p, &h, &NO).unwrap();
        (h, v)
    }

    #[test]
    fn every_element_type_and_byte_order_round_trips() {
        let dir = Dir::new();
        let dims = [3, 2, 2];
        type Enc = fn(f64, bool) -> Vec<u8>;
        let cases: [(&str, Enc); 12] = [
            ("MET_CHAR", |v, _| vec![(v as i64 - 120) as i8 as u8]),
            ("MET_UCHAR", |v, _| vec![v as u8]),
            ("MET_SHORT", |v, m| {
                let x = v as i16 - 500;
                if m {
                    x.to_be_bytes().to_vec()
                } else {
                    x.to_le_bytes().to_vec()
                }
            }),
            ("MET_USHORT", |v, m| {
                let x = v as u16;
                if m {
                    x.to_be_bytes().to_vec()
                } else {
                    x.to_le_bytes().to_vec()
                }
            }),
            ("MET_INT", |v, m| {
                let x = v as i32 - 70000;
                if m {
                    x.to_be_bytes().to_vec()
                } else {
                    x.to_le_bytes().to_vec()
                }
            }),
            ("MET_LONG", |v, m| {
                let x = v as i32 - 70000;
                if m {
                    x.to_be_bytes().to_vec()
                } else {
                    x.to_le_bytes().to_vec()
                }
            }),
            ("MET_UINT", |v, m| {
                let x = v as u32;
                if m {
                    x.to_be_bytes().to_vec()
                } else {
                    x.to_le_bytes().to_vec()
                }
            }),
            ("MET_ULONG", |v, m| {
                let x = v as u32;
                if m {
                    x.to_be_bytes().to_vec()
                } else {
                    x.to_le_bytes().to_vec()
                }
            }),
            ("MET_LONG_LONG", |v, m| {
                let x = v as i64 - 70000;
                if m {
                    x.to_be_bytes().to_vec()
                } else {
                    x.to_le_bytes().to_vec()
                }
            }),
            ("MET_ULONG_LONG", |v, m| {
                let x = v as u64;
                if m {
                    x.to_be_bytes().to_vec()
                } else {
                    x.to_le_bytes().to_vec()
                }
            }),
            ("MET_FLOAT", |v, m| {
                let x = v as f32 - 0.5;
                if m {
                    x.to_be_bytes().to_vec()
                } else {
                    x.to_le_bytes().to_vec()
                }
            }),
            ("MET_DOUBLE", |v, m| {
                let x = v - 0.25;
                if m {
                    x.to_be_bytes().to_vec()
                } else {
                    x.to_le_bytes().to_vec()
                }
            }),
        ];
        let shift = |name: &str| match name {
            "MET_CHAR" => -120.0,
            "MET_SHORT" => -500.0,
            "MET_INT" | "MET_LONG" | "MET_LONG_LONG" => -70000.0,
            "MET_FLOAT" => -0.5,
            "MET_DOUBLE" => -0.25,
            _ => 0.0,
        };
        for (name, enc) in cases {
            for msb in [false, true] {
                let (bytes, values) = ramp(dims, |v| enc(v, msb));
                let extra = format!(
                    "BinaryDataByteOrderMSB = {}\n",
                    if msb { "True" } else { "False" }
                );
                let p = write_mha(
                    &dir,
                    &format!("{name}-{msb}.mha"),
                    &header(&extra, dims, name, "LOCAL"),
                    &bytes,
                );
                let (h, got) = load(&p);
                assert_eq!(h.element, ElementType::parse(name).unwrap());
                let want: Vec<f32> = values.iter().map(|v| v + shift(name) as f32).collect();
                assert_eq!(got, want, "{name} msb={msb}");
            }
        }
    }

    #[test]
    fn external_raw_with_header_sizes() {
        let dir = Dir::new();
        let dims = [4, 3, 2];
        let (bytes, values) = ramp(dims, |v| (v as i16).to_le_bytes().to_vec());

        std::fs::write(dir.path("plain.raw"), &bytes).unwrap();
        let p = write_mha(
            &dir,
            "plain.mhd",
            &header("", dims, "MET_SHORT", "plain.raw"),
            &[],
        );
        assert_eq!(load(&p).1, values);

        let mut skipped = vec![0xAAu8; 16];
        skipped.extend(&bytes);
        std::fs::write(dir.path("skip.raw"), &skipped).unwrap();
        let p = write_mha(
            &dir,
            "skip.mhd",
            &header("HeaderSize = 16\n", dims, "MET_SHORT", "skip.raw"),
            &[],
        );
        assert_eq!(load(&p).1, values);

        std::fs::write(dir.path("tail.raw"), &skipped).unwrap();
        let p = write_mha(
            &dir,
            "tail.mhd",
            &header("HeaderSize = -1\n", dims, "MET_SHORT", "tail.raw"),
            &[],
        );
        assert_eq!(load(&p).1, values);
    }

    fn zlib(bytes: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(bytes).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn compressed_inline_and_external() {
        let dir = Dir::new();
        let dims = [5, 4, 3];
        let (bytes, values) = ramp(dims, |v| (v as f32).to_le_bytes().to_vec());
        let z = zlib(&bytes);

        let extra = format!("CompressedData = True\nCompressedDataSize = {}\n", z.len());
        let p = write_mha(
            &dir,
            "c.mha",
            &header(&extra, dims, "MET_FLOAT", "LOCAL"),
            &z,
        );
        assert_eq!(load(&p).1, values);

        std::fs::write(dir.path("c.zraw"), &z).unwrap();
        let p = write_mha(
            &dir,
            "c.mhd",
            &header("CompressedData = True\n", dims, "MET_FLOAT", "c.zraw"),
            &[],
        );
        assert_eq!(load(&p).1, values);
    }

    #[test]
    fn aliases_and_crlf_are_accepted() {
        let dir = Dir::new();
        let text = "ObjectType = Image\r\nNDims = 3\r\nDimSize = 2 2 2\r\nElementSize = 1 1 3\r\n\
                    Position = 1 2 3\r\nRotation = 1 0 0 0 1 0 0 0 1\r\nElementType = MET_UCHAR\r\n\
                    ElementDataFile = LOCAL\r\n";
        let p = write_mha(&dir, "a.mha", text, &[7u8; 8]);
        let (h, v) = load(&p);
        assert_eq!(h.spacing, [1.0, 1.0, 3.0]);
        assert_eq!(h.offset, [1.0, 2.0, 3.0]);
        assert_eq!(v, vec![7.0; 8]);
        assert!(h.notices.is_empty());
    }

    /// Patient position of voxel (x, y, z) through the built volume.
    fn patient(vol: &ImageVolume, x: f32, y: f32, z: f32) -> [f32; 3] {
        vol.voxel_to_patient([x, y, z])
    }

    fn close(a: [f32; 3], b: [f64; 3]) -> bool {
        a.iter().zip(b).all(|(a, b)| (*a as f64 - b).abs() < 1e-3)
    }

    #[test]
    fn oblique_direction_maps_corners() {
        let dir = Dir::new();
        let dims = [2, 3, 4];
        let (c, s) = (30f64.to_radians().cos(), 30f64.to_radians().sin());
        // x axis rotated about S by 30°, y likewise, z = S.
        let m = [c, s, 0.0, -s, c, 0.0, 0.0, 0.0, 1.0];
        let extra = format!(
            "Offset = 10 20 30\nTransformMatrix = {}\n",
            m.iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join(" ")
        );
        let (bytes, _) = ramp(dims, |v| vec![v as u8]);
        let p = write_mha(
            &dir,
            "o.mha",
            &header(&extra, dims, "MET_UCHAR", "LOCAL"),
            &bytes,
        );
        let (h, v) = load(&p);
        assert!(!h.z_reversed);
        assert!(!h.is_axis_aligned());
        let vol = to_image_volume(&h, v, "MR");
        assert_eq!(vol.data.shape(), &[4, 3, 2]);
        // Voxel (1, 2, 3): 10,20,30 + 1·0.5·x̂ + 2·0.75·ŷ + 3·2·ẑ.
        let want = [
            10.0 + 0.5 * c - 1.5 * s,
            20.0 + 0.5 * s + 1.5 * c,
            30.0 + 6.0,
        ];
        assert!(
            close(patient(&vol, 1.0, 2.0, 3.0), want),
            "{:?} vs {want:?}",
            patient(&vol, 1.0, 2.0, 3.0)
        );
        assert!(close(patient(&vol, 0.0, 0.0, 0.0), [10.0, 20.0, 30.0]));
    }

    #[test]
    fn left_handed_stack_is_reversed() {
        let dir = Dir::new();
        let dims = [2, 2, 3];
        let extra = "Offset = 0 0 100\nTransformMatrix = 1 0 0 0 1 0 0 0 -1\n";
        let (bytes, values) = ramp(dims, |v| (v as i16).to_le_bytes().to_vec());
        let p = write_mha(
            &dir,
            "l.mha",
            &header(extra, dims, "MET_SHORT", "LOCAL"),
            &bytes,
        );
        let (h, v) = load(&p);
        assert!(h.z_reversed);
        assert_eq!(h.direction[2], [0.0, 0.0, 1.0]);
        // File slice 2 (z = 100 - 4) is now slice 0.
        assert_eq!(h.offset, [0.0, 0.0, 96.0]);
        assert_eq!(&v[..4], &values[8..12]);
        assert_eq!(&v[8..12], &values[..4]);
        let vol = to_image_volume(&h, v, "CT");
        // The file's first voxel keeps its patient position.
        assert!(close(patient(&vol, 0.0, 0.0, 2.0), [0.0, 0.0, 100.0]));
    }

    #[test]
    fn bad_files_are_errors() {
        let dir = Dir::new();
        let cases = [
            (
                "trunc.mha",
                header("", [4, 4, 4], "MET_SHORT", "LOCAL"),
                vec![0u8; 10],
                "ends after",
            ),
            (
                "4d.mha",
                "NDims = 4\nDimSize = 2 2 2 2\nElementType = MET_UCHAR\nElementDataFile = LOCAL\n"
                    .into(),
                vec![],
                "NDims = 4",
            ),
            (
                "2d.mha",
                "NDims = 2\nDimSize = 2 2\nElementType = MET_UCHAR\nElementDataFile = LOCAL\n"
                    .into(),
                vec![],
                "2-D",
            ),
            (
                "vec.mha",
                header(
                    "ElementNumberOfChannels = 3\n",
                    [2, 2, 2],
                    "MET_FLOAT",
                    "LOCAL",
                ),
                vec![],
                "channels",
            ),
            (
                "shear.mha",
                header(
                    "TransformMatrix = 1 0 0 0.5 1 0 0 0 1\n",
                    [2, 2, 2],
                    "MET_UCHAR",
                    "LOCAL",
                ),
                vec![0; 8],
                "not orthogonal",
            ),
            (
                "type.mha",
                header("", [2, 2, 2], "MET_STRING", "LOCAL"),
                vec![],
                "ElementType",
            ),
            (
                "list.mha",
                header("", [2, 2, 2], "MET_UCHAR", "LIST"),
                vec![],
                "per-slice",
            ),
            (
                "dicom.mha",
                "DICM binary junk without keys".into(),
                vec![],
                "MetaImage",
            ),
        ];
        for (name, text, data, needle) in cases {
            let p = write_mha(&dir, name, &text, &data);
            let e = read_header(&p).and_then(|h| read_voxels(&p, &h, &NO).map(|_| ()));
            let msg = e.expect_err(name).0;
            assert!(msg.contains(needle), "{name}: {msg}");
        }
    }

    #[test]
    fn missing_offset_is_a_notice() {
        let dir = Dir::new();
        let text = "NDims = 3\nDimSize = 1 1 1\nElementSpacing = 1 1 1\nElementType = MET_UCHAR\nElementDataFile = LOCAL\n";
        let p = write_mha(&dir, "n.mha", text, &[0]);
        let h = read_header(&p).unwrap();
        assert_eq!(h.offset, [0.0; 3]);
        assert_eq!(h.notices.len(), 1);
    }

    #[test]
    fn cancel_stops_the_read() {
        let dir = Dir::new();
        let dims = [4, 4, 4];
        let p = write_mha(
            &dir,
            "x.mha",
            &header("", dims, "MET_UCHAR", "LOCAL"),
            &[0u8; 64],
        );
        let h = read_header(&p).unwrap();
        assert!(read_voxels(&p, &h, &AtomicBool::new(true)).is_err());
    }

    #[test]
    fn modality_guess_and_window() {
        let dir = Dir::new();
        let p = write_mha(
            &dir,
            "g.mha",
            &header("", [1, 1, 1], "MET_UCHAR", "LOCAL"),
            &[0],
        );
        let mut h = read_header(&p).unwrap();
        let ct: Vec<f32> = (0..1000).map(|i| -1024.0 + i as f32 * 2.0).collect();
        assert_eq!(guess_modality(&h, &ct), "CT");
        let mr: Vec<f32> = (0..1000).map(|i| i as f32).collect();
        assert_eq!(guess_modality(&h, &mr), "MR");
        h.modality_hint = Some("MET_MOD_CT".into());
        assert_eq!(guess_modality(&h, &mr), "CT");
        assert_eq!(initial_window("CT", &ct), (40.0, 400.0));
        let (c, w) = initial_window("MR", &mr);
        assert!(
            (c - 500.0).abs() < 15.0 && (w - 980.0).abs() < 25.0,
            "{c} {w}"
        );
    }

    /// Opt-in check of the `TransformMatrix` element order against a file
    /// written by ITK: `MHA_TEST_FILE` names it, `MHA_TEST_IOP` holds the six
    /// expected IOP values (ITK `GetDirection()` columns 0 and 1), comma
    /// separated. No-op when unset.
    #[test]
    fn itk_written_file_orientation() {
        let (Ok(file), Ok(iop)) = (
            std::env::var("MHA_TEST_FILE"),
            std::env::var("MHA_TEST_IOP"),
        ) else {
            return;
        };
        let want: Vec<f32> = iop.split(',').map(|v| v.trim().parse().unwrap()).collect();
        let h = read_header(Path::new(&file)).unwrap();
        let got = h.iop();
        for (g, w) in got.iter().zip(&want) {
            assert!((g - w).abs() < 1e-4, "iop {got:?}, expected {want:?}");
        }
    }

    // ── Label maps ──────────────────────────────────────────────────────

    fn grid(dims: [usize; 3], direction: [[f64; 3]; 3]) -> MetaImageHeader {
        MetaImageHeader {
            dims,
            spacing: [0.5, 0.75, 2.0],
            offset: [10.0, 20.0, 30.0],
            direction,
            element: ElementType::U8,
            msb: false,
            compressed: false,
            compressed_size: None,
            data: DataLocation::Inline { offset: 0 },
            z_reversed: false,
            modality_hint: None,
            notices: Vec::new(),
        }
    }

    const IDENTITY: [[f64; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

    /// MPR-local positions (µm, sorted) of the voxels of `labels` equal to `value`.
    fn labelled(h: &MetaImageHeader, labels: &[f32], value: f32) -> Vec<[i64; 3]> {
        let [nx, ny, _] = h.dims;
        let mut out: Vec<[i64; 3]> = labels
            .iter()
            .enumerate()
            .filter(|(_, v)| **v == value)
            .map(|(n, _)| {
                let idx = [n % nx, (n / nx) % ny, n / (nx * ny)];
                let mut p = [0f64; 3];
                for (a, d) in h.direction.iter().enumerate() {
                    for (pc, dc) in p.iter_mut().zip(d) {
                        *pc += idx[a] as f64 * h.spacing[a] * dc;
                    }
                }
                p.map(|v| (v * 1000.0).round() as i64)
            })
            .collect();
        out.sort_unstable();
        out
    }

    /// MPR-local positions (µm, sorted) of a mask's occupied voxels.
    fn occupied(s: &Structure3D) -> Vec<[i64; 3]> {
        let m = s.seg_mask().expect("a voxel mask");
        let (nz, ny, nx) = m.dims;
        let (dz, dy, dx) = m.spacing;
        let mut out = Vec::new();
        for z in 0..nz {
            for y in 0..ny {
                for x in 0..nx {
                    if m.occupancy[z * ny * nx + y * nx + x] {
                        let p = [
                            m.origin_mm[0] + x as f32 * dx,
                            m.origin_mm[1] + y as f32 * dy,
                            m.origin_mm[2] + z as f32 * dz,
                        ];
                        out.push(p.map(|v| (v as f64 * 1000.0).round() as i64));
                    }
                }
            }
        }
        out.sort_unstable();
        out
    }

    /// A 4×3×2 label map: label 1 at two voxels, label 7 at one.
    fn sample_labels() -> Vec<f32> {
        let mut v = vec![0f32; 4 * 3 * 2];
        let at = |i: usize, j: usize, k: usize| k * 12 + j * 4 + i;
        v[at(1, 1, 0)] = 1.0;
        v[at(2, 2, 1)] = 1.0;
        v[at(3, 0, 1)] = 7.0;
        v
    }

    #[test]
    fn labels_become_cropped_masks() {
        let h = grid([4, 3, 2], IDENTITY);
        let v = sample_labels();
        let s = label_structures(&h, &v, &StructureSource::default()).unwrap();
        let names: Vec<_> = s.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Label 1", "Label 7"]);
        let m = s[0].seg_mask().unwrap();
        assert_eq!(m.dims, (2, 2, 2));
        assert_eq!(m.spacing, (2.0, 0.75, 0.5));
        assert_eq!(m.origin_mm, [0.5, 0.75, 0.0]);
        assert_eq!(m.occupancy.iter().filter(|o| **o).count(), 2);
        assert_eq!(occupied(&s[0]), labelled(&h, &v, 1.0));
        assert_eq!(occupied(&s[1]), labelled(&h, &v, 7.0));
        assert_eq!(s[1].seg_mask().unwrap().dims, (1, 1, 1));
        assert!(s.iter().all(|s| s.visible));
    }

    /// A flipped or permuted (but axis-aligned) grid: every mask voxel still
    /// sits where its label voxel is, and the mask runs along increasing
    /// patient coordinates.
    #[test]
    fn flipped_and_permuted_grids_keep_positions() {
        let flipped = [[-1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0]];
        let permuted = [[0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, -1.0]];
        for direction in [flipped, permuted] {
            let h = grid([4, 3, 2], direction);
            let v = sample_labels();
            let s = label_structures(&h, &v, &StructureSource::default()).unwrap();
            assert_eq!(occupied(&s[0]), labelled(&h, &v, 1.0), "{direction:?}");
            assert_eq!(occupied(&s[1]), labelled(&h, &v, 7.0), "{direction:?}");
            let m = s[0].seg_mask().unwrap();
            assert!(m.spacing.0 > 0.0 && m.spacing.1 > 0.0 && m.spacing.2 > 0.0);
        }
        // Permuted: index x runs along P, so the mask's x extent is the
        // label's y extent (2 voxels of 0.75 mm).
        let h = grid([4, 3, 2], permuted);
        let s = label_structures(&h, &sample_labels(), &StructureSource::default()).unwrap();
        let m = s[0].seg_mask().unwrap();
        assert_eq!(m.dims, (2, 2, 2));
        assert_eq!(m.spacing, (2.0, 0.5, 0.75));
    }

    #[test]
    fn label_map_errors() {
        let fails = |h: &MetaImageHeader, v: &[f32], needle: &str| match label_structures(
            h,
            v,
            &StructureSource::default(),
        ) {
            Ok(_) => panic!("{needle}: accepted"),
            Err(e) => assert!(e.contains(needle), "{e}"),
        };
        let h = grid([2, 2, 1], IDENTITY);
        fails(&h, &[0.0, 1.5, 0.0, 0.0], "not a label map");
        fails(&h, &[0.0, -1.0, 0.0, 0.0], "not a label map");
        fails(&h, &[0.0, f32::NAN, 0.0, 0.0], "not a label map");
        fails(&h, &[0.0; 4], "no non-zero");
        fails(&h, &[1.0; 3], "voxels read");

        let (c, s) = (30f64.to_radians().cos(), 30f64.to_radians().sin());
        let oblique = grid([2, 2, 1], [[c, s, 0.0], [-s, c, 0.0], [0.0, 0.0, 1.0]]);
        fails(&oblique, &[1.0; 4], "oblique");

        let many = grid([300, 1, 1], IDENTITY);
        let values: Vec<f32> = (1..=300).map(|v| v as f32).collect();
        fails(&many, &values, "distinct labels");
    }

    #[test]
    fn many_labels_start_hidden() {
        let h = grid([40, 1, 1], IDENTITY);
        let values: Vec<f32> = (1..=40).map(|v| v as f32).collect();
        let s = label_structures(&h, &values, &StructureSource::default()).unwrap();
        assert_eq!(s.len(), 40);
        assert!(s.iter().all(|s| !s.visible));
    }

    #[test]
    fn pixel_encoding_is_exact_when_it_can_be() {
        let e = PixelEncoding::for_values(&[-1024.0, 0.0, 3071.0]);
        assert_eq!(
            (e.signed, e.slope, e.intercept, e.lossy),
            (true, 1.0, 0.0, false)
        );
        assert_eq!(e.value(e.stored(-1024.0)), -1024.0);
        let e = PixelEncoding::for_values(&[0.0, 40000.0]);
        assert_eq!((e.signed, e.lossy), (false, false));
        assert_eq!(e.value(e.stored(40000.0)), 40000.0);
        // Integers out of both ranges, and fractions: quantised over the range.
        for values in [vec![-1.0, 70000.0], vec![0.0, 0.25, 1.0]] {
            let e = PixelEncoding::for_values(&values);
            assert!(e.lossy && e.signed);
            let (lo, hi) = (values[0] as f64, *values.last().unwrap() as f64);
            assert!((e.value(e.stored(lo as f32)) - lo).abs() <= e.slope / 2.0);
            assert!((e.value(e.stored(hi as f32)) - hi).abs() <= e.slope / 2.0);
            for v in &values {
                assert!((e.value(e.stored(*v)) - *v as f64).abs() <= e.slope / 2.0 + 1e-9);
            }
        }
        // A constant float volume, and NaN.
        let e = PixelEncoding::for_values(&[0.5, 0.5]);
        assert!((e.value(e.stored(0.5)) - 0.5).abs() < 1e-9);
        let e = PixelEncoding::for_values(&[f32::NAN, 7.0]);
        assert!(!e.lossy);
        assert_eq!(e.value(e.stored(f32::NAN)), 0.0);
    }

    #[test]
    fn same_grid_check() {
        let image = grid([4, 3, 2], IDENTITY);
        assert!(check_same_grid(&image, &image.clone()).is_ok());
        let mut l = image.clone();
        l.dims = [4, 3, 3];
        assert!(check_same_grid(&image, &l).unwrap_err().contains("4×3×3"));
        let mut l = image.clone();
        l.spacing[2] = 2.5;
        assert!(check_same_grid(&image, &l).unwrap_err().contains("spacing"));
        let mut l = image.clone();
        l.offset[0] += 0.5;
        assert!(check_same_grid(&image, &l).unwrap_err().contains("origin"));
        let mut l = image.clone();
        l.direction = [[-1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0]];
        assert!(
            check_same_grid(&image, &l)
                .unwrap_err()
                .contains("orientation")
        );
        // Within tolerance.
        let mut l = image.clone();
        l.offset[1] += 1e-4;
        assert!(check_same_grid(&image, &l).is_ok());
    }
}
