#[path = "build/version.rs"]
mod version;
fn main() {
    version::export();
    tauri_build::build()
}
