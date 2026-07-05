#[cfg(target_os = "windows")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use ico::{IconDir, IconDirEntry, IconImage, ResourceType};
    use std::env;
    use std::fs::File;
    use std::path::{Path, PathBuf};

    let png_icon = Path::new("icon").join("dicom_browser_logo.png");
    println!("cargo:rerun-if-changed={}", png_icon.display());

    let rgba = image::open(&png_icon)?.into_rgba8();
    let (width, height) = rgba.dimensions();
    let icon_image = IconImage::from_rgba_data(width, height, rgba.into_raw());

    let out_dir = PathBuf::from(env::var("OUT_DIR")?);
    let ico_path = out_dir.join("dicom_browser_logo.ico");

    let mut icon_dir = IconDir::new(ResourceType::Icon);
    icon_dir.add_entry(IconDirEntry::encode(&icon_image)?);

    let mut icon_file = File::create(&ico_path)?;
    icon_dir.write(&mut icon_file)?;

    winresource::WindowsResource::new()
        .set_icon(ico_path.to_string_lossy().as_ref())
        .set("FileDescription", "DICOM Browser")
        .set("ProductName", "DICOM Browser")
        .set("CompanyName", "RTSEC Tooling")
        .compile()?;

    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn main() {}
