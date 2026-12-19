//! Embeds the app icon (assets/frecov.ico) into the Windows executables, so Explorer and
//! the taskbar show it. Does nothing on other platforms.

fn main() {
    println!("cargo:rerun-if-changed=assets/frecov.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/frecov.ico");
        if let Err(e) = res.compile() {
            println!("cargo:warning=app icon not embedded: {e}");
        }
    }
}
