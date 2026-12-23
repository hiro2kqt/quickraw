// Embeds the icon and version info into fiv.exe (Explorer, taskbar, "Open with", file associations).
fn main() {
    println!("cargo:rerun-if-changed=assets/fiv.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/fiv.ico");
        res.set("FileDescription", "fiv - fast photo viewer");
        res.set("ProductName", "fiv");
        if let Err(e) = res.compile() {
            println!("cargo:warning=could not embed the icon: {e}");
        }
    }
}
