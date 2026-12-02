//! Writes `assets/unravel.ico` from the same code that draws the tray icon.
//!
//! Run after changing the mark, and commit the result. The file is committed
//! rather than generated during the build so that packaging the installer
//! needs nothing beyond the repository.
//!
//! `cargo run -p unravel --example write_icon`

#[path = "../src/mark.rs"]
mod mark;

fn main() -> std::io::Result<()> {
    // The sizes Windows actually asks for: the notification area and small
    // shortcuts at the bottom, the taskbar and Alt-Tab in the middle, and 256
    // for the large views in File Explorer.
    const SIZES: [u32; 6] = [16, 20, 24, 32, 48, 256];

    let ico = mark::ico::to_ico(&SIZES);
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../assets/unravel.ico");
    std::fs::create_dir_all(concat!(env!("CARGO_MANIFEST_DIR"), "/../assets"))?;
    std::fs::write(path, &ico)?;

    println!("wrote {} bytes to {path}", ico.len());
    Ok(())
}
