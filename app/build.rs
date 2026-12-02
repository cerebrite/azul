fn main() {
    slint_build::compile("ui/app.slint").unwrap();

    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=../assets/unravel.ico");

        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("../assets/unravel.ico");
        resource.set("FileDescription", "unravel, a replay buffer");
        resource.set("ProductName", "unravel");
        resource.set("LegalCopyright", "MIT licensed");

        if let Err(e) = resource.compile() {
            println!("cargo:warning=could not attach the icon: {e}");
        }
    }
}
