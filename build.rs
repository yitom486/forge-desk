fn main() {
    println!("cargo:rustc-check-cfg=cfg(desk_updates)");
    if matches!(
        std::env::var("CARGO_CFG_TARGET_OS").as_deref(),
        Ok("windows" | "linux")
    ) && std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86_64")
    {
        println!("cargo:rustc-cfg=desk_updates");
    }
    #[cfg(windows)]
    {
        println!("cargo:rerun-if-changed=assets/forge.ico");
        println!("cargo:rerun-if-changed=assets/windows.rc");
        embed_resource::compile("assets/windows.rc", embed_resource::NONE)
            .manifest_required()
            .expect("embed ForgeDesk application icon");
    }
}
