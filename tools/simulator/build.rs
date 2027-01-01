fn main() {
    // Keep the installed executable usable outside Cargo's library search path.
    let dynamic = match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("linux") => true,
        Ok("macos") => std::env::var_os("MUJOCO_DYNAMIC_LINK_DIR").is_some(),
        _ => false,
    };
    if dynamic && std::env::var_os("MUJOCO_STATIC_LINK_DIR").is_none() {
        let directory = std::env::var("DEP_MUJOCO_LIB_DIR").expect("mujoco-rs library directory");
        println!("cargo::rustc-link-arg=-Wl,-rpath,{directory}");
    }
}
