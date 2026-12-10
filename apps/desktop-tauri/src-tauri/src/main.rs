#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    #[cfg(target_os = "windows")]
    if let Some(code) =
        cacrremote_platform::windows_privacy_display::run(&std::env::args_os().collect::<Vec<_>>())
    {
        std::process::exit(code);
    }
    #[cfg(target_os = "windows")]
    if let Some(code) = cacrremote_desktop::windows_drivers::run_helper(&arguments) {
        std::process::exit(code);
    }
    if matches!(
        arguments.get(1).map(String::as_str),
        Some("--install" | "--coordinate")
    ) {
        std::process::exit(cacrremote_desktop::update::run_helper(&arguments));
    }
    cacrremote_desktop::run();
}
