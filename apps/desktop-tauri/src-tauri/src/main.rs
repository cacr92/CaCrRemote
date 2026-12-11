#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(target_os = "windows")]
mod service_cli {
    use cacrremote_platform::windows_service::{host, registration, unattended};

    const USAGE: &str = "CaCrRemote service management commands
  --service-install    Install the Windows service for this executable
  --service-repair     Update the service path and restart it
  --service-uninstall  Remove the installed Windows service
  --service-start      Start the Windows service
  --service-stop       Stop the Windows service
  --service-sas        Ask the service to send Secure Attention Sequence
  --service-ping       Ping the service over named pipe IPC
  --service-status     Query service runtime status
  --service-help       Show this help
  --unattended-enable  Enable the shared device identity before login
  --unattended-disable Stop the machine host and disable boot startup
  --unattended-status  Show machine host status";

    fn current_executable() -> Result<std::path::PathBuf, i32> {
        std::env::current_exe().map_err(|_| 1)
    }

    fn query(command: &str) -> i32 {
        match cacrremote_platform::windows_service::query_named_pipe(
            host::SERVICE_PIPE_NAME,
            command.as_bytes(),
            5000,
        ) {
            Ok(response) => {
                println!("{}", String::from_utf8_lossy(&response));
                0
            }
            Err(error) => {
                println!("{}", error.error);
                1
            }
        }
    }

    fn purge(unattended_only: bool) -> i32 {
        if !unattended::is_administrator_process() {
            eprintln!("Run this command from an administrator terminal.");
            return 1;
        }
        let Ok(executable) = current_executable() else {
            return 1;
        };
        if unattended::gui_present()
            || registration::query_registration(&executable).state
                != registration::ServiceRegistrationState::NotInstalled
        {
            eprintln!(
                "Close CaCrRemote and remove its service before deleting the machine profile."
            );
            return 1;
        }
        let result = if unattended_only {
            unattended::remove_private_directory(&unattended::unattended_data_path())
        } else {
            unattended::remove_uninstall_data()
        };
        match result {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("Could not delete CaCrRemote data: {error}");
                1
            }
        }
    }

    fn migrate_autostart() -> i32 {
        let Some(cache) = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from) else {
            return 1;
        };
        let (config, _) = cacrremote_core::config_center::ConfigCenter::open(
            cache.join("CaCrRemote").join("cache").join("config.ini"),
            cacrremote_core::config_center::LoadMode::ReadOnly,
        );
        if !config.is_autostart_enabled() {
            return 0;
        }
        match cacrremote_desktop::set_unattended(true) {
            Ok(message) => {
                println!("{message}");
                0
            }
            Err(error) => {
                eprintln!("{error}");
                1
            }
        }
    }

    fn unattended_command(command: &str) -> i32 {
        if command == "--unattended-status" {
            if !unattended::is_administrator_process() {
                eprintln!("Run this command from an administrator terminal.");
                return 1;
            }
            println!("{}", unattended::read_unattended_status());
            return 0;
        }
        match cacrremote_desktop::set_unattended(command == "--unattended-enable") {
            Ok(message) => {
                println!("{message}");
                0
            }
            Err(error) => {
                eprintln!("{error}");
                1
            }
        }
    }

    pub fn is_command(command: &str) -> bool {
        matches!(
            command,
            "--service-install"
                | "--service-repair"
                | "--service-uninstall"
                | "--service-start"
                | "--service-stop"
                | "--service-sas"
                | "--service-ping"
                | "--service-status"
                | "--service-help"
                | "--unattended-enable"
                | "--unattended-disable"
                | "--unattended-status"
                | "--purge-unattended-profile"
                | "--purge-local-data"
                | "--autostart-migrate"
                | "--autostart-uninstall"
        )
    }

    pub fn run(command: &str) -> i32 {
        if command == "--service-help" {
            println!("{USAGE}");
            return 0;
        }
        if command.starts_with("--unattended-") {
            return unattended_command(command);
        }
        if command == "--purge-unattended-profile" || command == "--purge-local-data" {
            return purge(command == "--purge-unattended-profile");
        }
        if command == "--autostart-migrate" {
            return migrate_autostart();
        }
        if command == "--autostart-uninstall" {
            return i32::from(!cacrremote_platform::windows_autostart::disable_autostart(
                "CaCrRemote",
            ));
        }
        let Ok(executable) = current_executable() else {
            eprintln!("Failed to locate the CaCrRemote executable");
            return 1;
        };
        match command {
            "--service-install" => {
                let start_type = if unattended::is_unattended_enabled() {
                    registration::SERVICE_AUTO_START
                } else {
                    registration::SERVICE_DEMAND_START
                };
                let ok = registration::install(&executable, start_type).is_ok();
                println!("{}", if ok { "install ok" } else { "install failed" });
                i32::from(!ok)
            }
            "--service-repair" => {
                let ok = registration::repair(&executable);
                println!("{}", if ok { "install ok" } else { "install failed" });
                i32::from(!ok)
            }
            "--service-uninstall" => {
                let ok = registration::uninstall().is_ok();
                println!(
                    "{}",
                    if ok {
                        "uninstall ok"
                    } else {
                        "uninstall failed"
                    }
                );
                i32::from(!ok)
            }
            "--service-start" => {
                let ok = registration::start().is_ok();
                println!("{}", if ok { "start ok" } else { "start failed" });
                i32::from(!ok)
            }
            "--service-stop" => {
                let ok = registration::stop(20_000).is_ok();
                println!("{}", if ok { "stop ok" } else { "stop failed" });
                i32::from(!ok)
            }
            "--service-sas" => query("sas"),
            "--service-ping" => query("ping"),
            "--service-status" => query("status"),
            _ => {
                println!("{USAGE}");
                1
            }
        }
    }

    /// `--unattended-host <stop-event> <service-lifetime-mutex>`.
    pub fn run_unattended_host(arguments: &[String]) -> i32 {
        if arguments.len() != 4
            || !unattended::is_local_system_process()
            || unattended::repair_unattended_directory(false).is_err()
            || (!unattended::is_unattended_enabled() && !unattended::gui_present())
        {
            return 1;
        }
        if unattended::open_unattended_stop_event(&arguments[2]).is_err() {
            return 1;
        }
        if arguments[3].is_empty() {
            return 1;
        }
        cacrremote_desktop::run_unattended(&arguments[2], &arguments[3])
    }
}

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
    #[cfg(target_os = "windows")]
    if arguments.get(1).map(String::as_str) == Some("--unattended-host") {
        std::process::exit(service_cli::run_unattended_host(&arguments));
    }
    #[cfg(target_os = "windows")]
    if let Some(command) = arguments.get(1).map(String::as_str) {
        if service_cli::is_command(command) {
            std::process::exit(service_cli::run(command));
        }
    }
    // The service and its per-session helpers are this same binary.
    #[cfg(target_os = "windows")]
    if arguments.get(1).map(String::as_str) == Some("--service") {
        std::process::exit(cacrremote_platform::windows_service::host::run_as_service());
    }
    #[cfg(target_os = "windows")]
    if matches!(
        arguments.get(1).map(String::as_str),
        Some("--session-helper" | "--secure-input-helper")
    ) {
        std::process::exit(cacrremote_platform::windows_service::run_session_helper(
            &arguments,
        ));
    }
    if matches!(
        arguments.get(1).map(String::as_str),
        Some("--install" | "--coordinate")
    ) {
        std::process::exit(cacrremote_desktop::update::run_helper(&arguments));
    }
    cacrremote_desktop::run();
}
