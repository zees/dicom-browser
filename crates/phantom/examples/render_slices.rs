//! Render a phantom and write its three central slices as PNGs.
//!
//! cargo run -p phantom --example render_slices -- [seed] [mm] [out_dir]

use std::time::Instant;

use phantom::{Anatomy, CtParams, CtRenderer, Grid, PhantomParams, Volume};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let seed: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let mm: f64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1.0);
    let out = std::path::PathBuf::from(args.get(3).map(String::as_str).unwrap_or("."));

    let params = PhantomParams::from_seed(seed);
    let anatomy = Anatomy::build(&params);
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
        if *n == 0 {
            continue;
        }
        let name = if l == 0 {
            "outside"
        } else {
            ct.structures[l - 1].key.as_str()
        };
        let mean = s / *n as f64;
        let sd = (s2 / *n as f64 - mean * mean).max(0.0).sqrt();
        println!("{name:>18}: {:>9} voxels  {mean:>7.1} ± {sd:>5.1} HU", n);
    }

    let (nx, ny, nz) = (grid.nx(), grid.ny(), grid.nz());
    // Axial through the AC-PC origin; coronal and sagittal through the middle.
    let k0 = grid.world_to_voxel(glam::DVec3::ZERO).z.round() as usize;
    write(&out.join("axial.png"), nx, ny, |i, j| {
        sample(&ct.hu, i, j, k0)
    });
    write(&out.join("coronal.png"), nx, nz, |i, k| {
        sample(&ct.hu, i, ny / 2, nz - 1 - k)
    });
    write(&out.join("sagittal.png"), ny, nz, |j, k| {
        sample(&ct.hu, nx / 2, j, nz - 1 - k)
    });
}

fn sample(v: &Volume<i16>, i: usize, j: usize, k: usize) -> u8 {
    // Brain window: 40 / 80.
    let hu = v.get(i, j, k) as f32;
    (((hu - 0.0) / 80.0).clamp(0.0, 1.0) * 255.0) as u8
}

fn write(path: &std::path::Path, w: usize, h: usize, f: impl Fn(usize, usize) -> u8) {
    let img = image::GrayImage::from_fn(w as u32, h as u32, |x, y| {
        image::Luma([f(x as usize, y as usize)])
    });
    img.save(path).expect("save png");
    println!("wrote {}", path.display());
}
