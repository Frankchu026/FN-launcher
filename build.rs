// Embed the application icon into the Windows executable.
fn main() {
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "FN Launcher");
        res.set("FileDescription", "FN Launcher");
        if let Err(e) = res.compile() {
            // Don't fail the build on non-Windows toolchains missing rc.exe; just warn.
            eprintln!("winresource: failed to embed icon ({e}). Install Windows SDK / rc.exe for a proper icon.");
        }
    }
}
