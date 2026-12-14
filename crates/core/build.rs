use std::fs;
use std::path::{Path, PathBuf};

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn main() {
    let vendor = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../vendor/vosk");
    let library = vendor.join("vosk-win64-0.3.45");
    println!("cargo:rerun-if-changed={}", vendor.display());
    println!("cargo:rustc-link-search={}", library.display());
    println!("cargo:rustc-link-lib=libvosk");

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let profile = out.ancestors().nth(3).unwrap();
    for entry in fs::read_dir(&library).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|ext| ext == "dll") {
            fs::copy(&path, profile.join(path.file_name().unwrap())).unwrap();
        }
    }
    let model = "vosk-model-small-en-us-0.15";
    copy_dir(&vendor.join(model), &profile.join(model));
}
