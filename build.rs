use std::path::{Path, PathBuf};
use std::process::Command;

fn find_llvm_rc() -> Option<PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join("llvm-rc.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    let fallback = Path::new(r"C:\GCC\mingw64\bin\llvm-rc.exe");
    fallback.is_file().then(|| fallback.to_path_buf())
}

fn compile_res_with_llvm_rc(
    llvm_rc: &Path,
    bin_name: &str,
    file_description: &str,
    original_filename: &str,
) -> Result<(), String> {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").map_err(|e| e.to_string())?);
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").map_err(|e| e.to_string())?;
    let safe_tag = bin_name.replace('-', "_");
    let rc_path = out_dir.join(format!("{safe_tag}_res.rc"));
    let res_path = out_dir.join(format!("{safe_tag}_res.res"));

    let maj = std::env::var("CARGO_PKG_VERSION_MAJOR").unwrap_or_else(|_| "1".to_string());
    let min = std::env::var("CARGO_PKG_VERSION_MINOR").unwrap_or_else(|_| "0".to_string());
    let pat = std::env::var("CARGO_PKG_VERSION_PATCH").unwrap_or_else(|_| "0".to_string());
    let ver_comma = format!("{maj},{min},{pat},0");
    let ver_dot = format!("{maj}.{min}.{pat}.0");

    let rc_content = format!(
        r#"1 VERSIONINFO
FILEVERSION {ver_comma}
PRODUCTVERSION {ver_comma}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "Jinsu J"
            VALUE "FileDescription", "{file_description}"
            VALUE "FileVersion", "{ver_dot}"
            VALUE "InternalName", "{bin_name}"
            VALUE "OriginalFilename", "{original_filename}"
            VALUE "ProductName", "NetSpeedDash"
            VALUE "ProductVersion", "{ver_dot}"
            VALUE "LegalCopyright", "Copyright (c) 2026 Jinsu J"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END

1 ICON "assets/netspeed.ico"
1 24 "assets/netspeed.manifest"
"#
    );

    std::fs::write(&rc_path, rc_content).map_err(|e| e.to_string())?;
    let status = Command::new(llvm_rc)
        .args([
            "/no-preprocess",
            "/C",
            "65001",
            &format!("/I{manifest_dir}"),
            &format!("/fo{}", res_path.display()),
        ])
        .arg(&rc_path)
        .output()
        .map_err(|e| e.to_string())?;

    if !status.status.success() {
        return Err(String::from_utf8_lossy(&status.stderr).into_owned());
    }

    println!("cargo:rustc-link-arg-bin={bin_name}={}", res_path.display());
    Ok(())
}

fn embed_windows_metadata(bin_name: &str, file_description: &str, original_filename: &str) {
    let maj = std::env::var("CARGO_PKG_VERSION_MAJOR").unwrap_or_else(|_| "1".to_string());
    let min = std::env::var("CARGO_PKG_VERSION_MINOR").unwrap_or_else(|_| "0".to_string());
    let pat = std::env::var("CARGO_PKG_VERSION_PATCH").unwrap_or_else(|_| "0".to_string());
    let ver_dot = format!("{maj}.{min}.{pat}.0");

    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/netspeed.ico");
    res.set_manifest_file("assets/netspeed.manifest");
    res.set("ProductName", "NetSpeedDash");
    res.set("InternalName", bin_name);
    res.set("OriginalFilename", original_filename);
    res.set("FileDescription", file_description);
    res.set("CompanyName", "Jinsu J");
    res.set("LegalCopyright", "Copyright (c) 2026 Jinsu J");
    res.set("FileVersion", &ver_dot);
    res.set("ProductVersion", &ver_dot);

    if res.compile_for(bin_name).is_err() {
        if let Some(llvm_rc) = find_llvm_rc() {
            if let Err(e) =
                compile_res_with_llvm_rc(&llvm_rc, bin_name, file_description, original_filename)
            {
                println!("cargo:warning=llvm-rc embed skipped for {bin_name}: {e}");
            }
        }
    }
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(nsd_widget_only)");
    println!("cargo:rerun-if-changed=ui/");
    println!("cargo:rerun-if-changed=assets/icons/");
    println!("cargo:rerun-if-changed=assets/netspeed.ico");
    println!("cargo:rerun-if-changed=assets/netspeed.manifest");

    slint_build::compile("ui/dashboard.slint").expect("Failed to compile ui/dashboard.slint");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_windows_metadata("netspeeddash", "NetSpeedDash", "netspeeddash.exe");
        embed_windows_metadata(
            "netspeeddash-widget",
            "NetSpeedDash Widget",
            "netspeeddash-widget.exe",
        );
    }
}
