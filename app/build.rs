fn main() {
    slint_build::compile("ui/app.slint").expect("compile ui/app.slint");
    // Exe icon (Explorer, taskbar pin, Start menu).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut r = winresource::WindowsResource::new();
        r.set_icon("icons/icon.ico");
        r.compile().expect("embed icon");
    }
}
