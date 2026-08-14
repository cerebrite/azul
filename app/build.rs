//! Puts the icon and version details onto the executable.
//!
//! Without this the binary carries the default blank icon everywhere Windows
//! shows it: Explorer, the task manager, the taskbar and any shortcut an
//! installer makes.

fn main() {
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=../assets/rewind.ico");

        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("../assets/rewind.ico");
        resource.set("FileDescription", "rewind, a replay buffer");
        resource.set("ProductName", "rewind");
        resource.set("LegalCopyright", "MIT licensed");

        // A failure here is not worth stopping the build for: the result is an
        // executable with a plain icon, which still runs.
        if let Err(e) = resource.compile() {
            println!("cargo:warning=could not attach the icon: {e}");
        }
    }
}
