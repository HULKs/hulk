fn main() {
    #[cfg(feature = "external")]
    {
        println!("cargo::rerun-if-changed=external/robot.proto");
        // The launcher and installed CLI both support external players without a system protoc.
        let schema = protox::compile(["external/robot.proto"], ["external"])
            .expect("parse external K1 protocol");
        // Keep the 500 Hz sensor request small when no camera frame is due.
        prost_build::Config::new()
            .boxed(".simulator.k1.v1.Sensors.camera")
            .compile_fds(schema)
            .expect("generate external K1 bindings");
    }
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
