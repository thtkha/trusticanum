fn main() {
    // The AppImage is mounted at a temporary path. Embed the headless helper
    // so opted-in hooks and sync can keep working after that mount goes away.
    println!("cargo:rerun-if-env-changed=TRUSTICANUM_ACTIVITY_HELPER");
    let dest =
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("trusticanum-activity");
    if let Some(path) = std::env::var_os("TRUSTICANUM_ACTIVITY_HELPER") {
        let path = std::path::PathBuf::from(path);
        println!("cargo:rerun-if-changed={}", path.display());
        assert!(
            path.is_absolute(),
            "The packaged activity helper must be an absolute path"
        );
        assert!(std::fs::copy(path, dest).expect("Bundle the native activity helper") > 0);
    } else {
        // A development build can still use the separately installed CLI.
        std::fs::write(dest, []).expect("Prepare development build");
    }
    tauri_build::build();
}
