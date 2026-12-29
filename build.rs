//! Puts the icon and the version into the .exe.
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/winminal.ico");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = std::env::var("OUT_DIR").unwrap();
    let version = env!("CARGO_PKG_VERSION");
    let numbers = format!("{},0", version.replace('.', ","));
    let icon = std::path::absolute("assets/winminal.ico").unwrap().display().to_string().replace('\\', "/");
    let script = format!(
        r#"1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEOS 0x40004
FILETYPE 1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "FileDescription", "Winminal"
      VALUE "ProductName", "Winminal"
      VALUE "OriginalFilename", "winminal.exe"
      VALUE "FileVersion", "{version}"
      VALUE "ProductVersion", "{version}"
      VALUE "LegalCopyright", "MIT License"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    std::fs::write(format!("{out}/winminal.rc"), script).unwrap();
    let ok = Command::new("x86_64-w64-mingw32-windres").args([&format!("{out}/winminal.rc"), "-O", "coff", "-o", &format!("{out}/winminal.res.o")]).status();
    assert!(ok.expect("windres from llvm-mingw has to be in PATH").success());
    println!("cargo:rustc-link-arg-bins={out}/winminal.res.o");
}
