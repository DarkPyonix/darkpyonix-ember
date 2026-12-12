//! The account button and the main server choice (SPEC `FR-L44`, INTENT D68, #1443).
//!
//! The app runs on its demo source until a main server is chosen. This module has no UI: the
//! texts, what each 연결 saves, and how a saved choice takes effect. The sheets are in
//! `crate::app::ui::cr::account`.

use crate::app::config::AppPlatform;
use crate::app::prefs::Prefs;

/// The sheet the account button opens in demo (FR-L44.3).
pub const SETUP_TITLE: &str = "메인 서버 설정";
pub const SETUP_LEAD: &str =
    "지금은 데모 데이터로 실행 중입니다. 메인 서버에 연결하면 데모 대신 내 프로젝트, 세션, 컴퓨터가 보입니다.";
pub const LOCAL_TITLE: &str = "이 컴퓨터의 서버";
pub const LOCAL_SUBTITLE: &str =
    "이 컴퓨터에서 실행 중인 메인 서버에 연결합니다. 처음 연결할 때 서버 콘솔에 표시된 코드로 소유자를 확인합니다.";
/// The row of 이 컴퓨터의 서버 and what it says about the server (FR-L44.3).
pub const LOCAL_ROW: &str = "이 컴퓨터";
pub const LOCAL_CHECKING: &str = "확인 중";
pub const LOCAL_RUNNING: &str = "실행 중";
pub const LOCAL_NOT_RUNNING: &str = "실행 중인 서버 없음";
pub const LOCAL_START_HINT: &str = "이 컴퓨터에서 ember-server를 시작한 뒤 다시 확인을 누릅니다.";
pub const LOCAL_RECHECK: &str = "다시 확인";
pub const HUB_TITLE: &str = "허브로 연결";
pub const MANUAL_TITLE: &str = "직접 입력";
pub const MANUAL_SUBTITLE: &str = "이 기기를 서버에 등록한 뒤, 메인 서버가 시작할 때 보여 주는 주소를 넣습니다.";
pub const CONNECT: &str = "연결";
pub const ADDRESS_NEEDED: &str = "서버 주소를 입력하세요";

/// The sheet the account button opens with a server chosen (FR-L44.5).
pub const ACCOUNT_TITLE: &str = "계정";
pub const SERVER_ROW: &str = "메인 서버";
pub const DISCONNECT: &str = "연결 해제";
pub const DISCONNECT_NOTE: &str =
    "연결을 해제하면 다시 데모 데이터로 실행합니다. 서버의 프로젝트와 세션은 그대로 남습니다.";

/// Why 연결 and 연결 해제 are disabled under `EMBER_SERVER_PEER` or `EMBER_SERVER_URL` (FR-L44.4).
pub const ENV_FIXED: &str = "이 실행은 환경 변수로 서버가 정해져 있습니다";
/// What the sheet says where the OS starts apps (FR-L44.4).
pub const SAVED_REOPEN: &str = "저장했습니다. 앱을 다시 열면 이 서버로 연결합니다";
/// The same after 연결 해제 there.
pub const CLEARED_REOPEN: &str = "연결을 해제했습니다. 앱을 다시 열면 데모 데이터로 실행합니다";

/// The account button in demo (FR-L44.2).
pub const DEMO_NAME: &str = "계정 설정";
pub const DEMO_LINE: &str = "데모로 실행 중";
pub const DEMO_A11Y: &str = "계정 설정 전, 데모로 실행 중. 눌러서 메인 서버를 설정합니다";

/// The main server a sheet saves (FR-L44.3, L44.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// This computer's server: plain HTTP to the local default.
    Local,
    /// A server over the transport, as the hub pairing or the typed fields give it.
    Peer { peer: String, relay: Option<String> },
    /// No server: back to demo.
    None,
}

impl Choice {
    /// Writes the choice into `prefs`. The three fields are one choice, so each case sets all of
    /// them.
    pub fn apply(&self, prefs: &mut Prefs) {
        let (peer, relay, local) = match self {
            Choice::Local => (None, None, true),
            Choice::Peer { peer, relay } => (Some(peer.clone()), relay.clone(), false),
            Choice::None => (None, None, false),
        };
        prefs.server_peer = peer;
        prefs.server_relay = relay;
        prefs.server_local = local;
    }
}

/// What the app knows about a main server on this computer (FR-L44.3). 연결 is offered only for
/// a server that answered, so the app never starts again into a server that is not there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LocalServer {
    /// Asked, no answer yet.
    #[default]
    Checking,
    Running,
    NotRunning,
}

impl LocalServer {
    pub fn line(self) -> &'static str {
        match self {
            LocalServer::Checking => LOCAL_CHECKING,
            LocalServer::Running => LOCAL_RUNNING,
            LocalServer::NotRunning => LOCAL_NOT_RUNNING,
        }
    }

    pub fn can_connect(self) -> bool {
        self == LocalServer::Running
    }
}

/// Asks the server at `url` whether it is up: `GET /api/health`, which needs no token. Anything
/// but `{"ok": true}` (nothing listening, another program on the port) reads as not running.
pub async fn probe(url: &str) -> LocalServer {
    let Ok(api) = crate::core::api::Api::with_token(url, None) else {
        return LocalServer::NotRunning;
    };
    match api.health().await {
        Ok(health) if health.ok => LocalServer::Running,
        _ => LocalServer::NotRunning,
    }
}

/// Whether 이 컴퓨터의 서버 is offered: only where the server can run beside the app (FR-L44.3).
pub fn local_offered(platform: AppPlatform) -> bool {
    platform == AppPlatform::Desktop
}

/// Whether the app can start itself again (FR-L44.4): the desktop binary can; on Android and iOS
/// the OS starts apps.
pub fn restarts(platform: AppPlatform) -> bool {
    platform == AppPlatform::Desktop
}

/// The account button's accessible name (FR-L44.2). `user` is the owner's name, when known
/// (FR-L44.7).
pub fn button_name(demo: bool, user: Option<&str>, server_line: &str) -> String {
    if demo { DEMO_A11Y.to_string() } else { format!("계정 {}, 메인 서버 {server_line}", shown_name(user)) }
}

/// The phone menu's account row (FR-L44.2).
pub fn menu_label(demo: bool, user: Option<&str>, server: &str) -> String {
    if demo { format!("{DEMO_NAME} ({DEMO_LINE})") } else { format!("{} \u{b7} {server}", shown_name(user)) }
}

// ---- the owner's name (FR-L44.7) ----------------------------------------------------------

/// Where the owner's name goes while it is not known: not read yet, the read failed, or the
/// server has none.
pub const NO_NAME: &str = "이름 없음";
/// 계정: the name field.
pub const NAME_ROW: &str = "이름";
pub const NAME_PLACEHOLDER: &str = "표시할 이름";
pub const NAME_SAVE: &str = "저장";
pub const NAME_HINT: &str = "사이드바와 홈 인사말에 표시됩니다. 메인 서버에 저장됩니다.";
pub const NAME_SAVED: &str = "이름을 저장했습니다.";
pub const NAME_EMPTY: &str = "이름을 입력하세요.";
pub const NAME_TOO_LONG: &str = "이름은 64자까지 쓸 수 있습니다.";
pub const NAME_BAD_CHAR: &str = "이름에 쓸 수 없는 문자가 있습니다.";
pub const NAME_REFUSED: &str = "서버가 이 이름을 받지 않았습니다.";
pub const NAME_FAILED: &str = "이름을 저장하지 못했습니다.";
/// The longest name, in characters: the server's limit (`FR-S20`).
pub const NAME_MAX_CHARS: usize = 64;

/// The owner's name out of the server's answer: trimmed, `None` when absent or blank.
pub fn owner_name(profile: Option<&crate::core::api::OwnerProfile>) -> Option<String> {
    let name = profile?.name.as_deref()?.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// The name as a row shows it: the name, or [`NO_NAME`].
pub fn shown_name(name: Option<&str>) -> &str {
    name.unwrap_or(NO_NAME)
}

/// 홈's greeting: `<name>, <question>`, or the question alone while the name is not known.
pub fn greeting(name: Option<&str>, question: &str) -> String {
    match name {
        Some(n) => format!("{n}, {question}"),
        None => question.to_string(),
    }
}

/// The avatar's letter: the name's first character in upper case; `None` without a name (the
/// avatar then shows the person glyph).
pub fn avatar_letter(name: Option<&str>) -> Option<String> {
    name?.chars().next().map(|c| c.to_uppercase().to_string())
}

/// Why 저장 does not send `typed`, by the server's rule (`FR-S20`): 1 to 64 characters after
/// trimming, no control character. `None` when it may be sent.
pub fn name_problem(typed: &str) -> Option<&'static str> {
    let name = typed.trim();
    if name.is_empty() {
        Some(NAME_EMPTY)
    } else if name.chars().any(char::is_control) {
        Some(NAME_BAD_CHAR)
    } else if name.chars().count() > NAME_MAX_CHARS {
        Some(NAME_TOO_LONG)
    } else {
        None
    }
}

/// The line shown after a choice was saved where the app cannot restart itself.
pub fn reopen_line(choice: &Choice) -> &'static str {
    match choice {
        Choice::None => CLEARED_REOPEN,
        _ => SAVED_REOPEN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-answer HTTP server on a free loopback port.
    async fn answer_once(body: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 2048];
            let _ = socket.read(&mut request).await;
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        });
        url
    }

    /// FR-L44.3: 연결 is offered only for a server that answered its health call.
    #[tokio::test]
    async fn fr_l44_3_a_local_server_is_running_only_when_it_answers() {
        assert_eq!(probe(&answer_once(r#"{"ok":true}"#).await).await, LocalServer::Running);
        assert_eq!(probe(&answer_once(r#"{"ok":false}"#).await).await, LocalServer::NotRunning);
        assert_eq!(probe(&answer_once("not ember").await).await, LocalServer::NotRunning, "another program on the port");
        // Nothing listens: the port of a listener that is gone.
        let gone = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            format!("http://{}", l.local_addr().unwrap())
        };
        assert_eq!(probe(&gone).await, LocalServer::NotRunning);
        assert_eq!(probe("not a url").await, LocalServer::NotRunning);

        assert!(LocalServer::Running.can_connect());
        assert!(!LocalServer::Checking.can_connect() && !LocalServer::NotRunning.can_connect());
        assert_eq!(LocalServer::default(), LocalServer::Checking);
        assert_eq!(
            [LocalServer::Checking.line(), LocalServer::Running.line(), LocalServer::NotRunning.line()],
            [LOCAL_CHECKING, LOCAL_RUNNING, LOCAL_NOT_RUNNING]
        );
    }

    #[test]
    fn fr_l44_3_each_connect_saves_one_whole_choice() {
        let mut p = Prefs { server_peer: Some("old".into()), server_relay: Some("r".into()), ..Prefs::default() };
        Choice::Local.apply(&mut p);
        assert_eq!((p.server_peer.as_deref(), p.server_relay.as_deref(), p.server_local), (None, None, true));
        Choice::Peer { peer: "ab".into(), relay: Some("letify://x".into()) }.apply(&mut p);
        assert_eq!((p.server_peer.as_deref(), p.server_relay.as_deref(), p.server_local), (Some("ab"), Some("letify://x"), false));
        Choice::Peer { peer: "cd".into(), relay: None }.apply(&mut p);
        assert_eq!((p.server_peer.as_deref(), p.server_relay.as_deref(), p.server_local), (Some("cd"), None, false));
    }

    #[test]
    fn fr_l44_5_disconnect_clears_address_relay_and_local() {
        for mut p in [
            Prefs { server_local: true, ..Prefs::default() },
            Prefs { server_peer: Some("ab".into()), server_relay: Some("r".into()), ..Prefs::default() },
        ] {
            Choice::None.apply(&mut p);
            assert_eq!((p.server_peer, p.server_relay, p.server_local), (None, None, false));
        }
    }

    /// The saved choice is what the next start reads (FR-L44.1).
    #[test]
    fn fr_l44_4_a_saved_choice_is_the_next_starts_main_server() {
        use crate::app::config::{main_server, MainServer};
        let next = |p: &Prefs| main_server(None, false, false, p.server_peer.as_deref(), p.server_relay.as_deref(), p.server_local);
        let mut p = Prefs::default();
        assert_eq!(next(&p), Ok(MainServer::Demo));
        Choice::Local.apply(&mut p);
        assert_eq!(next(&p), Ok(MainServer::Http));
        let peer = ember_network::transport::SecretKey::from_bytes([4; 32]).peer_id().to_string();
        Choice::Peer { peer: peer.clone(), relay: None }.apply(&mut p);
        assert!(matches!(next(&p), Ok(MainServer::Transport(s)) if s.addr.peer.to_string() == peer));
        Choice::None.apply(&mut p);
        assert_eq!(next(&p), Ok(MainServer::Demo));
    }

    #[test]
    fn fr_l44_3_the_local_server_and_the_restart_are_desktop_only() {
        assert!(local_offered(AppPlatform::Desktop) && restarts(AppPlatform::Desktop));
        for phone in [AppPlatform::Android, AppPlatform::Ios] {
            assert!(!local_offered(phone) && !restarts(phone));
        }
        assert_eq!(reopen_line(&Choice::Local), SAVED_REOPEN);
        assert_eq!(reopen_line(&Choice::None), CLEARED_REOPEN);
    }

    #[test]
    fn fr_l44_7_the_name_shown_is_the_servers_or_none() {
        use crate::core::api::OwnerProfile;
        let profile = |name: Option<&str>| OwnerProfile { name: name.map(str::to_string), source: Some("set".into()) };
        assert_eq!(owner_name(Some(&profile(Some(" 이름 ")))), Some("이름".to_string()));
        assert_eq!(owner_name(Some(&profile(Some("  ")))), None, "a blank answer is no name");
        assert_eq!(owner_name(Some(&profile(None))), None);
        assert_eq!(owner_name(None), None, "no answer is no name");
        // The server's answer with no name parses.
        let empty: OwnerProfile = serde_json::from_str(r#"{"name":null,"source":null}"#).unwrap();
        assert_eq!(owner_name(Some(&empty)), None);
        let hub: OwnerProfile = serde_json::from_str(r#"{"name":"octocat","source":"hub"}"#).unwrap();
        assert_eq!(owner_name(Some(&hub)).as_deref(), Some("octocat"));

        assert_eq!(shown_name(Some("이름")), "이름");
        assert_eq!(shown_name(None), NO_NAME);
        assert_eq!(greeting(Some("이름"), "무엇을 도와줄까요?"), "이름, 무엇을 도와줄까요?");
        assert_eq!(greeting(None, "무엇을 도와줄까요?"), "무엇을 도와줄까요?");
        assert_eq!(avatar_letter(Some("brew")).as_deref(), Some("B"));
        assert_eq!(avatar_letter(Some("이름")).as_deref(), Some("이"));
        assert_eq!(avatar_letter(None), None);

        assert_eq!(name_problem("  "), Some(NAME_EMPTY));
        assert_eq!(name_problem("a\tb"), Some(NAME_BAD_CHAR));
        assert_eq!(name_problem(&"가".repeat(NAME_MAX_CHARS + 1)), Some(NAME_TOO_LONG));
        assert_eq!(name_problem(&"가".repeat(NAME_MAX_CHARS)), None, "64 characters, not 64 bytes");
        assert_eq!(name_problem(" 이름 "), None);
    }

    #[test]
    fn fr_l44_2_button_and_menu_texts() {
        assert_eq!(button_name(true, Some("BREW"), "x"), DEMO_A11Y);
        assert_eq!(button_name(false, Some("BREW"), "mac-mini \u{b7} 연결됨"), "계정 BREW, 메인 서버 mac-mini \u{b7} 연결됨");
        assert_eq!(button_name(false, None, "mac-mini \u{b7} 연결됨"), "계정 이름 없음, 메인 서버 mac-mini \u{b7} 연결됨");
        assert_eq!(menu_label(true, Some("BREW"), "x"), "계정 설정 (데모로 실행 중)");
        assert_eq!(menu_label(false, Some("BREW"), "mac-mini"), "BREW \u{b7} mac-mini");
        assert_eq!(menu_label(false, None, "mac-mini"), "이름 없음 \u{b7} mac-mini");
    }
}
