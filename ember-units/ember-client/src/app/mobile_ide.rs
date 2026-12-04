//! Where the IDE window's editor server runs, by platform (#80).
//!
//! On a phone there is no Node, so nothing here may start an editor server on the device: the
//! window always reaches the OSE of the session's computer through the server's relay route, and
//! the phone only draws what that computer serves. On the desktop the existing helper path
//! (`ide::open_vscode_launch`, the `--vscode-window` helper) is unchanged.

use crate::app::ide::{EditorConnection, IdeKind};

/// The platform the IDE window opens on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdePlatform {
    Desktop,
    Android,
    Ios,
}

impl IdePlatform {
    /// The platform this binary was built for.
    pub fn current() -> IdePlatform {
        if cfg!(target_os = "android") {
            IdePlatform::Android
        } else if cfg!(target_os = "ios") {
            IdePlatform::Ios
        } else {
            IdePlatform::Desktop
        }
    }

    pub fn is_mobile(self) -> bool {
        self != IdePlatform::Desktop
    }

    /// Whether this platform may start a Node process (an editor server) on the device itself.
    /// A phone never does: Node runs only on the computer.
    pub fn may_start_local_node(self) -> bool {
        self == IdePlatform::Desktop
    }
}

/// Why picking VS Code on a phone opens nothing yet: its screen is the toolkit webview widget in
/// its own Activity and process, which compose-rust does not offer yet.
pub const PHONE_VSCODE_WAITS: &str =
    "VS Code needs the toolkit's webview screen on a phone, which compose-rust does not have yet (compose-rust#1180)";

/// The connection a phone's Ember 에디터 opens: the relay route only. The direct `endpoint` is the
/// computer's loopback address and would reach the phone itself, so it is dropped.
pub fn phone_connection(mut c: EditorConnection) -> EditorConnection {
    c.endpoint = None;
    c
}

/// The arguments the in-process gateway serves a VS Code launch with on a phone (`FR-W5b`): the
/// same as the desktop helper's, taken from the launch instead of argv and the environment.
pub fn phone_window_args(relay: &crate::app::ide::IdeRelay, app_server: &str) -> crate::app::ide::VsCodeWindowArgs {
    crate::app::ide::VsCodeWindowArgs {
        relay_path: relay.relay.clone(),
        server_url: if relay.server_url.is_empty() { app_server.to_owned() } else { relay.server_url.clone() },
        folder: relay.folder.clone(),
        ose_path: relay.path.clone(),
        ticket: relay.ticket.clone(),
    }
}

/// A gateway running in the app process (`FR-W5b`): on a phone there is no helper process, so the
/// gateway runs on the app's runtime and its page URL goes to the IDE screen. Dropping it stops it.
pub struct PhoneGateway {
    pub gateway: crate::gateway::Gateway,
    pub page_url: String,
}

/// Starts the in-process gateway for `args` on the app's runtime, reaching the server the way the
/// desktop helper does (HTTP or the transport), so the page holds no server credential.
pub async fn start_phone_gateway(args: &crate::app::ide::VsCodeWindowArgs) -> Result<PhoneGateway, String> {
    let reach = crate::app::editor_reach::reach_for(&args.server_url);
    let dial = crate::app::editor_reach::ReachDial::new(reach, args.relay_path.clone());
    let gateway = crate::gateway::Gateway::start_with(dial)
        .await
        .map_err(|e| format!("failed to start the IDE gateway: {e}"))?;
    let page_url = crate::app::ide::vscode_page_url(gateway.addr(), gateway.token(), args);
    Ok(PhoneGateway { gateway, page_url })
}

/// The IDE a project with no pick of its own opens. On a phone that is the Ember 에디터: it needs
/// no webview and already runs in the app's window. The desktop keeps the computer's setting.
pub fn default_ide(platform: IdePlatform, computer_default: Option<IdeKind>) -> Option<IdeKind> {
    if platform.is_mobile() { Some(IdeKind::Ember) } else { computer_default }
}

/// How the IDE window reaches its editor server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorEndpoint {
    /// The desktop paths as they are today (helper process, or the demo's direct address).
    Desktop,
    /// The computer's OSE through the server's relay route; the phone runs no editor server.
    RemoteRelay { relay: String, path: String, computer: Option<String> },
    /// Why the window cannot open on this platform.
    Unavailable(String),
}

/// Chooses the editor endpoint for `kind` on `platform` from the launch data.
///
/// On a phone only a relay route with the manager's path and ticket is accepted. A direct
/// `endpoint` is refused there, because it is the computer's loopback address (or the demo's
/// local server) and dialing it from the phone would reach the phone itself.
pub fn editor_endpoint(platform: IdePlatform, kind: IdeKind, conn: &EditorConnection) -> EditorEndpoint {
    if !platform.is_mobile() {
        return EditorEndpoint::Desktop;
    }
    if kind == IdeKind::Gateway {
        return EditorEndpoint::Unavailable("JetBrains Gateway does not run on a phone".into());
    }
    let relay = conn.relay.as_deref().filter(|r| r.starts_with("/api/"));
    let path = conn.ose_path.as_deref().filter(|p| crate::app::ide::valid_ose_path(p));
    let ticket = conn.ticket.as_deref().filter(|t| crate::app::ide::valid_ticket(t));
    match (relay, path, ticket) {
        (Some(relay), Some(path), Some(_)) => EditorEndpoint::RemoteRelay {
            relay: relay.to_string(),
            path: path.to_string(),
            computer: conn.computer.clone(),
        },
        (None, ..) if conn.endpoint.is_some() => EditorEndpoint::Unavailable(
            "this launch has only a direct address on the computer; a phone needs the server's relay route".into(),
        ),
        _ => EditorEndpoint::Unavailable("the server gave no relay route, editor path and ticket for this computer".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relayed() -> EditorConnection {
        EditorConnection {
            project: "p".into(),
            folder: "/home/u/p".into(),
            session: "s1".into(),
            ose_path: Some("/ide/ose/".into()),
            ticket: Some("tkt-0123456789abcdef".into()),
            relay: Some("/api/computers/c1/ide/relay/l1".into()),
            computer: Some("c1".into()),
            ..Default::default()
        }
    }

    #[test]
    fn nfr_w5a_phone_never_starts_local_node() {
        assert!(!IdePlatform::Android.may_start_local_node());
        assert!(!IdePlatform::Ios.may_start_local_node());
        assert!(IdePlatform::Desktop.may_start_local_node());
    }

    #[test]
    fn fr_w5_current_platform_matches_the_build_target() {
        let p = IdePlatform::current();
        assert_eq!(p == IdePlatform::Android, cfg!(target_os = "android"));
        assert_eq!(p == IdePlatform::Ios, cfg!(target_os = "ios"));
    }

    #[test]
    fn fr_w5_phone_opens_the_computers_editor_through_the_relay() {
        for platform in [IdePlatform::Android, IdePlatform::Ios] {
            for kind in [IdeKind::Ember, IdeKind::VsCode] {
                assert_eq!(
                    editor_endpoint(platform, kind, &relayed()),
                    EditorEndpoint::RemoteRelay {
                        relay: "/api/computers/c1/ide/relay/l1".into(),
                        path: "/ide/ose/".into(),
                        computer: Some("c1".into()),
                    }
                );
            }
        }
    }

    #[test]
    fn fr_w5_phone_refuses_a_direct_endpoint_without_a_relay() {
        let conn = EditorConnection { relay: None, endpoint: Some("127.0.0.1:8000".into()), ..relayed() };
        assert!(matches!(editor_endpoint(IdePlatform::Android, IdeKind::Ember, &conn), EditorEndpoint::Unavailable(_)));
    }

    #[test]
    fn fr_w5_phone_refuses_a_launch_without_ticket_or_path() {
        let no_ticket = EditorConnection { ticket: None, ..relayed() };
        let bad_relay = EditorConnection { relay: Some("https://evil.example/x".into()), ..relayed() };
        for conn in [no_ticket, bad_relay] {
            assert!(matches!(editor_endpoint(IdePlatform::Ios, IdeKind::VsCode, &conn), EditorEndpoint::Unavailable(_)));
        }
    }

    #[test]
    fn fr_w5_gateway_is_not_offered_on_a_phone() {
        assert!(matches!(editor_endpoint(IdePlatform::Android, IdeKind::Gateway, &relayed()), EditorEndpoint::Unavailable(_)));
    }

    #[test]
    fn fr_w5c_ember_editor_is_the_phone_default() {
        for platform in [IdePlatform::Android, IdePlatform::Ios] {
            assert_eq!(default_ide(platform, Some(IdeKind::VsCode)), Some(IdeKind::Ember));
            assert_eq!(default_ide(platform, None), Some(IdeKind::Ember));
        }
        assert_eq!(default_ide(IdePlatform::Desktop, Some(IdeKind::VsCode)), Some(IdeKind::VsCode));
        assert_eq!(default_ide(IdePlatform::Desktop, None), None);
    }

    #[test]
    fn fr_w5c_phone_editor_drops_the_direct_endpoint() {
        let c = phone_connection(EditorConnection { endpoint: Some("127.0.0.1:8000".into()), ..relayed() });
        assert_eq!(c.endpoint, None);
        assert_eq!(c.relay.as_deref(), Some("/api/computers/c1/ide/relay/l1"));
        assert_eq!(c.ticket.as_deref(), Some("tkt-0123456789abcdef"));
    }

    fn ide_relay(server_url: &str) -> crate::app::ide::IdeRelay {
        crate::app::ide::IdeRelay {
            relay: "/api/computers/c1/ide/relay/l1".into(),
            path: "/ide/ose/".into(),
            ticket: "tkt-0123456789abcdef".into(),
            folder: "/home/u/p".into(),
            server_url: server_url.into(),
        }
    }

    #[test]
    fn fr_w5b_phone_gateway_args_come_from_the_launch() {
        let a = phone_window_args(&ide_relay(""), "https://ember.example");
        assert_eq!(a.server_url, "https://ember.example");
        assert_eq!(a.relay_path, "/api/computers/c1/ide/relay/l1");
        assert_eq!(a.ose_path, "/ide/ose/");
        assert_eq!(a.folder, "/home/u/p");
        assert_eq!(a.ticket, "tkt-0123456789abcdef");
        assert_eq!(phone_window_args(&ide_relay("peer:abc"), "https://x").server_url, "peer:abc");
    }

    #[test]
    fn fr_w5b_phone_gateway_page_is_loopback_with_path_and_ticket() {
        let a = phone_window_args(&ide_relay(""), "https://ember.example");
        let url = crate::app::ide::vscode_page_url("127.0.0.1:4100".parse().unwrap(), "gwtoken", &a);
        assert!(url.starts_with("http://127.0.0.1:4100/ide/ose/?"), "{url}");
        assert!(url.contains("dpx-ticket=tkt-0123456789abcdef") && url.contains("egw=gwtoken"), "{url}");
    }

    #[test]
    fn fr_w5a_phone_vscode_spawns_no_process() {
        let src = include_str!("ide.rs");
        let open = src.split("pub fn open_vscode_launch(").nth(1).unwrap();
        let guard = open.find("is_mobile()").expect("open_vscode_launch checks for a phone");
        let spawn = open.find("open_ide_relay(&relay)").unwrap();
        assert!(guard < spawn, "the phone check comes before the helper is spawned");
        assert!(PHONE_VSCODE_WAITS.contains("compose-rust#1180"));
    }

    #[test]
    fn fr_w5c_phone_ide_open_goes_through_the_relay_choice() {
        let src = include_str!("ui/cr/session.rs");
        let f = src.split("pub fn launch_ide_shared(").nth(1).unwrap().split("\n}\n").next().unwrap();
        let phone = f.find("mobile_ide::editor_endpoint(").expect("the phone path chooses the endpoint");
        assert!(f.contains("mobile_ide::phone_connection(c)"));
        assert!(phone < f.find("match plan(").unwrap(), "the phone path runs before the desktop plan");
    }

    #[test]
    fn fr_w5_desktop_keeps_its_paths() {
        assert_eq!(editor_endpoint(IdePlatform::Desktop, IdeKind::VsCode, &relayed()), EditorEndpoint::Desktop);
    }
}
