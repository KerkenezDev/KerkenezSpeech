use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=app.ico");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let ico_path = manifest_dir.join("app.ico");
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let rc_path = out_dir.join("app.rc");
    let res_path = out_dir.join("resource.o");

    let pkg_version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.1.1".to_string());
    let base_version = pkg_version.split(['-', '+']).next().unwrap_or("0.1.1");
    let mut parts = base_version.split('.');
    let major: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(1);
    let patch: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(1);
    let file_ver_str = format!("{major}.{minor}.{patch}.0");

    let mut rc_content = String::new();
    if ico_path.exists() {
        // Escape backslashes for windres .rc syntax
        let ico_escaped = ico_path.to_string_lossy().replace('\\', "\\\\");
        rc_content.push_str(&format!("1 ICON \"{ico_escaped}\"\n"));
    } else {
        println!("cargo:warning=app.ico not found; skipping icon resource embedding");
    }

    let product_ver_escaped = pkg_version.replace('\\', "\\\\").replace('"', "\\\"");
    rc_content.push_str(&format!(
        "1 VERSIONINFO\n\
         FILEVERSION {major},{minor},{patch},0\n\
         PRODUCTVERSION {major},{minor},{patch},0\n\
         FILEOS 0x40004\n\
         FILETYPE 0x1\n\
         BEGIN\n\
           BLOCK \"StringFileInfo\"\n\
           BEGIN\n\
             BLOCK \"040904B0\"\n\
             BEGIN\n\
               VALUE \"CompanyName\", \"KerkenezDev\"\n\
               VALUE \"FileDescription\", \"KerkenezSpeech Voice Keyboard Daemon\"\n\
               VALUE \"FileVersion\", \"{file_ver_str}\"\n\
               VALUE \"InternalName\", \"KerkenezSpeech.exe\"\n\
               VALUE \"LegalCopyright\", \"Copyright (c) 2026 KerkenezDev\"\n\
               VALUE \"OriginalFilename\", \"KerkenezSpeech.exe\"\n\
               VALUE \"ProductName\", \"Kerkenez Speech\"\n\
               VALUE \"ProductVersion\", \"{product_ver_escaped}\"\n\
             END\n\
           END\n\
           BLOCK \"VarFileInfo\"\n\
           BEGIN\n\
             VALUE \"Translation\", 0x0409, 1200\n\
           END\n\
         END\n"
    ));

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
