//! The pure model of the add-computer sheet (FR-C1 / FR-C2, FR-X9h, D39, #490, #1290). The sheet
//! adds a computer in three ways: with a one-time enrol code (`ui::enrol_flow`), by the peer id the
//! owner types, and by picking one of the darkpyonix.dev account's hub devices. This module holds
//! the device rows (the state pill, the online state, which rows can be added), the cleaning of
//! what the hub returned, the checks of a typed peer id and its addresses, and the fixed Korean
//! sentence for each failure. The sheet takes no secret: no node token and no URL. Linking this
//! server to the hub and approving another device's link code, in the same sheet, are in
//! `ui::hub_link`.

use std::net::SocketAddr;

use crate::core::api::{AddComputerError, AddedComputer, HubCallError, HubDevice};

use crate::app::ui::components::PillTone;

/// Where the sheet is in loading the devices.
#[derive(Debug, Clone, PartialEq)]
pub enum DevicesState {
    Loading,
    Ready(Vec<HubDevice>),
    /// 503: the server runs with the hub off.
    HubOff,
    Failed(String),
}

pub const HUB_OFF: &str = "허브가 꺼져 있어 기기를 불러올 수 없습니다";
pub const NO_DEVICES: &str = "계정에 등록된 기기가 없습니다";
/// Under the list: the honest status of adding a computer (D39).
pub const ENROL_NOTE: &str = "코드를 받은 컴퓨터는 서버 사용자와 같은 권한을 가지므로, 요청이 오면 내용을 확인하고 추가합니다.";

pub const MAX_NAME_CHARS: usize = 64;
pub const MAX_ADDRESS_CHARS: usize = 80;

/// Text from the hub made safe to show: whitespace runs (and line breaks) become one space,
/// control characters and Unicode bidi or format characters (U+202A..202E, U+2066..2069,
/// U+200B..200F, U+FEFF) are dropped, and text over `max` characters is cut to `max` with an
/// ellipsis. The hub is not trusted to send clean text.
pub fn sanitize_device_text(s: &str, max: usize) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            pending_space = true;
            continue;
        }
        let hidden = c.is_control()
            || matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200B}'..='\u{200F}' | '\u{FEFF}');
        if hidden {
            continue;
        }
        if pending_space && !out.is_empty() {
            out.push(' ');
        }
        pending_space = false;
        out.push(c);
    }
    if out.chars().count() > max {
        let cut: String = out.chars().take(max.saturating_sub(1)).collect();
        return format!("{}\u{2026}", cut.trim_end());
    }
    out
}

/// How a device row is described. Every text is already sanitised.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceRow {
    pub endpoint_id: String,
    pub name: String,
    /// Role and app, e.g. `컴퓨터 · ember-node 0.9`; only what the hub said.
    pub kind: String,
    pub pill: (&'static str, PillTone),
    /// 온라인, 오프라인, or 상태 알 수 없음 when the hub did not say.
    pub online: (&'static str, PillTone),
    /// Shown as a sample (demo mode).
    pub sample: bool,
    /// The row offers 컴퓨터로 추가 ([`registrable`]).
    pub registrable: bool,
}

/// The state of one device: 이 서버, 컴퓨터로 등록됨, 허용됨 or 등록 안 됨.
pub fn device_state_pill(d: &HubDevice) -> (&'static str, PillTone) {
    if d.this_server {
        ("이 서버", PillTone::Blue)
    } else if d.computer_id.is_some() {
        ("컴퓨터로 등록됨", PillTone::Green)
    } else if d.allowed {
        ("허용됨", PillTone::Sky)
    } else {
        ("등록 안 됨", PillTone::Grey)
    }
}

/// The online state as the hub reported it.
pub fn online_label(online: Option<bool>) -> (&'static str, PillTone) {
    match online {
        Some(true) => ("온라인", PillTone::Green),
        Some(false) => ("오프라인", PillTone::Grey),
        None => ("상태 알 수 없음", PillTone::Grey),
    }
}

fn role_label(role: &str) -> Option<&'static str> {
    match role {
        "main_server" => Some("서버"),
        "computer" => Some("컴퓨터"),
        "client" => Some("클라이언트"),
        _ => None,
    }
}

/// `역할 · 앱 버전`, leaving out what the hub did not report.
pub fn device_kind(d: &HubDevice) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(r) = role_label(&d.role) {
        parts.push(r.to_string());
    }
    if let Some(a) = d.app.as_ref().filter(|a| !sanitize_device_text(&a.kind, MAX_NAME_CHARS).is_empty()) {
        let kind = sanitize_device_text(&a.kind, MAX_NAME_CHARS);
        let version = sanitize_device_text(&a.version, MAX_NAME_CHARS);
        parts.push(if version.is_empty() { kind } else { format!("{kind} {version}") });
    }
    if parts.is_empty() {
        "종류 알 수 없음".to_string()
    } else {
        parts.join(" \u{b7} ")
    }
}

/// True when the owner can add the device as a computer: it is not this server, no computer is
/// registered for it yet, and it is not a client app (an app runs no node to work on).
pub fn registrable(d: &HubDevice) -> bool {
    !d.this_server && d.computer_id.is_none() && d.role != "client"
}

/// Rows in the hub's order, this server first. The name is cut to 64 characters and the address
/// to 80; a device with no usable name is shown by the first 8 characters of its id.
pub fn device_rows(devices: &[HubDevice], sample: bool) -> Vec<DeviceRow> {
    let mut rows: Vec<DeviceRow> = devices
        .iter()
        .map(|d| {
            let endpoint_id = sanitize_device_text(&d.endpoint_id, MAX_ADDRESS_CHARS);
            let name = sanitize_device_text(&d.name, MAX_NAME_CHARS);
            DeviceRow {
                name: if name.is_empty() { endpoint_id.chars().take(8).collect() } else { name },
                endpoint_id,
                kind: device_kind(d),
                pill: device_state_pill(d),
                online: online_label(d.online),
                sample,
                registrable: registrable(d),
            }
        })
        .collect();
    rows.sort_by_key(|r| r.pill.0 != "이 서버");
    rows
}

/// The fixed sentence for a failed device list.
pub fn list_error_text(status: Option<u16>) -> &'static str {
    match status {
        Some(s) if s >= 500 => "서버가 기기 목록을 불러오지 못했습니다. 잠시 뒤 다시 시도하세요",
        _ => "기기 목록을 불러오지 못했습니다. 연결을 확인하고 다시 시도하세요",
    }
}

/// The list state of a finished `hub_devices()` call.
pub fn devices_state(r: Result<Vec<HubDevice>, HubCallError>) -> DevicesState {
    match r {
        Ok(v) => DevicesState::Ready(v),
        Err(HubCallError::Off) => DevicesState::HubOff,
        Err(e) => DevicesState::Failed(list_error_text(e.status()).to_string()),
    }
}

/// Sample devices for the demo, shown marked 예시.
pub fn demo_devices() -> Vec<HubDevice> {
    vec![
        HubDevice { endpoint_id: "demo-server".into(), name: "이 서버".into(), role: "main_server".into(), online: Some(true), this_server: true, allowed: true, ..Default::default() },
        HubDevice { endpoint_id: "demo-lab".into(), name: "연구실 컴퓨터".into(), role: "computer".into(), online: Some(true), ..Default::default() },
    ]
}

// ---- adding by peer id or from the hub (FR-C2, FR-X9h, #1290) ------------------------------

/// The list's second way in: a computer whose peer id the owner has.
pub const NEW_BY_PEER: &str = "peer id로 추가";
/// The heading over the account's devices.
pub const HUB_SECTION: &str = "darkpyonix.dev 계정의 기기";
/// The button of a device row that can be added.
pub const HUB_ADD: &str = "컴퓨터로 추가";
pub const PEER_LABEL: &str = "노드의 peer id";
pub const PEER_PLACEHOLDER: &str = "16진수 64자";
pub const PEER_HELP: &str = "노드가 시작할 때 출력하는 ember node peer id 값입니다. 노드의 allowed-peers에 이 서버의 peer id가 있어야 작업을 받습니다";
pub const ADDRS_LABEL: &str = "전송 주소 (선택)";
pub const ADDRS_PLACEHOLDER: &str = "예: 192.168.0.20:7000";
pub const ADDRS_HELP: &str = "허브 없이 찾아야 할 때 노드가 출력한 direct 주소를 IP:포트로 넣습니다. 여러 개는 쉼표로 구분합니다";
pub const PEER_EMPTY: &str = "peer id를 입력하세요";
pub const PEER_BAD: &str = "peer id는 16진수 64자입니다. 노드가 출력한 값을 그대로 입력하세요";
pub const ADDR_BAD: &str = "주소는 IP:포트 형식으로 입력합니다 (예: 192.168.0.20:7000)";
pub const ADDR_TOO_MANY: &str = "주소는 8개까지 넣을 수 있습니다";
pub const HUB_PICK_LINE: &str = "이 기기를 컴퓨터로 추가합니다. 주소는 서버가 허브에서 찾으므로 입력하지 않습니다";
pub const HUB_NAME_HELP: &str = "비워 두면 허브에 등록된 이름이 그대로 쓰입니다";
pub const ADD_LABEL: &str = "추가";
pub const ADDING_LABEL: &str = "추가하는 중";
/// An added computer, by peer id or from the hub.
pub const ADDED_LINE: &str = "컴퓨터가 추가되었습니다";
pub const ADDED_NEXT: &str = "이제 프로젝트의 컴퓨터 목록에서 고를 수 있습니다";

pub const ADD_HUB_OFF: &str = "허브가 꺼져 있어 계정의 기기를 추가할 수 없습니다";
pub const ADD_TRANSPORT_OFF: &str = "이 서버는 전송 계층이 꺼져 있어 컴퓨터를 추가할 수 없습니다. 서버를 EMBER_TRANSPORT=1로 시작하세요";
pub const ADD_ALREADY_REGISTERED: &str = "이 peer id의 컴퓨터가 이미 등록되어 있습니다. 컴퓨터 목록을 확인하세요";
pub const ADD_NAME_TAKEN: &str = "같은 이름의 컴퓨터가 이미 있습니다. 다른 이름을 입력하세요";
pub const ADD_BAD_PEER: &str = "서버가 이 peer id를 기기 키로 읽지 못했습니다. 노드가 출력한 peer id를 확인하세요";
pub const ADD_UNKNOWN_DEVICE: &str = "이 기기는 darkpyonix.dev 계정에 없습니다. 기기 목록을 다시 불러오세요";
pub const ADD_HUB_NOT_LINKED: &str = "이 서버가 darkpyonix.dev 계정에 연결되어 있지 않습니다. 서버의 허브 연결을 확인하세요";
pub const ADD_HUB_UNREACHABLE: &str = "허브에 연결하지 못했습니다. 잠시 뒤 다시 시도하세요";
pub const ADD_OWNER_NEEDED: &str = "컴퓨터 추가에는 소유자 확인이 필요합니다. 확인한 뒤 다시 시도하세요";
pub const ADD_SCOPE_DENIED: &str = "이 기기에는 컴퓨터를 추가할 권한이 없습니다";
pub const ADD_SERVER_FAILED: &str = "서버가 컴퓨터를 추가하지 못했습니다. 잠시 뒤 다시 시도하세요";
pub const ADD_FAILED: &str = "컴퓨터를 추가하지 못했습니다. 연결을 확인하고 다시 시도하세요";

/// Every sentence of the peer-id and hub ways, for the NFR-L4 ending check.
pub const ADD_STRINGS: &[&str] = &[
    HUB_OFF, NO_DEVICES, ENROL_NOTE, PEER_HELP, ADDRS_HELP, PEER_EMPTY, PEER_BAD, ADDR_BAD, ADDR_TOO_MANY,
    HUB_PICK_LINE, HUB_NAME_HELP, ADDED_LINE, ADDED_NEXT, ADD_HUB_OFF, ADD_TRANSPORT_OFF, ADD_ALREADY_REGISTERED,
    ADD_NAME_TAKEN, ADD_BAD_PEER, ADD_UNKNOWN_DEVICE, ADD_HUB_NOT_LINKED, ADD_HUB_UNREACHABLE, ADD_OWNER_NEEDED,
    ADD_SCOPE_DENIED, ADD_SERVER_FAILED, ADD_FAILED,
];

/// The server's limit on transport addresses per computer.
pub const MAX_ADDRS: usize = 8;

/// The step of a peer-id or hub add. `None` in the sheet is the list (or the code flow).
#[derive(Debug, Clone, PartialEq)]
pub enum DirectView {
    /// The peer-id form: name, peer id, optional addresses.
    PeerEntry,
    /// A hub device the owner picked; the name field is optional.
    HubPick { endpoint_id: String, hub_name: String },
    /// The computer is in the list now.
    Added { name: String },
}

/// The hub-pick step of a row the owner picked.
pub fn hub_pick(row: &DeviceRow) -> DirectView {
    DirectView::HubPick { endpoint_id: row.endpoint_id.clone(), hub_name: row.name.clone() }
}

/// A typed peer id, cleaned: whitespace anywhere (a wrapped paste) is dropped and hex is lowered.
/// It must be 64 hex characters, the form `ember-node` prints.
pub fn validate_peer_id(input: &str) -> Result<String, &'static str> {
    let t: String = input.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
    if t.is_empty() {
        Err(PEER_EMPTY)
    } else if t.len() != 64 || !t.chars().all(|c| c.is_ascii_hexdigit()) {
        Err(PEER_BAD)
    } else {
        Ok(t)
    }
}

/// The optional addresses: `ip:port` (an IPv6 address in brackets), separated by commas or
/// spaces, port not 0, at most [`MAX_ADDRS`] after repeats are dropped. Empty is no address.
pub fn parse_addrs(input: &str) -> Result<Vec<String>, &'static str> {
    let mut out: Vec<String> = Vec::new();
    for part in input.split(|c: char| c == ',' || c.is_whitespace()).filter(|p| !p.is_empty()) {
        let a: SocketAddr = part.parse().map_err(|_| ADDR_BAD)?;
        if a.port() == 0 {
            return Err(ADDR_BAD);
        }
        let a = a.to_string();
        if !out.contains(&a) {
            out.push(a);
        }
    }
    if out.len() > MAX_ADDRS {
        return Err(ADDR_TOO_MANY);
    }
    Ok(out)
}

/// What the peer-id form sends.
#[derive(Debug, Clone, PartialEq)]
pub struct PeerRequest {
    pub name: String,
    pub peer: String,
    pub addrs: Vec<String>,
}

/// The peer-id form checked as a whole: the name, then the peer id, then the addresses; the first
/// problem is the one shown.
pub fn peer_request(name: &str, peer: &str, addrs: &str) -> Result<PeerRequest, &'static str> {
    let name = crate::app::ui::enrol_flow::validate_name(name)?;
    let peer = validate_peer_id(peer)?;
    let addrs = parse_addrs(addrs)?;
    Ok(PeerRequest { name, peer, addrs })
}

/// The name of a hub pick: empty keeps the hub's name (`None`), else a valid name.
pub fn hub_pick_name(input: &str) -> Result<Option<String>, &'static str> {
    if input.trim().is_empty() {
        Ok(None)
    } else {
        crate::app::ui::enrol_flow::validate_name(input).map(Some)
    }
}

/// The fixed sentence for a refused or failed add.
pub fn add_error_text(e: &AddComputerError) -> &'static str {
    match e {
        AddComputerError::HubOff => ADD_HUB_OFF,
        AddComputerError::TransportOff => ADD_TRANSPORT_OFF,
        AddComputerError::AlreadyRegistered => ADD_ALREADY_REGISTERED,
        AddComputerError::NameTaken => ADD_NAME_TAKEN,
        AddComputerError::BadPeer => ADD_BAD_PEER,
        AddComputerError::UnknownDevice => ADD_UNKNOWN_DEVICE,
        AddComputerError::HubNotLinked => ADD_HUB_NOT_LINKED,
        AddComputerError::HubUnreachable => ADD_HUB_UNREACHABLE,
        AddComputerError::Api(a) if a.is_owner_required() => ADD_OWNER_NEEDED,
        AddComputerError::Api(a) if a.is_scope_denied() => ADD_SCOPE_DENIED,
        AddComputerError::Api(a) if matches!(a.status(), Some(s) if s >= 500) => ADD_SERVER_FAILED,
        AddComputerError::Api(_) => ADD_FAILED,
    }
}

/// The notice to post when the failure asks for owner presence: the error itself, which the
/// notice reads as the owner sentence and which opens the owner claim. `None` for any other
/// failure.
pub fn add_owner_notice(e: &AddComputerError) -> Option<String> {
    match e {
        AddComputerError::Api(a) if a.is_owner_required() => Some(a.to_string()),
        _ => None,
    }
}

/// The view after an add answered: the added computer by the name the server gave it (cleaned;
/// `fallback` when it sent none), or the sentence for the failure.
pub fn add_answer(r: &Result<AddedComputer, AddComputerError>, fallback: &str) -> Result<DirectView, &'static str> {
    match r {
        Ok(c) => {
            let name = sanitize_device_text(&c.name, MAX_NAME_CHARS);
            Ok(DirectView::Added { name: if name.is_empty() { fallback.to_string() } else { name } })
        }
        Err(e) => Err(add_error_text(e)),
    }
}

/// What a capture asks of the add-computer sheet (review-capture builds only).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewMode {
    Off,
    /// `EMBER_CR_PROJECT_SHEET=add-computer`: the sheet open with sample devices.
    List,
    /// `EMBER_CR_PROJECT_SHEET=add-peer`: the peer-id form.
    Peer,
    /// `EMBER_CR_PROJECT_SHEET=add-hub`: a sample hub device picked.
    HubPick,
    /// `EMBER_CR_PROJECT_SHEET=add-hub-link`: linking the server, the sample code waiting.
    HubLink,
    /// `EMBER_CR_PROJECT_SHEET=add-hub-approve`: a sample device asking with a link code.
    HubApprove,
}

/// Decides the review mode from the env value and the debug flag; a release build is always
/// `Off`, so the hook cannot open a sheet or skip the server for a user.
pub fn review_mode(sheet: Option<&str>, debug: bool) -> ReviewMode {
    match (debug, sheet) {
        (true, Some("add-computer")) => ReviewMode::List,
        (true, Some("add-peer")) => ReviewMode::Peer,
        (true, Some("add-hub")) => ReviewMode::HubPick,
        (true, Some("add-hub-link")) => ReviewMode::HubLink,
        (true, Some("add-hub-approve")) => ReviewMode::HubApprove,
        _ => ReviewMode::Off,
    }
}

/// The sample hub pick of the review hook and the demo: the sample computer of [`demo_devices`].
pub fn demo_hub_pick() -> DirectView {
    let rows = device_rows(&demo_devices(), true);
    rows.iter().find(|r| r.registrable).map(hub_pick).expect("the demo devices hold a computer")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::api::HubDeviceApp;

    fn dev(id: &str) -> HubDevice {
        HubDevice { endpoint_id: id.into(), name: id.into(), ..Default::default() }
    }

    #[test]
    fn fr_c2_device_text_is_sanitised_and_capped() {
        assert_eq!(sanitize_device_text("a\u{0}b\u{7}c\u{1b}[31m", 64), "abc[31m");
        assert_eq!(sanitize_device_text("  lab \n\t  pc  ", 64), "lab pc");
        assert_eq!(sanitize_device_text("evil\u{202E}txt.exe\u{2066}x\u{2069}\u{200B}\u{FEFF}\u{200F}", 64), "eviltxt.exex");
        assert_eq!(sanitize_device_text("\u{202E}\u{200B}", 64), "");
        assert_eq!(sanitize_device_text("가나다", 64), "가나다");
        let long = "가".repeat(100);
        let cut = sanitize_device_text(&long, MAX_NAME_CHARS);
        assert_eq!(cut.chars().count(), 64);
        assert!(cut.ends_with('\u{2026}'));
        assert_eq!(sanitize_device_text(&"a".repeat(64), 64), "a".repeat(64));
        assert_eq!(sanitize_device_text(&"b".repeat(200), MAX_ADDRESS_CHARS).chars().count(), 80);
        // Empty names become the short id; hidden characters in the id are dropped too.
        let nameless = HubDevice { name: "\u{202E} \n".into(), ..dev("0123\u{200B}456789") };
        let rows = device_rows(&[nameless], false);
        assert_eq!(rows[0].name, "01234567");
        assert_eq!(rows[0].endpoint_id, "0123456789");
        let big = HubDevice { name: "n".repeat(500), ..dev(&"i".repeat(500)) };
        let rows = device_rows(&[big], false);
        assert_eq!((rows[0].name.chars().count(), rows[0].endpoint_id.chars().count()), (64, 80));
    }

    #[test]
    fn fr_c2_add_computer_state_pill_by_device() {
        let mut d = dev("a");
        assert_eq!(device_state_pill(&d).0, "등록 안 됨");
        d.allowed = true;
        assert_eq!(device_state_pill(&d).0, "허용됨");
        d.computer_id = Some("a".into());
        assert_eq!(device_state_pill(&d).0, "컴퓨터로 등록됨");
        d.this_server = true;
        assert_eq!(device_state_pill(&d).0, "이 서버");
    }

    #[test]
    fn fr_c2_add_computer_online_state_is_shown_only_as_reported() {
        assert_eq!(online_label(Some(true)).0, "온라인");
        assert_eq!(online_label(Some(false)).0, "오프라인");
        assert_eq!(online_label(None).0, "상태 알 수 없음");
        let rows = device_rows(&[dev("a")], false);
        assert_eq!(rows[0].online.0, "상태 알 수 없음");
    }

    #[test]
    fn fr_c2_add_computer_rows_put_this_server_first_and_mark_samples() {
        let mut me = dev("me");
        me.this_server = true;
        let mut reg = dev("reg");
        reg.computer_id = Some("reg".into());
        let free = HubDevice { name: " ".into(), ..dev("0123456789") };
        let rows = device_rows(&[free, reg, me], false);
        assert_eq!(rows[0].endpoint_id, "me");
        // The sort is stable: this server first, then the input order (free, reg).
        assert_eq!(rows[1].endpoint_id, "0123456789");
        assert_eq!(rows[1].name, "01234567");
        assert!(rows.iter().all(|r| !r.sample));
        assert!(device_rows(&[dev("x")], true)[0].sample);
    }

    #[test]
    fn fr_c2_add_computer_kind_line_has_only_what_the_hub_said() {
        let mut d = dev("a");
        assert_eq!(device_kind(&d), "종류 알 수 없음");
        d.role = "computer".into();
        d.app = Some(HubDeviceApp { kind: "ember-node".into(), version: "0.9".into() });
        assert_eq!(device_kind(&d), "컴퓨터 \u{b7} ember-node 0.9");
        d.app = Some(HubDeviceApp { kind: "ember\u{202E}-node".into(), version: String::new() });
        assert_eq!(device_kind(&d), "컴퓨터 \u{b7} ember-node");
    }

    #[test]
    fn fr_c2_add_computer_list_states_are_honest() {
        assert_eq!(devices_state(Err(HubCallError::Off)), DevicesState::HubOff);
        assert_eq!(devices_state(Ok(vec![])), DevicesState::Ready(vec![]));
        match devices_state(Err(HubCallError::Api(crate::core::api::ApiError::Peer("raw text".into())))) {
            DevicesState::Failed(m) => assert!(!m.contains("raw text")),
            other => panic!("{other:?}"),
        }
        assert_ne!(list_error_text(Some(500)), list_error_text(None));
        assert!(ENROL_NOTE.contains("확인") && !ENROL_NOTE.contains("준비 중"));
    }

    #[test]
    fn fr_c2_add_computer_review_hook_is_debug_only() {
        assert_eq!(review_mode(Some("add-computer"), true), ReviewMode::List);
        assert_eq!(review_mode(Some("add-computer"), false), ReviewMode::Off);
        assert_eq!(review_mode(Some("add-peer"), true), ReviewMode::Peer);
        assert_eq!(review_mode(Some("add-hub"), true), ReviewMode::HubPick);
        assert_eq!(review_mode(Some("add-peer"), false), ReviewMode::Off);
        assert_eq!(review_mode(Some("add-hub"), false), ReviewMode::Off);
        assert_eq!(review_mode(Some("add-hub-link"), true), ReviewMode::HubLink);
        assert_eq!(review_mode(Some("add-hub-approve"), true), ReviewMode::HubApprove);
        assert_eq!(review_mode(Some("add-hub-link"), false), ReviewMode::Off);
        assert_eq!(review_mode(Some("add-hub-approve"), false), ReviewMode::Off);
        assert_eq!(review_mode(Some("settings"), true), ReviewMode::Off);
        assert_eq!(review_mode(None, true), ReviewMode::Off);
    }

    #[test]
    fn fr_c2_add_computer_demo_devices_include_this_server_and_a_computer() {
        let rows = device_rows(&demo_devices(), true);
        assert_eq!(rows[0].pill.0, "이 서버");
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.sample && r.online.0 == "온라인"));
    }

    const PEER: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn fr_c2_owner_adds_a_computer_by_peer_id() {
        // A wrapped or upper-case paste is cleaned to the form the server reads.
        let wrapped = format!("  {}\n{}  ", PEER[..40].to_ascii_uppercase(), &PEER[40..]);
        assert_eq!(validate_peer_id(&wrapped), Ok(PEER.to_string()));
        assert_eq!(validate_peer_id(" \n"), Err(PEER_EMPTY));
        assert_eq!(validate_peer_id(&PEER[..63]), Err(PEER_BAD));
        assert_eq!(validate_peer_id(&format!("{PEER}0")), Err(PEER_BAD));
        assert_eq!(validate_peer_id(&format!("{}g", &PEER[..63])), Err(PEER_BAD));
        assert_eq!(validate_peer_id(&format!("{PEER}@192.168.0.20:7000")), Err(PEER_BAD));

        // Addresses are optional; commas and spaces separate them; repeats count once.
        assert_eq!(parse_addrs("  "), Ok(vec![]));
        assert_eq!(
            parse_addrs("192.168.0.20:7000, [fe80::1]:7000 192.168.0.20:7000"),
            Ok(vec!["192.168.0.20:7000".to_string(), "[fe80::1]:7000".to_string()])
        );
        assert_eq!(parse_addrs("lab.local:7000"), Err(ADDR_BAD));
        assert_eq!(parse_addrs("192.168.0.20"), Err(ADDR_BAD));
        assert_eq!(parse_addrs("http://192.168.0.20:7000"), Err(ADDR_BAD));
        assert_eq!(parse_addrs("192.168.0.20:0"), Err(ADDR_BAD));
        let nine: Vec<String> = (1..=9).map(|i| format!("10.0.0.{i}:7000")).collect();
        assert_eq!(parse_addrs(&nine.join(",")), Err(ADDR_TOO_MANY));
        assert_eq!(parse_addrs(&nine[..8].join(",")).map(|v| v.len()), Ok(8));

        // The form as a whole: name first, then the peer id, then the addresses.
        assert_eq!(
            peer_request(" 연구실 ", PEER, "192.168.0.20:7000"),
            Ok(PeerRequest { name: "연구실".into(), peer: PEER.into(), addrs: vec!["192.168.0.20:7000".into()] })
        );
        assert_eq!(peer_request("", "x", "y"), Err(crate::app::ui::enrol_flow::NAME_EMPTY));
        assert_eq!(peer_request("lab", "x", "y"), Err(PEER_BAD));
        assert_eq!(peer_request("lab", PEER, "y"), Err(ADDR_BAD));

        // The answer: the computer by the server's name, which ends the step.
        let ok: Result<AddedComputer, AddComputerError> = Ok(AddedComputer { id: "c1".into(), name: "lab\u{202E}".into() });
        assert_eq!(add_answer(&ok, "typed"), Ok(DirectView::Added { name: "lab".into() }));
        let nameless: Result<AddedComputer, AddComputerError> = Ok(AddedComputer { id: "c1".into(), name: String::new() });
        assert_eq!(add_answer(&nameless, "typed"), Ok(DirectView::Added { name: "typed".into() }));
    }

    #[test]
    fn fr_c2_owner_registers_a_hub_device() {
        let mut free = dev("free");
        free.role = "computer".into();
        assert!(registrable(&free));
        let mut unknown_role = dev("u");
        unknown_role.allowed = true;
        assert!(registrable(&unknown_role));
        let mut me = dev("me");
        me.this_server = true;
        assert!(!registrable(&me));
        let mut taken = dev("taken");
        taken.computer_id = Some("c1".into());
        assert!(!registrable(&taken));
        let mut app = dev("phone");
        app.role = "client".into();
        assert!(!registrable(&app));
        let rows = device_rows(&[me, taken, app, free], false);
        assert_eq!(rows.iter().filter(|r| r.registrable).map(|r| r.endpoint_id.as_str()).collect::<Vec<_>>(), ["free"]);

        // Picking a row carries its id and the hub's (cleaned) name; an empty name keeps it.
        let row = rows.iter().find(|r| r.registrable).unwrap();
        assert_eq!(hub_pick(row), DirectView::HubPick { endpoint_id: "free".into(), hub_name: "free".into() });
        assert_eq!(hub_pick_name("  "), Ok(None));
        assert_eq!(hub_pick_name(" gpu box "), Ok(Some("gpu box".into())));
        assert_eq!(hub_pick_name(&"n".repeat(65)), Err(crate::app::ui::enrol_flow::NAME_TOO_LONG));

        // The demo picks its sample computer and never this server.
        match demo_hub_pick() {
            DirectView::HubPick { endpoint_id, hub_name } => assert_eq!((endpoint_id.as_str(), hub_name.as_str()), ("demo-lab", "연구실 컴퓨터")),
            v => panic!("{v:?}"),
        }
    }

    #[test]
    fn fr_c2_add_computer_refusals_read_as_sentences() {
        use crate::core::api::ApiError;
        let st = |status: u16, code: Option<&str>| ApiError::Status { status, message: "server words".into(), code: code.map(str::to_string) };
        // Unknown peer: a peer id the server cannot read, or a hub device not in the account.
        assert_eq!(add_error_text(&AddComputerError::BadPeer), ADD_BAD_PEER);
        assert_eq!(add_error_text(&AddComputerError::UnknownDevice), ADD_UNKNOWN_DEVICE);
        // Already registered, and hub off.
        assert_eq!(add_error_text(&AddComputerError::AlreadyRegistered), ADD_ALREADY_REGISTERED);
        assert_eq!(add_error_text(&AddComputerError::HubOff), ADD_HUB_OFF);
        assert_eq!(add_error_text(&AddComputerError::from(st(400, Some("peer_already_registered")))), ADD_ALREADY_REGISTERED);
        assert_eq!(add_error_text(&AddComputerError::from(st(503, None))), ADD_HUB_OFF);
        assert_eq!(add_error_text(&AddComputerError::from(st(422, None))), ADD_BAD_PEER);
        assert_eq!(add_error_text(&AddComputerError::from(st(404, None))), ADD_UNKNOWN_DEVICE);
        assert_eq!(add_error_text(&AddComputerError::TransportOff), ADD_TRANSPORT_OFF);
        assert_eq!(add_error_text(&AddComputerError::NameTaken), ADD_NAME_TAKEN);
        assert_eq!(add_error_text(&AddComputerError::HubNotLinked), ADD_HUB_NOT_LINKED);
        assert_eq!(add_error_text(&AddComputerError::HubUnreachable), ADD_HUB_UNREACHABLE);
        let owner = AddComputerError::from(st(403, Some("owner_required")));
        assert_eq!(add_error_text(&owner), ADD_OWNER_NEEDED);
        assert!(add_owner_notice(&owner).is_some());
        assert_eq!(add_owner_notice(&AddComputerError::AlreadyRegistered), None);
        assert_eq!(add_error_text(&AddComputerError::from(st(403, Some("scope_denied")))), ADD_SCOPE_DENIED);
        assert_eq!(add_error_text(&AddComputerError::from(st(500, None))), ADD_SERVER_FAILED);
        assert_eq!(add_error_text(&AddComputerError::from(st(400, None))), ADD_FAILED);
        assert_eq!(add_error_text(&AddComputerError::Api(ApiError::Peer("raw".into()))), ADD_FAILED);
        let failed: Result<AddedComputer, AddComputerError> = Err(AddComputerError::AlreadyRegistered);
        assert_eq!(add_answer(&failed, "lab"), Err(ADD_ALREADY_REGISTERED));
        // No sentence carries the server's own words.
        for s in ADD_STRINGS {
            assert!(!s.contains("server words"));
        }
    }

    #[test]
    fn fr_c2_add_computer_sentences_follow_nfr_l4() {
        for s in ADD_STRINGS {
            let t = s.trim();
            assert!(!t.contains('\u{2014}'), "{t}");
            assert!(!t.contains("curl"), "{t}");
            assert!(
                !t.ends_with('다') || t.ends_with("입니다") || t.ends_with("합니다") || t.ends_with("습니다") || t.ends_with("됩니다"),
                "{t}"
            );
        }
    }
}
