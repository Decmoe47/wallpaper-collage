#[path = "build/version.rs"]
mod version;

fn main() {
    version::export();
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=assets/app.ico");
        embed_resource::compile("assets/app.rc", embed_resource::NONE)
            .manifest_required()
            .expect("failed to embed Windows application icon");
    }
    slint_build::compile("ui/main.slint").expect("failed to compile Slint UI");
}
