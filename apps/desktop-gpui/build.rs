//! Embeds the Windows application icon as resource ID 1, the id GPUI's
//! Windows backend loads for its window class.

fn main() {
    println!("cargo:rerun-if-changed=assets/app-icon.rc");
    println!("cargo:rerun-if-changed=assets/app-icon.ico");

    #[cfg(target_os = "windows")]
    if let Err(error) =
        embed_resource::compile("assets/app-icon.rc", embed_resource::NONE).manifest_optional()
    {
        // A missing resource compiler should not make the app unbuildable; it
        // only costs the executable and taskbar icon.
        println!("cargo:warning=could not embed the Windows icon: {error}");
    }
}
