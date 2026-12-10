//! Installs prepared updates: `crossdesk_updater --coordinate|--install <job>`.

fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    std::process::exit(crossdesk_desktop::update::run_helper(&arguments));
}
