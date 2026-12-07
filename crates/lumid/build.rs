use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=../../apps/web/dist");
    let dist_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/web/dist");
    let _ = std::fs::create_dir_all(dist_dir);
}
