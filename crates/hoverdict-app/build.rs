fn main() {
    #[cfg(target_os = "windows")]
    {
        println!("cargo:rerun-if-changed=icons/icon.ico");
        let mut res = winres::WindowsResource::new();
        res.set_icon_with_id("icons/icon.ico", "32512");
        if let Err(e) = res.compile() {
            panic!("failed to compile Windows icon resource: {e}");
        }
    }
}
