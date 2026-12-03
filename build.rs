//! Windows: the application icon (taskbar, Explorer, Alt+Tab) and version details are
//! embedded in the executable.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon/nextide.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon("assets/icon/nextide.ico");
    resource.set("ProductName", "NextIDE");
    resource.set("FileDescription", "NextIDE");
    resource.set("CompanyName", "NextIDE");
    if let Err(error) = resource.compile() {
        // No resource compiler: the executable still works, with the default icon.
        println!("cargo:warning=The icon could not be embedded: {error}");
    }
}
