// Cache compatibility follows actual detector source, not the GUI version.
use std::{fs, path::{Path, PathBuf}};
fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("detector source directory") {
        let path = entry.expect("detector source entry").path();
        if path.is_dir() { collect(&path, files); }
        else if path.extension().is_some_and(|v| v == "rs") { files.push(path); }
    }
}
fn main() {
    println!("cargo:rerun-if-changed=assets/flk.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/flk.ico");
        resource.set("ProductName", "Fake Lossless Killer");
        resource.set("FileDescription", "Fake Lossless Killer");
        resource.compile().expect("embed FLK Windows icon");
    }
    let mut files = vec![PathBuf::from("../Cargo.toml"), PathBuf::from("../Cargo.lock")];
    collect(Path::new("../src"), &mut files);
    files.sort();
    println!("cargo:rerun-if-changed=../src");
    let mut hash = 0xcbf29ce484222325u64;
    for path in files {
        println!("cargo:rerun-if-changed={}", path.display());
        for b in path.to_string_lossy().bytes().chain(fs::read(&path).expect("detector source")) {
            hash = (hash ^ u64::from(b)).wrapping_mul(0x100000001b3);
        }
    }
    println!("cargo:rustc-env=FLK_ENGINE_ID={hash:016x}");
}
