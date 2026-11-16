fn main() {
    // The headless UI tests (`tests/ui_*.rs`) find elements through Slint's `ElementHandle` API,
    // which needs the compiler's debug info in the generated code. Debug builds carry it; the
    // release binary does not (so `cargo test --release` cannot run the UI tests).
    let debug = std::env::var("PROFILE").is_ok_and(|p| p != "release");
    let config = slint_build::CompilerConfiguration::new().with_debug_info(debug);
    slint_build::compile_with_config("ui/app.slint", config).unwrap();
}
