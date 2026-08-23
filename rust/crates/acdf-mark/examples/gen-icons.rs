//! Regenerates the committed icon assets from the drawn mark:
//!
//! ```text
//! cargo run -p acdf-mark --example gen-icons
//! ```
//!
//! `assets/icon.ico` is what the Start-menu shortcut and the AUMID toast icon
//! point at, and `assets/icon.png` is the same mark as a plain bitmap. The
//! executables read neither — their icon is embedded at build time — so this only
//! needs re-running when the mark itself changes.

use std::path::PathBuf;

use acdf_mark::{ico, rgba, Mark, ICO_SIZES};

const PNG_SIZE: u32 = 256;

fn main() {
    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../assets");
    std::fs::create_dir_all(&assets).expect("create assets directory");

    let ico_path = assets.join("icon.ico");
    let bytes = ico(ICO_SIZES, Mark::Normal);
    let size = bytes.len();
    std::fs::write(&ico_path, bytes).expect("write icon.ico");
    println!(
        "icon.ico  {ICO_SIZES:?} px, {size} bytes -> {}",
        ico_path.display()
    );

    let png_path = assets.join("icon.png");
    image::RgbaImage::from_raw(PNG_SIZE, PNG_SIZE, rgba(PNG_SIZE, Mark::Normal))
        .expect("mark buffer size")
        .save(&png_path)
        .expect("write icon.png");
    println!("icon.png  {PNG_SIZE} px -> {}", png_path.display());
}
