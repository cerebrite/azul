fn main() {
    slint_build::compile("ui/app.slint").unwrap();

    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=../assets/azul.ico");

        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("../assets/azul.ico");
        resource.set("FileDescription", "azul");
        resource.set("ProductName", "azul");
        resource.set("LegalCopyright", "MIT licensed");

        if let Err(e) = resource.compile() {
            println!("cargo:warning=could not attach the icon: {e}");
        }
    }
}
