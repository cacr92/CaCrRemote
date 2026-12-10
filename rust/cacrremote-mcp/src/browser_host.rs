//! Port of `apps/mcp/src/browser-host.ts`.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserHost {
    Codex,
    DeepseekHarness,
}

/// Client identity selects presentation defaults, never device authorization.
pub fn browser_host(name: Option<&str>) -> Option<BrowserHost> {
    match name {
        Some("codex-mcp-client") => Some(BrowserHost::Codex),
        Some("dsh-mcp-client") => Some(BrowserHost::DeepseekHarness),
        _ => None,
    }
}

pub fn browser_next_step(host: Option<BrowserHost>) -> String {
    let open = if host == Some(BrowserHost::DeepseekHarness) {
        "The CaCrRemote MCP plugin for DeepSeek Harness Desktop automatically opens browser_launch_url in this session's sidebar. Immediately check cacrremote_get_session with view_id and wait_ms=25000; do not inspect or reinstall plugins before checking panel_status. A waiting panel is still starting. Only if panel_status remains not_confirmed, diagnose the CaCrRemote plugin described in the CaCrRemote MCP README; a Markdown link can also be opened with the host's Open in sidebar action. Do not use file preview or claim the sidebar is open before the panel reports ready."
    } else {
        "Open browser_launch_url in the host's built-in browser/sidebar using its browser-open tool (Codex: open_in_codex, target.type=browser, target.url=browser_launch_url, placement=right). If no host browser is available, show pairing_command for the user to run locally."
    };
    format!("{open} Do not fetch, read, quote, or upload the launcher contents: they contain a one-time pairing credential. Then call cacrremote_get_session with view_id and wait_ms=25000. If the launcher expired, call cacrremote_open_browser with this view_id to issue another; do not reconnect the remote device.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_names_map_to_hosts() {
        assert_eq!(
            browser_host(Some("codex-mcp-client")),
            Some(BrowserHost::Codex)
        );
        assert_eq!(
            browser_host(Some("dsh-mcp-client")),
            Some(BrowserHost::DeepseekHarness)
        );
        assert_eq!(browser_host(Some("other")), None);
        assert_eq!(browser_host(None), None);
    }

    #[test]
    fn next_steps_name_the_host_browser() {
        assert!(browser_next_step(Some(BrowserHost::Codex)).contains("open_in_codex"));
        assert!(browser_next_step(Some(BrowserHost::Codex)).contains("browser_launch_url"));
        assert!(browser_next_step(None).starts_with("Open browser_launch_url"));
        assert!(browser_next_step(Some(BrowserHost::DeepseekHarness)).contains("DeepSeek Harness"));
        assert!(browser_next_step(None).ends_with("do not reconnect the remote device."));
    }
}
