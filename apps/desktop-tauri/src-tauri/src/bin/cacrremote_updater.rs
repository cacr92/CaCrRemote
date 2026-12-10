//! Installs prepared updates: `cacrremote_updater --coordinate|--install <job>`.

fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    std::process::exit(cacrremote_desktop::update::run_helper(&arguments));
}
