use std::{env, fs, path::PathBuf};

/// Icon, manifest and version information of the exe. The version only stands in Cargo.toml.
fn main() {
    for file in ["app.rc", "app.manifest", "../app.ico"] {
        println!("cargo:rerun-if-changed={file}");
    }
    let var = |name: &str| env::var(name).unwrap();
    let numbers = ["MAJOR", "MINOR", "PATCH"].map(|part| var(&format!("CARGO_PKG_VERSION_{part}"))).join(",") + ",0";
    let resources = fs::read_to_string("app.rc")
        .unwrap()
        .replace("@FOLDER@", &var("CARGO_MANIFEST_DIR").replace('\\', "/"))
        .replace("@NUMBERS@", &numbers)
        .replace("@VERSION@", &var("CARGO_PKG_VERSION"));
    let file = PathBuf::from(var("OUT_DIR")).join("app.rc");
    fs::write(&file, resources).unwrap();
    embed_resource::compile(&file, embed_resource::NONE).manifest_required().unwrap();
}
