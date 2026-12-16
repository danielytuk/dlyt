fn main() {
    println!("cargo:rerun-if-changed=src/ui/app.slint");
    println!("cargo:rerun-if-changed=icon.ico");
    compile_slint();
    embed_windows_icon();
}

#[cfg(feature = "gui")]
fn compile_slint() {
    slint_build::compile("src/ui/app.slint").expect("compile Slint UI");
}

#[cfg(not(feature = "gui"))]
fn compile_slint() {}

fn embed_windows_icon() {
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("icon.ico");
        if let Err(e) = res.compile() {
            eprintln!("cargo:warning=failed to embed Windows icon: {e}");
        }
    }
}
