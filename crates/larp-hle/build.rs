fn main() {
    println!("cargo::rustc-check-cfg=cfg(native_opus)");
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let lib_dir = std::path::Path::new(&manifest_dir).join("lib");
    let lib_file = lib_dir.join("opus.lib");
    println!("cargo:rerun-if-changed={}", lib_file.display());
    if lib_file.exists() {
        println!("cargo:rustc-cfg=native_opus");
        println!("cargo:rustc-link-search=native={}", lib_dir.display());
        println!("cargo:rustc-link-lib=static=opus");
    }
}
