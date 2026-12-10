//! The Windows Task Scheduler logon-task definition, from
//! `platform/windows/autostart_task.h`.
//!
//! Kept portable so the XML shape is checked on every host: the task runs the
//! user's interactive token at logon (no stored secret) at the highest
//! available level, and must not be stopped when the machine runs on battery
//! or after the scheduler's default three-day limit.

/// `AutostartTaskName`: one task per user, so an installer can tell whose it is.
pub fn autostart_task_name(app_name: &str, user_sid: &str) -> String {
    format!("{app_name} Autostart {user_sid}")
}

/// Escapes the five XML metacharacters; task XML is never shell-interpreted.
pub fn escape_task_xml(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

/// `BuildAutostartTaskXml`.
pub fn build_task_xml(
    user_sid: &str,
    executable: &str,
    directory: &str,
    arguments: &str,
) -> String {
    let sid = escape_task_xml(user_sid);
    let arguments = if arguments.is_empty() {
        String::new()
    } else {
        format!("<Arguments>{}</Arguments>", escape_task_xml(arguments))
    };
    format!(
        "<Task version=\"1.3\" \
         xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\
         <Triggers><LogonTrigger><Enabled>true</Enabled>\
         <ExecutionTimeLimit>PT0S</ExecutionTimeLimit><UserId>{sid}</UserId>\
         </LogonTrigger></Triggers>\
         <Principals><Principal id=\"CurrentUser\"><UserId>{sid}</UserId>\
         <LogonType>InteractiveToken</LogonType>\
         <RunLevel>HighestAvailable</RunLevel></Principal></Principals>\
         <Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\
         <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\
         <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\
         <AllowHardTerminate>false</AllowHardTerminate>\
         <Enabled>true</Enabled><ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\
         </Settings><Actions Context=\"CurrentUser\"><Exec>\
         <Command>{}</Command>{arguments}\
         <WorkingDirectory>{}</WorkingDirectory></Exec></Actions></Task>",
        escape_task_xml(executable),
        escape_task_xml(directory),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SID: &str = "S-1-5-21-123-456-789-1001";
    const EXE: &str = r"C:\程序 & Tools\CaCrRemote.exe";
    const DIR: &str = r"C:\程序 & Tools";

    fn xml(arguments: &str) -> String {
        build_task_xml(SID, EXE, DIR, arguments)
    }

    #[test]
    fn task_names_are_per_user() {
        assert_eq!(
            autostart_task_name("CaCrRemote", SID),
            "CaCrRemote Autostart S-1-5-21-123-456-789-1001"
        );
    }

    #[test]
    fn login_targets_the_same_interactive_user_without_stored_secrets() {
        let xml = xml("");
        assert!(xml.contains("<LogonTrigger><Enabled>true</Enabled>"));
        assert_eq!(xml.matches(&format!("<UserId>{SID}</UserId>")).count(), 2);
        assert!(xml.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(xml.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(xml.contains("<Principal id=\"CurrentUser\">"));
    }

    #[test]
    fn command_and_directory_are_escaped_not_shell_interpreted() {
        let xml = xml("");
        assert!(xml.contains(r"<Command>C:\程序 &amp; Tools\CaCrRemote.exe</Command>"));
        assert!(xml.contains(r"<WorkingDirectory>C:\程序 &amp; Tools</WorkingDirectory>"));
        assert!(!xml.contains("<Arguments>"));
        assert!(xml.contains("<Actions Context=\"CurrentUser\">"));
        assert!(super::build_task_xml(SID, EXE, DIR, "--autostart")
            .contains("<Arguments>--autostart</Arguments>"));
    }

    #[test]
    fn remote_client_can_run_indefinitely_on_battery() {
        let xml = xml("");
        assert_eq!(
            xml.matches("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>")
                .count(),
            2
        );
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains("<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>"));
        assert!(xml.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"));
    }

    #[test]
    fn every_xml_metacharacter_is_escaped() {
        assert_eq!(
            escape_task_xml("a&b<c>d\"e'f"),
            "a&amp;b&lt;c&gt;d&quot;e&apos;f"
        );
        assert_eq!(escape_task_xml("plain"), "plain");
    }
}
