use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=sdk/iCUESDK.x64_2019.dll");
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let dll_src = manifest_dir.join("sdk").join("iCUESDK.x64_2019.dll");
    if !dll_src.exists() {
        return;
    }

    // OUT_DIR is target/<profile>/build/<pkg>-<hash>/out -> go up 3 levels to target/<profile>
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    if let Some(target_profile_dir) = out_dir.ancestors().nth(3) {
        let dst = target_profile_dir.join("iCUESDK.x64_2019.dll");
        let _ = fs::copy(&dll_src, &dst);

        // Also copy into deps/ so `cargo test` binaries find it next to the test exe
        let deps_dst = target_profile_dir.join("deps").join("iCUESDK.x64_2019.dll");
        let _ = fs::copy(&dll_src, &deps_dst);
    }
}
