//! Embeds the app icon in the Windows executable. Other systems get their icon from the bundle
//! (`cargo xtask bundle`) or the window (`ViewportBuilder::with_icon`).

fn main() {
    println!("cargo:rerun-if-changed=assets/Oopsie.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/Oopsie.ico");
        if let Err(e) = res.compile() {
            println!("cargo:warning=couldn't embed the Windows icon: {e}");
        }
    }
}
