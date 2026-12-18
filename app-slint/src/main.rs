//! Hestia app, no web engine: sign in to the daemon, draw the screens it describes.

use hestia_app_slint::ui;

fn main() {
    let options = match ui::parse_args(std::env::args().skip(1)) {
        Ok(options) => options,
        Err(text) => {
            // The usage, the version, or what was wrong with the arguments.
            let asked = text.starts_with("hestia-app-slint");
            if asked {
                println!("{text}");
            } else {
                eprintln!("{text}");
            }
            std::process::exit(if asked { 0 } else { 2 });
        }
    };
    if let Err(e) = ui::run(options) {
        eprintln!("hestia-app-slint: {e}");
        std::process::exit(1);
    }
}
