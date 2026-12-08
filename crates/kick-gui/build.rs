fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "Kick Lite");
        res.set("FileDescription", "Ultra-lightweight Kick.com Stream Player");
        if let Err(err) = res.compile() {
            println!("cargo:warning=Could not embed Windows icon: {err}");
        }
    }
}
