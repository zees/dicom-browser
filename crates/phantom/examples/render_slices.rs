//! Render a phantom and write overview images for tuning the anatomy:
//!
//! - `axial.png`, `coronal.png`, `sagittal.png`: the central slices, brain
//!   window.
//! - `axial_montage.png`: axial slices every 15 mm from +75 down to −180
//!   (left to right, top to bottom), in a compressed window that shows air,
//!   fat, soft tissue and bone at once.
//! - `neck_z*.png`, `neck_coronal_*.png`: the neck in a soft-tissue window
//!   (W 400, L 40), twice the size.
//! - `planes.png`: midsagittal, sagittal through the left eye, coronal through
//!   the eyes and coronal through the ear canals, same window.
//! - `surface.png`: skin (top row) and bone (bottom row), front, left side
//!   and from above, as shaded depth maps.
//!
//! cargo run --release -p phantom --example render_slices -- [seed] [mm] [out_dir]
//!
//! `PHANTOM_METS=<count>` adds that many random brain metastases (plan-60),
//! with the default diameters and placement seed.

use std::time::Instant;

use glam::DVec3;
use phantom::{Anatomy, CtParams, CtRenderer, Grid, PhantomParams, Volume};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let seed: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let mm: f64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let out = std::path::PathBuf::from(args.get(3).map(String::as_str).unwrap_or("."));

    let mut params = PhantomParams::from_seed(seed);
    if let Some(count) = std::env::var("PHANTOM_METS")
        .ok()
        .and_then(|s| s.parse().ok())
    {
        params.metastases.mode = phantom::anatomy::MetastasisMode::Random;
        params.metastases.random.count = count;
    }
    let t = Instant::now();
    let anatomy = Anatomy::build(&params);
    println!("anatomy built in {:.2} s", t.elapsed().as_secs_f64());
    for l in anatomy.lesions() {
        println!(
            "lesion at {:?}: {} mm, {:?}, oedema {} mm{}",
            l.center_mm,
            l.diameter_mm,
            l.region,
            l.edema_mm,
            if l.hemorrhagic { ", haemorrhagic" } else { "" }
        );
    }
    for w in anatomy.warnings() {
        println!("warning: {w}");
    }
    let grid = Grid::iso(&anatomy.bounds(), mm);
    println!(
        "seed {seed}: grid {:?} at {mm} mm = {:.1} M voxels",
        grid.dims,
        grid.len() as f64 / 1e6
    );
    let t = Instant::now();
    let ct = CtRenderer::new(CtParams::default())
        .render(&anatomy, &grid, None)
        .expect("render");
    println!("rendered in {:.2} s", t.elapsed().as_secs_f64());

    // Mean and spread of HU per structure.
    let mut acc = vec![(0.0f64, 0.0f64, 0usize); ct.structures.len() + 1];
    for (h, l) in ct.hu.data.iter().zip(&ct.labels.data) {
        let a = &mut acc[*l as usize];
        a.0 += *h as f64;
        a.1 += (*h as f64).powi(2);
        a.2 += 1;
    }
    for (l, (s, s2, n)) in acc.iter().enumerate() {
        let name = if l == 0 {
            "outside"
        } else {
            ct.structures[l - 1].key.as_str()
        };
        if *n == 0 {
            println!("{name:>18}: EMPTY");
            continue;
        }
        let mean = s / *n as f64;
        let sd = (s2 / *n as f64 - mean * mean).max(0.0).sqrt();
        println!("{name:>18}: {:>9} voxels  {mean:>7.1} ± {sd:>5.1} HU", n);
    }

    let (nx, ny, nz) = (grid.nx(), grid.ny(), grid.nz());
    let v = |p: DVec3| grid.world_to_voxel(p);
    let kk = |z: f64| v(DVec3::new(0.0, 0.0, z)).z.round() as isize;
    let jj = |y: f64| v(DVec3::new(0.0, y, 0.0)).y.round() as isize;
    let ii = |x: f64| v(DVec3::new(x, 0.0, 0.0)).x.round() as isize;

    // Axial through the AC-PC origin; coronal and sagittal through the middle.
    let k0 = kk(0.0).clamp(0, nz as isize - 1) as usize;
    let brain = |hu: i16| (((hu as f32) / 80.0).clamp(0.0, 1.0) * 255.0) as u8;
    let gray = |img: &Image| img.iter().map(|&h| brain(h)).collect::<Vec<_>>();
    let a = axial(&ct.hu, k0 as isize);
    save(&out.join("axial.png"), nx, ny, &gray(&a));
    let c = coronal(&ct.hu, ny as isize / 2);
    save(&out.join("coronal.png"), nx, nz, &gray(&c));
    let s = sagittal(&ct.hu, nx as isize / 2);
    save(&out.join("sagittal.png"), ny, nz, &gray(&s));

    let montage: Vec<(usize, usize, Image)> = (0..18)
        .map(|n| (nx, ny, axial(&ct.hu, kk(75.0 - 15.0 * n as f64))))
        .collect();
    tile(&out.join("axial_montage.png"), &montage, 6);

    let planes = vec![
        (ny, nz, sagittal(&ct.hu, ii(0.0))),
        (
            ny,
            nz,
            sagittal(&ct.hu, ii(params.interocular_mm as f64 / 2.0)),
        ),
        (nx, nz, coronal(&ct.hu, jj(-64.0))),
        (nx, nz, coronal(&ct.hu, jj(12.0))),
    ];
    tile(&out.join("planes.png"), &planes, 4);

    // Detail views, twice the size: every axial slice named in the
    // PHANTOM_Z environment variable (comma-separated mm), the midsagittal
    // and the coronal through the eyes.
    let zs = std::env::var("PHANTOM_Z").unwrap_or_else(|_| "-30,-45,-60,-75".into());
    for z in zs.split(',').filter_map(|z| z.trim().parse::<f64>().ok()) {
        let img = axial(&ct.hu, kk(z));
        save_big(&out.join(format!("detail_z{z}.png")), nx, ny, &img);
        save_big_with(&out.join(format!("brain_z{z}.png")), nx, ny, &img, brain);
    }
    let sag = sagittal(&ct.hu, ii(12.0));
    save_big_with(&out.join("brain_sagittal.png"), ny, nz, &sag, brain);
    let mid = sagittal(&ct.hu, ii(0.0));
    save_big_with(&out.join("brain_midsagittal.png"), ny, nz, &mid, brain);
    let cor = coronal(&ct.hu, jj(10.0));
    save_big_with(&out.join("brain_coronal.png"), nx, nz, &cor, brain);
    save_big(
        &out.join("detail_sagittal.png"),
        ny,
        nz,
        &sagittal(&ct.hu, ii(0.0)),
    );
    save_big(
        &out.join("detail_coronal_eyes.png"),
        nx,
        nz,
        &coronal(&ct.hu, jj(-60.0)),
    );

    let soft = |hu: i16| (((hu as f32 + 160.0) / 400.0).clamp(0.0, 1.0) * 255.0) as u8;
    for z in [-80.0, -100.0, -122.0, -140.0, -160.0, -180.0] {
        save_big_with(
            &out.join(format!("neck_z{z}.png")),
            nx,
            ny,
            &axial(&ct.hu, kk(z)),
            soft,
        );
    }
    for (name, y) in [("airway", -12.0), ("spine", 20.0)] {
        save_big_with(
            &out.join(format!("neck_coronal_{name}.png")),
            nx,
            nz,
            &coronal(&ct.hu, jj(y)),
            soft,
        );
    }
    save_big_with(
        &out.join("neck_sagittal.png"),
        ny,
        nz,
        &sagittal(&ct.hu, ii(0.0)),
        soft,
    );

    let skin = |l: u16, _: i16| l != 0;
    let bone = |_: u16, h: i16| h > 300;
    let views = vec![
        shade(&ct.labels.data, &ct.hu.data, &grid, View::Front, skin),
        shade(&ct.labels.data, &ct.hu.data, &grid, View::Left, skin),
        shade(&ct.labels.data, &ct.hu.data, &grid, View::Top, skin),
        shade(&ct.labels.data, &ct.hu.data, &grid, View::Front, bone),
        shade(&ct.labels.data, &ct.hu.data, &grid, View::Left, bone),
        shade(&ct.labels.data, &ct.hu.data, &grid, View::Top, bone),
    ];
    tile(&out.join("surface.png"), &views, 3);
    for (name, n) in [
        ("skin_front", 0),
        ("skin_left", 1),
        ("bone_front", 3),
        ("bone_left", 4),
    ] {
        tile(&out.join(format!("{name}.png")), &views[n..n + 1], 1);
    }
}

/// HU values of one image, row-major.
type Image = Vec<i16>;

/// Patient left on the image right, anterior up (radiological axial).
fn axial(v: &Volume<i16>, k: isize) -> Image {
    let (nx, ny, nz) = (v.grid.nx(), v.grid.ny(), v.grid.nz());
    let mut img = vec![-1024; nx * ny];
    if (0..nz as isize).contains(&k) {
        img.copy_from_slice(v.slice_z(k as usize));
    }
    img
}

/// Superior up, patient left on the image right.
fn coronal(v: &Volume<i16>, j: isize) -> Image {
    let (nx, ny, nz) = (v.grid.nx(), v.grid.ny(), v.grid.nz());
    (0..nz)
        .rev()
        .flat_map(|k| (0..nx).map(move |i| (i, k)))
        .map(|(i, k)| {
            if (0..ny as isize).contains(&j) {
                v.get(i, j as usize, k)
            } else {
                -1024
            }
        })
        .collect()
}

/// Superior up, anterior on the left.
fn sagittal(v: &Volume<i16>, i: isize) -> Image {
    let (nx, ny, nz) = (v.grid.nx(), v.grid.ny(), v.grid.nz());
    (0..nz)
        .rev()
        .flat_map(|k| (0..ny).map(move |j| (j, k)))
        .map(|(j, k)| {
            if (0..nx as isize).contains(&i) {
                v.get(i as usize, j, k)
            } else {
                -1024
            }
        })
        .collect()
}

/// A compressed window that separates air, fat, soft tissue and bone.
fn wide(hu: i16) -> u8 {
    let h = hu as f32;
    let g = if h < -150.0 {
        (h + 1024.0) / 874.0 * 50.0
    } else if h < 150.0 {
        50.0 + (h + 150.0) / 300.0 * 150.0
    } else {
        200.0 + ((h - 150.0) / 1800.0).min(1.0) * 55.0
    };
    g.clamp(0.0, 255.0) as u8
}

#[derive(Clone, Copy)]
enum View {
    Front,
    Left,
    Top,
}

/// Orthographic shaded render of the first voxel along each ray that passes
/// `hit`. Returns the image already as gray values in i16.
fn shade(
    labels: &[u16],
    hu: &[i16],
    g: &Grid,
    view: View,
    hit: impl Fn(u16, i16) -> bool,
) -> (usize, usize, Image) {
    let (nx, ny, nz) = (g.nx(), g.ny(), g.nz());
    // (width, height, depth) and the voxel for image (u, w) at depth d.
    let (w, h, d) = match view {
        View::Front => (nx, nz, ny),
        View::Left => (ny, nz, nx),
        View::Top => (nx, ny, nz),
    };
    let at = |u: usize, r: usize, t: usize| -> usize {
        match view {
            // Anterior view: patient right on the image left.
            View::Front => g.index(nx - 1 - u, t, nz - 1 - r),
            // From the patient's left (+x): anterior on the image left.
            View::Left => g.index(nx - 1 - t, u, nz - 1 - r),
            // From above: anterior up, patient right on the left.
            View::Top => g.index(nx - 1 - u, r, nz - 1 - t),
        }
    };
    let mut depth = vec![f32::NAN; w * h];
    for r in 0..h {
        for u in 0..w {
            for t in 0..d {
                let n = at(u, r, t);
                if hit(labels[n], hu[n]) {
                    depth[r * w + u] = t as f32;
                    break;
                }
            }
        }
    }
    // Box-blur the depth map so the integer voxel steps do not show as
    // contour rings.
    let raw = depth.clone();
    for r in 0..h {
        for u in 0..w {
            if raw[r * w + u].is_nan() {
                continue;
            }
            let (mut sum, mut n) = (0.0, 0.0);
            for dr in -2isize..=2 {
                for du in -2isize..=2 {
                    let (u2, r2) = (u as isize + du, r as isize + dr);
                    if u2 < 0 || r2 < 0 || u2 >= w as isize || r2 >= h as isize {
                        continue;
                    }
                    let v = raw[r2 as usize * w + u2 as usize];
                    if !v.is_nan() && (v - raw[r * w + u]).abs() < 4.0 {
                        sum += v;
                        n += 1.0;
                    }
                }
            }
            depth[r * w + u] = sum / n;
        }
    }
    let img = (0..h)
        .flat_map(|r| (0..w).map(move |u| (u, r)))
        .map(|(u, r)| {
            let z = depth[r * w + u];
            if z.is_nan() {
                return 0;
            }
            let dz = |du: isize, dr: isize| {
                let (u2, r2) = (u as isize + du, r as isize + dr);
                if u2 < 0 || r2 < 0 || u2 >= w as isize || r2 >= h as isize {
                    return z;
                }
                let v = depth[r2 as usize * w + u2 as usize];
                if v.is_nan() { z } else { v }
            };
            let gx = (dz(1, 0) - dz(-1, 0)) / 2.0;
            let gy = (dz(0, 1) - dz(0, -1)) / 2.0;
            let n = glam::Vec3::new(-gx, -gy, 1.0).normalize();
            let light = glam::Vec3::new(-0.4, -0.5, 1.0).normalize();
            let lambert = n.dot(light).max(0.0);
            let fog = 1.0 - 0.5 * z / d as f32;
            (40.0 + 215.0 * lambert * fog) as i16
        })
        .collect();
    (w, h, img)
}

fn save(path: &std::path::Path, w: usize, h: usize, px: &[u8]) {
    image::GrayImage::from_raw(w as u32, h as u32, px.to_vec())
        .expect("size")
        .save(path)
        .expect("save png");
    println!("wrote {}", path.display());
}

/// One HU image in the wide window, scaled up 2× (nearest neighbour).
fn save_big(path: &std::path::Path, w: usize, h: usize, img: &[i16]) {
    save_big_with(path, w, h, img, wide);
}

/// One HU image in `window`, scaled up 2× (nearest neighbour).
fn save_big_with(
    path: &std::path::Path,
    w: usize,
    h: usize,
    img: &[i16],
    window: impl Fn(i16) -> u8,
) {
    let px: Vec<u8> = (0..2 * h)
        .flat_map(|y| (0..2 * w).map(move |x| (x / 2, y / 2)))
        .map(|(x, y)| window(img[y * w + x]))
        .collect();
    save(path, 2 * w, 2 * h, &px);
}

/// Tiles of HU images (or already-gray surface renders) in rows of `cols`.
fn tile(path: &std::path::Path, tiles: &[(usize, usize, Image)], cols: usize) {
    let tw = tiles.iter().map(|t| t.0).max().unwrap_or(1);
    let th = tiles.iter().map(|t| t.1).max().unwrap_or(1);
    let rows = tiles.len().div_ceil(cols);
    let (w, h) = (tw * cols + cols - 1, th * rows + rows - 1);
    let mut px = vec![128u8; w * h];
    let surface = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
        n.starts_with("surface") || n.starts_with("skin") || n.starts_with("bone")
    });
    for (n, (iw, ih, img)) in tiles.iter().enumerate() {
        let (x0, y0) = ((n % cols) * (tw + 1), (n / cols) * (th + 1));
        for y in 0..*ih {
            for x in 0..*iw {
                let v = img[y * iw + x];
                px[(y0 + y) * w + x0 + x] = if surface {
                    v.clamp(0, 255) as u8
                } else {
                    wide(v)
                };
            }
        }
    }
    save(path, w, h, &px);
}
