use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=app.ico");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico_path = manifest_dir.join("app.ico");
    if !ico_path.exists() {
        println!("cargo:warning=app.ico not found; skipping icon resource embedding");
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc_path = out_dir.join("app.rc");
    let res_path = out_dir.join("resource.o");

    // Escape backslashes for windres .rc syntax
    let ico_escaped = ico_path.to_string_lossy().replace('\\', "\\\\");
    let rc_content = format!("1 ICON \"{}\"\n", ico_escaped);
    if let Err(e) = fs::write(&rc_path, rc_content) {
        println!("cargo:warning=Failed to write app.rc: {e}");
        return;
    }

    let windres_candidates = ["windres", "llvm-windres"];
    for tool in windres_candidates {
        let status = Command::new(tool)
            .arg(&rc_path)
            .arg("-O")
            .arg("coff")
            .arg("-o")
            .arg(&res_path)
            .status();

        if let Ok(s) = status
            && s.success()
        {
            println!("cargo:rustc-link-arg={}", res_path.display());
            return;
        }
    }

    println!("cargo:warning=windres/llvm-windres not found or failed; building without embedded icon");
}
