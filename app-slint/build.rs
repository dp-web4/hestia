//! Compiles the window description (`ui/app.slint`) into Rust at build time.

fn main() {
    let config = slint_build::CompilerConfiguration::new()
        // One widget style, dark, compiled in. The app's own colours come from the
        // dashboard's palette (see `Theme` in ui/app.slint).
        .with_style("fluent-dark".into())
        .with_edition((1, 19));
    slint_build::compile_with_config("ui/app.slint", config).expect("ui/app.slint did not compile");
}
