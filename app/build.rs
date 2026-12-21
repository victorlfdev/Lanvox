//! Embeds the app icon in lanvox.exe so Explorer and shortcuts show it, and sets
//! `cfg(keyring)` for the Linux desktop, whose credentials are sealed with the keyring.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rustc-check-cfg=cfg(keyring)");
    if std::env::var_os("CARGO_FEATURE_GUI").is_some()
        && std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
    {
        println!("cargo:rustc-cfg=keyring");
    }
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "Lanvox");
        res.set("FileDescription", "Lanvox");
        if let Err(e) = res.compile() {
            println!("cargo:warning=could not embed icon: {e}");
        }
    }
}
