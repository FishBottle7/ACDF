//! Embeds the ACDF mark as this executable's Win32 icon resource, so the Codex
//! guardian carries the same badge as the GUI in Explorer and Task Manager
//! instead of the generic "unknown application" icon.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let icon =
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("acdf.ico");
    if let Err(error) = std::fs::write(
        &icon,
        acdf_mark::ico(acdf_mark::ICO_SIZES, acdf_mark::Mark::Normal),
    ) {
        println!("cargo:warning=ACDF icon not written: {error}");
        return;
    }
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon_with_id(&icon.to_string_lossy(), "1");
    resource.set("ProductName", "ACDF");
    resource.set("FileDescription", "ACDF Codex guardian");
    // rc.exe ships with the Windows SDK; a machine without it should still get a
    // working binary, just with the stock icon.
    if let Err(error) = resource.compile() {
        println!("cargo:warning=ACDF icon resource not embedded: {error}");
    }
}
