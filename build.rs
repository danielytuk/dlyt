fn main() {
    println!("cargo:rerun-if-changed=src/ui/app.slint");
    compile_slint();
}

#[cfg(feature = "gui")]
fn compile_slint() {
    slint_build::compile("src/ui/app.slint").expect("compile Slint UI");
}

#[cfg(not(feature = "gui"))]
fn compile_slint() {}
