//! The pure model of linking this server to the darkpyonix.dev hub and approving another device's
//! link code, in the add-computer sheet (FR-C2, FR-N2, #1290). The sheet reads the server's
//! registration (`GET /api/hub`), starts a link (`POST /api/hub/link`: the code and the address
//! the owner opens in a signed-in browser), follows it until the server is registered, and looks
//! up and decides a code another device shows (`/api/hub/link-codes/{code}`). This module holds
//! the registration states, the waiting link, the code check, who is asking, and the fixed Korean
//! sentence for each refusal. What the hub sends is cleaned before it is shown, and the server's
//! own text never reaches the screen.

use crate::app::ui::add_computer::{sanitize_device_text, MAX_NAME_CHARS};
use crate::app::ui::components::PillTone;
use crate::core::api::{HubLinkError, HubLinkStatus, HubPendingLink, LinkCodeRequest};

/// The letters a hub user code is made of (no vowels, so no words): 8 of them, shown as
/// `XXXX-XXXX`.
pub const CODE_LETTERS: &str = "BCDFGHJKLMNPQRSTVWXZ";
/// The longest approval address shown; a longer one is cut (it is never built by the app).
pub const MAX_URL_CHARS: usize = 512;

// ---- the registration, above the device list ----------------------------------------------

pub const LINK_SECTION: &str = "이 서버의 허브 연결";
pub const LINK_BUTTON: &str = "허브에 서버 연결";
pub const SHOW_CODE: &str = "코드 보기";
pub const APPROVE_BUTTON: &str = "연결 코드 승인";
pub const LINK_LOADING: &str = "허브 연결 상태를 불러오는 중입니다";
pub const LINK_OFF_LINE: &str = "허브가 꺼져 있습니다. 허브를 쓰려면 서버를 EMBER_TRANSPORT=1로 시작하고 EMBER_HUB_URL을 off로 두지 않아야 합니다";
pub const NOT_LINKED_LINE: &str = "이 서버는 darkpyonix.dev 계정에 연결되어 있지 않습니다. 연결하면 계정의 기기를 주소 없이 컴퓨터로 추가할 수 있습니다";
pub const LINKED_STATE: &str = "darkpyonix.dev 계정에 연결되어 있습니다";
pub const WAITING_STATE: &str = "연결 승인을 기다리는 중입니다. 코드 보기에서 코드와 승인 주소를 확인합니다";
pub const REVOKED_LINE: &str = "허브에서 이 서버가 제거되었습니다. darkpyonix.dev에서 이 서버를 다시 허용한 뒤 다시 연결합니다";
pub const LINK_ENDED: &str = "지난 연결이 완료되지 않았습니다. 코드가 거부되었거나 만료되었을 수 있으니 다시 연결하세요";
pub const STATE_FAILED: &str = "허브 연결 상태를 불러오지 못했습니다. 연결을 확인하고 다시 시도하세요";

// ---- linking ------------------------------------------------------------------------------

pub const LINK_NAME_LABEL: &str = "허브에 표시할 서버 이름 (선택)";
pub const LINK_NAME_PLACEHOLDER: &str = "예: 집 서버";
pub const LINK_NAME_HELP: &str = "비워 두면 서버가 컴퓨터 이름으로 정합니다";
pub const LINK_START: &str = "연결 시작";
pub const LINK_STARTING: &str = "연결하는 중";
pub const LINK_WAITING_LINE: &str = "darkpyonix.dev에 GitHub로 로그인한 브라우저에서 아래 승인 주소를 열고 이 코드를 승인하면 연결됩니다. 서버는 승인을 기다리는 중입니다";
pub const CODE_LABEL: &str = "사용자 코드";
pub const URL_LABEL: &str = "승인 주소";
pub const COPY_URL: &str = "주소 복사";
pub const LINK_KEEPS_WAITING: &str = "이 창을 닫아도 서버는 계속 기다리며, 다시 열면 같은 코드가 표시됩니다";
pub const LINK_CANCEL: &str = "연결 취소";
/// After the line of a link whose account the server could not ask yet.
pub const ACCOUNT_UNKNOWN: &str = "어느 계정인지는 아직 확인하지 못했습니다";
pub const UNLINK: &str = "연결 끊기";
pub const UNLINKING: &str = "끊는 중";
pub const UNLINK_KEEP: &str = "취소";
pub const UNLINK_LINE: &str = "이 서버를 아래 계정에서 뺍니다";
pub const UNLINK_NOTE: &str = "이 계정의 기기 목록에 있어 들어오던 기기는 더 이상 들어오지 못합니다. 직접 추가한 기기와 컴퓨터는 남습니다. 이 서버를 허브에 다시 연결하려면 이 계정으로 darkpyonix.dev에서 먼저 다시 허용해야 합니다";
pub const UNLINKED_LINE: &str = "서버를 계정에서 뺐습니다";
pub const LINKED_LINE: &str = "서버가 darkpyonix.dev 계정에 연결되었습니다";
pub const LINKED_NEXT: &str = "이제 계정의 기기를 컴퓨터로 추가하고, 다른 기기의 연결 코드를 승인할 수 있습니다";
pub const LINK_EXPIRED: &str = "승인되기 전에 코드가 만료되었습니다. 다시 연결하세요";
pub const LINK_CANCELLED: &str = "연결을 취소했습니다";
pub const RELINK: &str = "다시 연결";
pub const BACK_TO_LIST: &str = "목록으로";

// ---- approving a code ---------------------------------------------------------------------

pub const CODE_ENTRY_LABEL: &str = "기기에 표시된 연결 코드";
pub const CODE_PLACEHOLDER: &str = "예: BCDF-GHJK";
pub const CODE_HELP: &str = "컴퓨터의 ember-node hub register나 다른 앱의 허브 등록이 보여 주는 8자 코드입니다. 대시와 대소문자는 구분하지 않습니다";
pub const CODE_EMPTY: &str = "코드를 입력하세요";
pub const CODE_BAD: &str = "코드는 영문자 8자입니다 (예: BCDF-GHJK). 기기에 표시된 코드를 확인하세요";
pub const LOOKUP: &str = "확인";
pub const LOOKING_UP: &str = "확인하는 중";
pub const REQUEST_LINE: &str = "이 기기가 darkpyonix.dev 계정에 들어오려고 합니다. 직접 시작한 요청인지 확인한 뒤 승인하세요";
pub const NAME_KEY: &str = "이름";
pub const ROLE_KEY: &str = "역할";
pub const ID_KEY: &str = "기기 id";
pub const CODE_KEY: &str = "코드";
pub const MAIN_SERVER_NOTE: &str = "서버 역할을 요청한 코드는 darkpyonix.dev에 로그인한 브라우저에서만 승인할 수 있습니다. 여기서는 거부만 할 수 있습니다";
pub const APPROVE: &str = "승인";
pub const REFUSE: &str = "거부";
pub const DECIDING: &str = "보내는 중";
pub const APPROVED_LINE: &str = "승인했습니다. 기기가 곧 계정에 등록됩니다";
pub const APPROVED_NEXT: &str = "컴퓨터라면 등록이 끝난 뒤 계정의 기기 목록에서 컴퓨터로 추가할 수 있습니다";
pub const REFUSED_LINE: &str = "거부했습니다. 이 코드로는 계정에 들어올 수 없습니다";
pub const ANOTHER_CODE: &str = "다른 코드 승인";

// ---- refusals -----------------------------------------------------------------------------

pub const ERR_HUB_OFF: &str = "허브가 꺼져 있어 허브에 연결할 수 없습니다. 서버를 EMBER_TRANSPORT=1로 시작해야 합니다";
pub const ERR_ALREADY_LINKED: &str = "이 서버는 이미 darkpyonix.dev 계정에 연결되어 있습니다";
pub const ERR_READMIT: &str = "허브가 이 서버의 키를 이미 알고 있습니다. 허브에서 제거된 서버라면 darkpyonix.dev에서 다시 허용한 뒤 15분 안에 다시 연결하세요";
pub const ERR_NOT_LINKED: &str = "이 서버가 darkpyonix.dev 계정에 연결되어 있지 않아 코드를 승인할 수 없습니다. 먼저 서버를 연결하세요";
pub const ERR_REVOKED: &str = "허브에서 이 서버가 제거되었습니다. darkpyonix.dev에서 다시 허용한 뒤 서버를 다시 연결하세요";
pub const ERR_CODE_NOT_FOUND: &str = "코드를 찾지 못했습니다. 만료되었거나 이미 처리된 코드입니다. 기기에 표시된 코드를 확인하세요";
pub const ERR_LOCAL_ONLY: &str = "이 연결에서는 허브 연결과 코드 승인을 할 수 없습니다. 서버 컴퓨터에서 실행한 앱에서 다시 시도하세요";
pub const ERR_BROWSER: &str = "이 코드는 darkpyonix.dev에 로그인한 브라우저에서 승인해야 합니다";
pub const ERR_RATE_LIMITED: &str = "허브 요청이 너무 많습니다. 잠시 뒤 다시 시도하세요";
pub const ERR_HUB_UNREACHABLE: &str = "허브에 연결하지 못했습니다. 잠시 뒤 다시 시도하세요";
pub const ERR_OWNER_NEEDED: &str = "허브 연결과 코드 승인에는 소유자 확인이 필요합니다. 확인한 뒤 다시 시도하세요";
pub const ERR_SCOPE_DENIED: &str = "이 기기에는 허브 연결을 바꿀 권한이 없습니다";
pub const ERR_SERVER_FAILED: &str = "서버가 허브 요청을 처리하지 못했습니다. 잠시 뒤 다시 시도하세요";
pub const ERR_FAILED: &str = "허브 요청을 보내지 못했습니다. 연결을 확인하고 다시 시도하세요";
pub const CANCEL_FAILED: &str = "연결 취소를 서버에 전하지 못했습니다. 코드는 만료될 때까지 유효합니다";

/// Every sentence of linking and approving, for the NFR-L4 ending check.
pub const LINK_STRINGS: &[&str] = &[
    LINK_LOADING, LINK_OFF_LINE, NOT_LINKED_LINE, LINKED_STATE, WAITING_STATE, REVOKED_LINE, LINK_ENDED, STATE_FAILED,
    LINK_NAME_HELP, LINK_WAITING_LINE, LINK_KEEPS_WAITING, LINKED_LINE, LINKED_NEXT, ACCOUNT_UNKNOWN, UNLINK_LINE, UNLINK_NOTE, UNLINKED_LINE, LINK_EXPIRED, LINK_CANCELLED,
    CODE_HELP, CODE_EMPTY, CODE_BAD, REQUEST_LINE, MAIN_SERVER_NOTE, APPROVED_LINE, APPROVED_NEXT, REFUSED_LINE,
    ERR_HUB_OFF, ERR_ALREADY_LINKED, ERR_READMIT, ERR_NOT_LINKED, ERR_REVOKED, ERR_CODE_NOT_FOUND, ERR_LOCAL_ONLY,
    ERR_BROWSER, ERR_RATE_LIMITED, ERR_HUB_UNREACHABLE, ERR_OWNER_NEEDED, ERR_SCOPE_DENIED, ERR_SERVER_FAILED,
    ERR_FAILED, CANCEL_FAILED,
];

/// A link waiting for approval, as the sheet shows it. Every text is already cleaned.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkWaiting {
    pub user_code: String,
    /// The address to open in a browser signed in to darkpyonix.dev.
    pub url: String,
    /// When the code expires, in Unix milliseconds.
    pub expires_ms: i64,
    /// Shown as a sample (demo mode).
    pub sample: bool,
}

/// The waiting link of a server answer: the code and the address cleaned, the expiry in ms.
pub fn link_waiting(p: &HubPendingLink, sample: bool) -> LinkWaiting {
    LinkWaiting {
        user_code: sanitize_device_text(&p.user_code, 32),
        url: sanitize_device_text(p.url(), MAX_URL_CHARS),
        expires_ms: p.expires_at.saturating_mul(1000),
        sample,
    }
}

/// The server's registration as the list shows it.
#[derive(Debug, Clone, PartialEq)]
pub enum LinkState {
    Loading,
    /// 503: the server runs with the hub off.
    HubOff,
    NotLinked,
    /// The last link ended without a registration (denied, expired, or failed on the way).
    LinkEnded,
    /// A link waits for approval; the code is read when the owner asks for it.
    Waiting,
    /// Registered; `name` is the hub's name for this server (cleaned, may be empty), `account` the
    /// GitHub login of the account (cleaned), `None` while the server does not know it.
    Linked { name: String, account: Option<String> },
    /// The hub removed this server.
    Revoked,
    /// The status could not be read; the sentence to show.
    Failed(&'static str),
}

/// The state of a finished `hub_status()` call. A registration wins over a pending link, and a
/// pending link over a removal (a removed server that links again stays removed until the new
/// link completes).
pub fn link_state(r: Result<HubLinkStatus, HubLinkError>) -> LinkState {
    match r {
        Ok(st) if st.registered => LinkState::Linked { name: linked_name(&st), account: linked_account(&st) },
        Ok(HubLinkStatus { pending: Some(_), .. }) => LinkState::Waiting,
        Ok(st) if st.revoked => LinkState::Revoked,
        Ok(st) if st.last_error.is_some() => LinkState::LinkEnded,
        Ok(_) => LinkState::NotLinked,
        Err(HubLinkError::HubOff) => LinkState::HubOff,
        Err(e) => LinkState::Failed(match link_error_text(&e) {
            ERR_FAILED => STATE_FAILED,
            t => t,
        }),
    }
}

fn linked_name(st: &HubLinkStatus) -> String {
    st.device.as_ref().map(|d| sanitize_device_text(&d.name, MAX_NAME_CHARS)).unwrap_or_default()
}

/// The account the server is linked to, as the hub named it.
fn linked_account(st: &HubLinkStatus) -> Option<String> {
    st.account.as_deref().map(|a| sanitize_device_text(a, MAX_NAME_CHARS)).filter(|a| !a.is_empty())
}

/// The line that says which account the server is linked to: a person who sees another's knows the
/// link went wrong.
fn linked_line(name: &str, account: Option<&str>) -> String {
    let server = if name.is_empty() { String::new() } else { format!(" ({name})") };
    match account {
        Some(a) => format!("GitHub 계정 {a}에 연결되어 있습니다{server}"),
        None => format!("{LINKED_STATE}{server}. {ACCOUNT_UNKNOWN}"),
    }
}

/// The view after 연결 끊기 was answered, or the sentence to show.
pub fn unlinked(r: &Result<(), HubLinkError>) -> Result<HubView, &'static str> {
    match r {
        Ok(()) => Ok(HubView::Unlinked),
        Err(e) => Err(link_error_text(e)),
    }
}

/// The pill beside the registration line.
pub fn link_pill(s: &LinkState) -> Option<(&'static str, PillTone)> {
    match s {
        LinkState::Loading | LinkState::Failed(_) => None,
        LinkState::HubOff => Some(("허브 꺼짐", PillTone::Grey)),
        LinkState::NotLinked | LinkState::LinkEnded => Some(("연결 안 됨", PillTone::Grey)),
        LinkState::Waiting => Some(("승인 대기", PillTone::Sky)),
        LinkState::Linked { .. } => Some(("연결됨", PillTone::Green)),
        LinkState::Revoked => Some(("허브에서 제거됨", PillTone::Red)),
    }
}

/// The registration line under the section heading.
pub fn link_line(s: &LinkState) -> String {
    match s {
        LinkState::Loading => LINK_LOADING.to_string(),
        LinkState::HubOff => LINK_OFF_LINE.to_string(),
        LinkState::NotLinked => NOT_LINKED_LINE.to_string(),
        LinkState::LinkEnded => LINK_ENDED.to_string(),
        LinkState::Waiting => WAITING_STATE.to_string(),
        LinkState::Linked { name, account } => linked_line(name, account.as_deref()),
        LinkState::Revoked => REVOKED_LINE.to_string(),
        LinkState::Failed(m) => m.to_string(),
    }
}

/// True when 허브에 서버 연결 is offered: the server is not linked, its last link ended, or the
/// hub removed it (it may link again once re-admitted).
pub fn can_link(s: &LinkState) -> bool {
    matches!(s, LinkState::NotLinked | LinkState::LinkEnded | LinkState::Revoked)
}

/// True when 연결 코드 승인 is offered: only a linked server may approve a code.
pub fn can_approve(s: &LinkState) -> bool {
    matches!(s, LinkState::Linked { .. })
}

/// The step of a link or an approval. `None` in the sheet is the list.
#[derive(Debug, Clone, PartialEq)]
pub enum HubView {
    /// The optional name the server links under.
    LinkName,
    /// The code and the address, while the server waits for the approval.
    LinkWaiting(LinkWaiting),
    /// The server is linked now.
    Linked { name: String, account: Option<String> },
    /// Asks before the server leaves the account.
    Unlink { account: Option<String> },
    /// The server left the account.
    Unlinked,
    /// The link ended without a registration; the sentence says how.
    LinkEnded(&'static str),
    /// The code field.
    CodeEntry,
    /// Who is asking, with 승인 and 거부.
    CodeRequest(CodeRequestRows),
    /// The owner approved or refused the code.
    Decided { approved: bool, name: String },
}

/// The optional name of a link: empty lets the server choose (`None`), else a valid name.
pub fn link_name(input: &str) -> Result<Option<String>, &'static str> {
    if input.trim().is_empty() {
        Ok(None)
    } else {
        crate::app::ui::enrol_flow::validate_name(input).map(Some)
    }
}

/// The view after `POST /hub/link` answered: the code and the address, or the sentence.
pub fn link_started(r: &Result<HubPendingLink, HubLinkError>) -> Result<HubView, &'static str> {
    match r {
        Ok(p) => Ok(HubView::LinkWaiting(link_waiting(p, false))),
        Err(e) => Err(link_error_text(e)),
    }
}

/// The view after 코드 보기 read the waiting link: the code and the address, or the sentence. A link
/// that ended meanwhile is the ended step.
pub fn link_shown(r: &Result<HubPendingLink, HubLinkError>) -> Result<HubView, &'static str> {
    match r {
        Err(HubLinkError::CodeNotFound) => Ok(HubView::LinkEnded(LINK_ENDED)),
        r => link_started(r),
    }
}

/// True when a poll shows that the server waits for another link than the one on screen (it
/// started over): the status holds no code, so the new one is read from the owner route.
pub fn link_replaced(r: &Result<HubLinkStatus, HubLinkError>, cur: &LinkWaiting) -> bool {
    matches!(r, Ok(HubLinkStatus { registered: false, pending: Some(p), .. })
        if p.expires_at.saturating_mul(1000) != cur.expires_ms)
}

/// The view after a status poll while the link waits, or `None` to keep waiting. A registration
/// ends the wait; a link that is gone ends it with its reason; the time passing ends it as
/// expired. A failed poll keeps waiting (the next one may answer), unless the hub is off.
pub fn view_after_poll(r: &Result<HubLinkStatus, HubLinkError>, cur: &LinkWaiting, now_ms: i64) -> Option<HubView> {
    match r {
        Ok(st) if st.registered => Some(HubView::Linked { name: linked_name(st), account: linked_account(st) }),
        Ok(HubLinkStatus { pending: Some(_), .. }) => view_after_tick(cur, now_ms),
        Ok(st) if st.last_error.is_some() => Some(HubView::LinkEnded(LINK_ENDED)),
        Ok(_) => Some(HubView::LinkEnded(LINK_CANCELLED)),
        Err(HubLinkError::HubOff) => Some(HubView::LinkEnded(ERR_HUB_OFF)),
        Err(_) => view_after_tick(cur, now_ms),
    }
}

/// The view when the clock passes while the link waits: expired once its time is up.
pub fn view_after_tick(cur: &LinkWaiting, now_ms: i64) -> Option<HubView> {
    (now_ms >= cur.expires_ms).then_some(HubView::LinkEnded(LINK_EXPIRED))
}

/// A typed code, cleaned: dashes and whitespace are dropped and letters raised to upper case. It
/// must be 8 letters of [`CODE_LETTERS`]; it is sent as `XXXX-XXXX`.
pub fn normalize_link_code(input: &str) -> Result<String, &'static str> {
    let letters: String =
        input.chars().filter(|c| *c != '-' && !c.is_whitespace()).collect::<String>().to_ascii_uppercase();
    if letters.is_empty() {
        Err(CODE_EMPTY)
    } else if letters.chars().count() != 8 || !letters.chars().all(|c| CODE_LETTERS.contains(c)) {
        Err(CODE_BAD)
    } else {
        Ok(format!("{}-{}", &letters[..4], &letters[4..]))
    }
}

/// Who is asking, as the request card shows it. Every text is already cleaned.
#[derive(Debug, Clone, PartialEq)]
pub struct CodeRequestRows {
    /// The code as it is sent (`XXXX-XXXX`).
    pub code: String,
    pub name: String,
    /// 컴퓨터, 클라이언트, 서버, or 종류 알 수 없음.
    pub role: &'static str,
    /// The first 16 hex characters of the endpoint id, in groups of 4.
    pub endpoint_short: String,
    /// The code asks for the `main_server` role: the hub lets only a signed-in browser approve it.
    pub main_server: bool,
    pub sample: bool,
}

fn role_label(role: &str) -> &'static str {
    match role {
        "main_server" => "서버",
        "computer" => "컴퓨터",
        "client" => "클라이언트",
        _ => "종류 알 수 없음",
    }
}

/// `0123 4567 89ab cdef` from the first 16 characters of an endpoint id.
pub fn endpoint_short(endpoint_id: &str) -> String {
    let id: Vec<char> = sanitize_device_text(endpoint_id, 80).chars().filter(|c| !c.is_whitespace()).take(16).collect();
    id.chunks(4).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join(" ")
}

/// The request card of a looked-up code. A device with no usable name is shown by its short id.
pub fn code_request_rows(r: &LinkCodeRequest, code: &str, sample: bool) -> CodeRequestRows {
    let short = endpoint_short(&r.endpoint_id);
    let name = sanitize_device_text(&r.name, MAX_NAME_CHARS);
    CodeRequestRows {
        code: code.to_string(),
        name: if name.is_empty() { short.clone() } else { name },
        role: role_label(&r.role),
        endpoint_short: short,
        main_server: r.role == "main_server",
        sample,
    }
}

/// The view after a code lookup answered: who is asking, or the sentence.
pub fn code_looked_up(r: &Result<LinkCodeRequest, HubLinkError>, code: &str) -> Result<HubView, &'static str> {
    match r {
        Ok(req) => Ok(HubView::CodeRequest(code_request_rows(req, code, false))),
        Err(e) => Err(link_error_text(e)),
    }
}

/// The view after a decision answered: the outcome, or the sentence.
pub fn decided(r: &Result<(), HubLinkError>, rows: &CodeRequestRows, approve: bool) -> Result<HubView, &'static str> {
    match r {
        Ok(()) => Ok(HubView::Decided { approved: approve, name: rows.name.clone() }),
        Err(e) => Err(link_error_text(e)),
    }
}

/// The fixed sentence for a refused or failed hub call.
pub fn link_error_text(e: &HubLinkError) -> &'static str {
    match e {
        HubLinkError::HubOff => ERR_HUB_OFF,
        HubLinkError::AlreadyLinked => ERR_ALREADY_LINKED,
        HubLinkError::ReadmitRequired => ERR_READMIT,
        HubLinkError::NotLinked => ERR_NOT_LINKED,
        HubLinkError::Revoked => ERR_REVOKED,
        HubLinkError::CodeNotFound => ERR_CODE_NOT_FOUND,
        HubLinkError::LocalOnly => ERR_LOCAL_ONLY,
        HubLinkError::BrowserApprovalRequired => ERR_BROWSER,
        HubLinkError::RateLimited => ERR_RATE_LIMITED,
        HubLinkError::HubUnreachable => ERR_HUB_UNREACHABLE,
        HubLinkError::Api(a) if a.is_owner_required() => ERR_OWNER_NEEDED,
        HubLinkError::Api(a) if a.is_scope_denied() => ERR_SCOPE_DENIED,
        HubLinkError::Api(a) if matches!(a.status(), Some(s) if s >= 500) => ERR_SERVER_FAILED,
        HubLinkError::Api(_) => ERR_FAILED,
    }
}

/// The notice to post when the failure asks for owner presence: the error itself, which the
/// notice reads as the owner sentence and which opens the owner claim. `None` for any other
/// failure.
pub fn link_owner_notice(e: &HubLinkError) -> Option<String> {
    match e {
        HubLinkError::Api(a) if a.is_owner_required() => Some(a.to_string()),
        _ => None,
    }
}

// ---- demo ---------------------------------------------------------------------------------

/// The sample code of the demo and the review hook.
pub const DEMO_CODE: &str = "BCDF-GHJK";
/// The sample approval address of the demo; nothing is opened or called.
pub const DEMO_URL: &str = "https://darkpyonix.dev/link?code=BCDF-GHJK";

/// The demo's registration: linked as this server, so both actions can be shown.
pub fn demo_link_state() -> LinkState {
    LinkState::Linked { name: "이 서버".to_string(), account: Some("octocat".to_string()) }
}

/// The demo's waiting link: the sample code and address, 15 minutes from `now_ms`.
pub fn demo_waiting(now_ms: i64) -> LinkWaiting {
    LinkWaiting { user_code: DEMO_CODE.to_string(), url: DEMO_URL.to_string(), expires_ms: now_ms + 15 * 60_000, sample: true }
}

/// The demo's request card for `code`: a sample computer asking.
pub fn demo_request(code: &str) -> CodeRequestRows {
    let req = LinkCodeRequest {
        user_code: code.to_string(),
        endpoint_id: "5a1e0c3f9b7d4e2a8c6f1b3d5e7a9c0b2d4f6a8c0e1b3d5f7a9c1e3b5d7f9a0c".to_string(),
        name: "연구실 노트북".to_string(),
        role: "computer".to_string(),
        expires_at: 0,
    };
    code_request_rows(&req, code, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::api::{ApiError, HubLinkedDevice, HubPendingWait};

    fn pending(code: &str, expires_at: i64) -> HubPendingLink {
        HubPendingLink {
            user_code: code.into(),
            verification_uri: "https://darkpyonix.dev/link".into(),
            verification_uri_complete: format!("https://darkpyonix.dev/link?code={code}"),
            expires_at,
        }
    }

    #[test]
    fn fr_c2_hub_link_state_follows_the_server_status() {
        let linked = HubLinkStatus {
            registered: true,
            account: Some("octocat".into()),
            device: Some(HubLinkedDevice { name: "mini\u{202E}".into(), role: "main_server".into() }),
            ..Default::default()
        };
        assert_eq!(link_state(Ok(linked)), LinkState::Linked { name: "mini".into(), account: Some("octocat".into()) });
        let waiting = HubLinkStatus { pending: Some(HubPendingWait { expires_at: 100 }), revoked: true, ..Default::default() };
        assert_eq!(link_state(Ok(waiting)), LinkState::Waiting);
        assert_eq!(link_state(Ok(HubLinkStatus { revoked: true, ..Default::default() })), LinkState::Revoked);
        let ended = HubLinkStatus { last_error: Some("the link was denied".into()), ..Default::default() };
        assert_eq!(link_state(Ok(ended)), LinkState::LinkEnded);
        assert_eq!(link_state(Ok(HubLinkStatus::default())), LinkState::NotLinked);
        assert_eq!(link_state(Err(HubLinkError::HubOff)), LinkState::HubOff);
        assert_eq!(link_state(Err(HubLinkError::Api(ApiError::Peer("raw".into())))), LinkState::Failed(STATE_FAILED));
        assert_eq!(link_state(Err(HubLinkError::HubUnreachable)), LinkState::Failed(ERR_HUB_UNREACHABLE));

        // The actions follow the state: link when not linked, ended or removed; approve when linked.
        assert!(can_link(&LinkState::NotLinked) && can_link(&LinkState::LinkEnded) && can_link(&LinkState::Revoked));
        assert!(!can_link(&LinkState::Linked { name: String::new(), account: None }) && !can_link(&LinkState::HubOff));
        assert!(!can_link(&LinkState::Waiting));
        assert!(can_approve(&LinkState::Linked { name: String::new(), account: None }));
        assert!(!can_approve(&LinkState::NotLinked) && !can_approve(&LinkState::Revoked));
        assert_eq!(link_pill(&LinkState::Linked { name: String::new(), account: None }).map(|p| p.0), Some("연결됨"));
        assert_eq!(link_pill(&LinkState::Revoked).map(|p| p.0), Some("허브에서 제거됨"));
        assert_eq!(link_pill(&LinkState::Loading), None);
        assert_eq!(link_line(&LinkState::Linked { name: "mini".into(), account: Some("octocat".into()) }), "GitHub 계정 octocat에 연결되어 있습니다 (mini)");
        assert_eq!(link_line(&LinkState::Linked { name: String::new(), account: None }), format!("{LINKED_STATE}. {ACCOUNT_UNKNOWN}"));
    }

    #[test]
    fn fr_c2_leaving_the_account_ends_the_link_or_says_why() {
        assert_eq!(unlinked(&Ok(())), Ok(HubView::Unlinked));
        assert_eq!(unlinked(&Err(HubLinkError::HubUnreachable)), Err(ERR_HUB_UNREACHABLE));
        // A login from the hub is text to clean like any other.
        let st = HubLinkStatus { registered: true, account: Some("a\u{202E}b\n".into()), ..Default::default() };
        assert_eq!(linked_account(&st), Some(sanitize_device_text("a\u{202E}b\n", MAX_NAME_CHARS)));
    }

    #[test]
    fn fr_c2_hub_link_waiting_shows_the_code_and_the_address() {
        assert_eq!(link_name("  "), Ok(None));
        assert_eq!(link_name(" 집 서버 "), Ok(Some("집 서버".into())));
        assert_eq!(link_name(&"n".repeat(65)), Err(crate::app::ui::enrol_flow::NAME_TOO_LONG));

        let started = link_started(&Ok(pending("BCDF-GHJK", 1_000)));
        let w = match started {
            Ok(HubView::LinkWaiting(w)) => w,
            v => panic!("{v:?}"),
        };
        assert_eq!((w.user_code.as_str(), w.expires_ms), ("BCDF-GHJK", 1_000_000));
        assert_eq!(w.url, "https://darkpyonix.dev/link?code=BCDF-GHJK");
        assert!(!w.sample);
        // 코드 보기 reads the same link from the owner route; one that is gone is the ended step.
        assert_eq!(link_shown(&Ok(pending("BCDF-GHJK", 1_000))), Ok(HubView::LinkWaiting(w.clone())));
        assert_eq!(link_shown(&Err(HubLinkError::CodeNotFound)), Ok(HubView::LinkEnded(LINK_ENDED)));
        assert_eq!(link_shown(&Err(HubLinkError::LocalOnly)), Err(ERR_LOCAL_ONLY));
        assert_eq!(link_started(&Err(HubLinkError::AlreadyLinked)), Err(ERR_ALREADY_LINKED));
        assert_eq!(link_started(&Err(HubLinkError::ReadmitRequired)), Err(ERR_READMIT));

        // Polls: still waiting changes nothing; registered ends it; a gone link names its reason.
        let waits = |expires_at| HubLinkStatus { pending: Some(HubPendingWait { expires_at }), ..Default::default() };
        assert_eq!(view_after_poll(&Ok(waits(1_000)), &w, 10_000), None);
        assert_eq!(view_after_poll(&Ok(waits(1_000)), &w, 1_000_000), Some(HubView::LinkEnded(LINK_EXPIRED)));
        assert!(!link_replaced(&Ok(waits(1_000)), &w));
        let linked = HubLinkStatus {
            registered: true,
            account: Some("octocat".into()),
            device: Some(HubLinkedDevice { name: "mini".into(), role: "main_server".into() }),
            ..Default::default()
        };
        assert_eq!(view_after_poll(&Ok(linked), &w, 10_000), Some(HubView::Linked { name: "mini".into(), account: Some("octocat".into()) }));
        let denied = HubLinkStatus { last_error: Some("the link was denied".into()), ..Default::default() };
        assert_eq!(view_after_poll(&Ok(denied), &w, 10_000), Some(HubView::LinkEnded(LINK_ENDED)));
        assert_eq!(view_after_poll(&Ok(HubLinkStatus::default()), &w, 10_000), Some(HubView::LinkEnded(LINK_CANCELLED)));
        // Another link (the server started over) is seen by its other expiry, and only then is its
        // code read.
        assert!(link_replaced(&Ok(waits(2_000)), &w));
        assert!(!link_replaced(&Ok(HubLinkStatus { registered: true, ..waits(2_000) }), &w));
        assert!(!link_replaced(&Ok(HubLinkStatus::default()), &w));
        assert!(!link_replaced(&Err(HubLinkError::HubUnreachable), &w));
        // A failed poll keeps waiting until the time passes; the hub turning off ends it.
        let failed: Result<HubLinkStatus, HubLinkError> = Err(HubLinkError::HubUnreachable);
        assert_eq!(view_after_poll(&failed, &w, 10_000), None);
        assert_eq!(view_after_poll(&failed, &w, 1_000_000), Some(HubView::LinkEnded(LINK_EXPIRED)));
        assert_eq!(view_after_poll(&Err(HubLinkError::HubOff), &w, 10_000), Some(HubView::LinkEnded(ERR_HUB_OFF)));
        assert_eq!(view_after_tick(&w, 999_999), None);
        assert_eq!(view_after_tick(&w, 1_000_000), Some(HubView::LinkEnded(LINK_EXPIRED)));

        // The address is the one carrying the code, else the plain page; hidden characters drop.
        let plain = HubPendingLink { verification_uri_complete: String::new(), ..pending("BCDF-GHJK", 1) };
        assert_eq!(link_waiting(&plain, false).url, "https://darkpyonix.dev/link");
        let tricky = HubPendingLink { verification_uri_complete: "https://evil\u{202E}.dev/x".into(), ..pending("BCDF-GHJK", 1) };
        assert_eq!(link_waiting(&tricky, false).url, "https://evil.dev/x");
    }

    #[test]
    fn fr_c2_link_code_is_normalised() {
        assert_eq!(normalize_link_code("bcdf-ghjk"), Ok("BCDF-GHJK".into()));
        assert_eq!(normalize_link_code("  BCDF GHJK \n"), Ok("BCDF-GHJK".into()));
        assert_eq!(normalize_link_code("bcdfghjk"), Ok("BCDF-GHJK".into()));
        assert_eq!(normalize_link_code(" - "), Err(CODE_EMPTY));
        assert_eq!(normalize_link_code("BCDF-GHJ"), Err(CODE_BAD));
        assert_eq!(normalize_link_code("BCDF-GHJKL"), Err(CODE_BAD));
        // Vowels and digits are not in a hub code.
        assert_eq!(normalize_link_code("ABCD-EFGH"), Err(CODE_BAD));
        assert_eq!(normalize_link_code("BCDF-GH1K"), Err(CODE_BAD));
        assert_eq!(normalize_link_code("BCDF/GHJK"), Err(CODE_BAD));
        assert_eq!(normalize_link_code("BCDF-GHJ\u{C1}"), Err(CODE_BAD));
    }

    #[test]
    fn fr_c2_link_code_request_shows_who_is_asking() {
        let id = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let req = LinkCodeRequest {
            user_code: "BCDF-GHJK".into(),
            endpoint_id: id.into(),
            name: "lap\u{202E}top\n".into(),
            role: "computer".into(),
            expires_at: 9,
        };
        let rows = code_request_rows(&req, "BCDF-GHJK", false);
        assert_eq!(rows.name, "laptop");
        assert_eq!(rows.role, "컴퓨터");
        assert_eq!(rows.endpoint_short, "0123 4567 89ab cdef");
        assert!(!rows.main_server && !rows.sample);
        let app = LinkCodeRequest { role: "client".into(), name: " ".into(), ..req.clone() };
        let rows = code_request_rows(&app, "BCDF-GHJK", false);
        assert_eq!((rows.role, rows.name.as_str()), ("클라이언트", "0123 4567 89ab cdef"));
        let server = LinkCodeRequest { role: "main_server".into(), ..req.clone() };
        assert!(code_request_rows(&server, "BCDF-GHJK", false).main_server);
        assert_eq!(code_request_rows(&LinkCodeRequest { role: "other".into(), ..req.clone() }, "X", false).role, "종류 알 수 없음");

        assert!(matches!(code_looked_up(&Ok(req.clone()), "BCDF-GHJK"), Ok(HubView::CodeRequest(r)) if r.code == "BCDF-GHJK"));
        assert_eq!(code_looked_up(&Err(HubLinkError::CodeNotFound), "BCDF-GHJK"), Err(ERR_CODE_NOT_FOUND));
        let rows = code_request_rows(&req, "BCDF-GHJK", false);
        assert_eq!(decided(&Ok(()), &rows, true), Ok(HubView::Decided { approved: true, name: "laptop".into() }));
        assert_eq!(decided(&Ok(()), &rows, false), Ok(HubView::Decided { approved: false, name: "laptop".into() }));
        assert_eq!(decided(&Err(HubLinkError::BrowserApprovalRequired), &rows, true), Err(ERR_BROWSER));
    }

    #[test]
    fn fr_c2_hub_link_refusals_read_as_sentences() {
        let st = |status: u16, code: Option<&str>| ApiError::Status { status, message: "server words".into(), code: code.map(str::to_string) };
        assert_eq!(link_error_text(&HubLinkError::from(st(503, Some("hub_off")))), ERR_HUB_OFF);
        assert_eq!(link_error_text(&HubLinkError::from(st(409, Some("already_linked")))), ERR_ALREADY_LINKED);
        assert_eq!(link_error_text(&HubLinkError::from(st(409, Some("readmit_required")))), ERR_READMIT);
        assert_eq!(link_error_text(&HubLinkError::from(st(409, Some("hub_not_linked")))), ERR_NOT_LINKED);
        assert_eq!(link_error_text(&HubLinkError::from(st(410, Some("hub_revoked")))), ERR_REVOKED);
        assert_eq!(link_error_text(&HubLinkError::from(st(404, Some("not_found")))), ERR_CODE_NOT_FOUND);
        assert_eq!(link_error_text(&HubLinkError::from(st(404, None))), ERR_LOCAL_ONLY);
        assert_eq!(link_error_text(&HubLinkError::from(st(403, Some("browser_approval_required")))), ERR_BROWSER);
        assert_eq!(link_error_text(&HubLinkError::from(st(429, Some("rate_limited")))), ERR_RATE_LIMITED);
        assert_eq!(link_error_text(&HubLinkError::from(st(502, Some("hub_unreachable")))), ERR_HUB_UNREACHABLE);
        let owner = HubLinkError::from(st(403, Some("owner_required")));
        assert_eq!(link_error_text(&owner), ERR_OWNER_NEEDED);
        assert!(link_owner_notice(&owner).is_some());
        assert_eq!(link_owner_notice(&HubLinkError::NotLinked), None);
        assert_eq!(link_error_text(&HubLinkError::from(st(403, Some("scope_denied")))), ERR_SCOPE_DENIED);
        assert_eq!(link_error_text(&HubLinkError::from(st(500, None))), ERR_SERVER_FAILED);
        assert_eq!(link_error_text(&HubLinkError::from(st(409, None))), ERR_FAILED);
        assert_eq!(link_error_text(&HubLinkError::Api(ApiError::Peer("raw".into()))), ERR_FAILED);
        for s in LINK_STRINGS {
            assert!(!s.contains("server words"));
        }
    }

    #[test]
    fn fr_c2_hub_link_sentences_follow_nfr_l4() {
        for s in LINK_STRINGS {
            let t = s.trim();
            assert!(!t.contains('\u{2014}'), "{t}");
            assert!(!t.contains("curl"), "{t}");
            assert!(
                !t.ends_with('다') || t.ends_with("입니다") || t.ends_with("합니다") || t.ends_with("습니다") || t.ends_with("됩니다"),
                "{t}"
            );
        }
    }

    #[test]
    fn fr_c2_hub_link_demo_values_are_samples() {
        assert!(can_approve(&demo_link_state()));
        let w = demo_waiting(1_000);
        assert!(w.sample);
        assert_eq!((w.user_code.as_str(), w.url.as_str()), (DEMO_CODE, DEMO_URL));
        assert_eq!(w.expires_ms, 1_000 + 15 * 60_000);
        assert_eq!(normalize_link_code(DEMO_CODE), Ok(DEMO_CODE.to_string()));
        let r = demo_request(DEMO_CODE);
        assert!(r.sample && !r.main_server);
        assert_eq!((r.name.as_str(), r.role, r.code.as_str()), ("연구실 노트북", "컴퓨터", DEMO_CODE));
    }
}
