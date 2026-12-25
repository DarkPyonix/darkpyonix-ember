//! A computer's DarkPyonix manager on its monitor sheet (SPEC `FR-X12a`, INTENT D66): the
//! forward the main server opens on its own machine (`GET`/`POST`/`DELETE
//! /api/computers/{id}/manager-forward`), shown as its URL with a copy button.
//!
//! The forward listens on the main server's machine, because the server is the only peer a node
//! admits, so the address works there, not on the device the app runs on; the section says so.
//! Opening and closing are owner routes (`FR-S12`): the owner sees the button, everyone else one
//! line. The demo has no server, so its button is disabled. The pure parts (the button for the
//! state, the lines) are here beside the composable and tested without a server.

#![allow(non_snake_case)]

use compose_rust::runtime::{launched_effect, mutable_state_of, remember, MutableState};
use compose_rust::ui::Modifier;
use compose_rust::TypeRole;

use super::components::{copy_notice, AppButton, ButtonKind, InsetPanel, Label, Txt, COPY_LABEL};
use super::editor_settings::{can_edit, is_demo, load_who};
use super::notice;
use super::theme::*;
use crate::app::services::run_shared;
use crate::app::ui::coexist::shared_ui;
use crate::core::api::{editor_error_text, ApiError, ManagerForwardState, Whoami};

// ---- text ----------------------------------------------------------------------------------

pub const TITLE: &str = "DarkPyonix 매니저";
pub const SUBTITLE: &str =
    "이 컴퓨터의 DarkPyonix 매니저를 메인 서버 컴퓨터의 로컬 주소로 엽니다. CLI, IDE, 에이전트가 매니저 토큰으로 이 주소에 연결합니다.";
pub const LOADING: &str = "포워딩 상태를 불러오는 중입니다";
pub const CLOSED: &str = "열린 포워딩이 없습니다.";
pub const OPEN_NOTE: &str = "이 주소는 메인 서버 컴퓨터에서만 열립니다. 서버를 다시 시작하면 닫힙니다.";
pub const OPEN: &str = "포워딩 열기";
pub const CLOSE: &str = "닫기";
pub const OWNER_ONLY: &str = "포워딩은 서버 소유자만 열고 닫을 수 있습니다.";
pub const DEMO_NOTE: &str = "데모에는 서버가 없어 포워딩을 열 수 없습니다.";
pub const NOT_INSTALLED: &str = "이 컴퓨터에는 DarkPyonix 매니저가 설치되어 있지 않아 포워딩을 열 수 없습니다.";
pub const UNREACHABLE: &str = "이 컴퓨터의 DarkPyonix 매니저가 응답하지 않아 포워딩을 열 수 없습니다.";

// ---- pure parts -----------------------------------------------------------------------------

/// What the section's button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardAction {
    Open,
    Close,
}

impl ForwardAction {
    pub fn label(self) -> &'static str {
        match self {
            ForwardAction::Open => OPEN,
            ForwardAction::Close => CLOSE,
        }
    }
}

/// The button for `state`: `None` for anyone but the owner. `Some((action, enabled))`; opening
/// is disabled in the demo, which has no server.
pub fn forward_action(state: &ManagerForwardState, owner: bool, demo: bool) -> Option<(ForwardAction, bool)> {
    if !owner {
        return None;
    }
    if state.open {
        Some((ForwardAction::Close, true))
    } else {
        Some((ForwardAction::Open, !demo))
    }
}

/// The URL to show and copy: only while the forward is open.
pub fn shown_url(state: &ManagerForwardState) -> Option<&str> {
    state.url.as_deref().filter(|_| state.open)
}

/// The closed state of `computer`, as the demo starts and as a close leaves it.
pub fn closed_state(computer: &str) -> ManagerForwardState {
    ManagerForwardState { computer_id: computer.to_string(), open: false, port: None, url: None }
}

// ---- loading --------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Load {
    Loading,
    Ready(ManagerForwardState),
    Failed(String),
}

/// The sentence for a refusal the server names by code (FR-X12a): the node has no manager, or
/// its manager does not answer. `None` for any other code.
pub fn refusal_text(code: &str) -> Option<&'static str> {
    match code {
        "manager_not_installed" => Some(NOT_INSTALLED),
        "manager_unreachable" => Some(UNREACHABLE),
        _ => None,
    }
}

/// The text of a failed call: the sentence of a named refusal, else the server's message.
pub fn failure_text(e: &ApiError) -> String {
    match e {
        ApiError::Status { code: Some(code), .. } => match refusal_text(code) {
            Some(text) => text.to_string(),
            None => editor_error_text(e),
        },
        _ => editor_error_text(e),
    }
}

/// The text for a failed call; an owner refusal also opens the claim again ([`notice::post`]).
fn failure(e: &ApiError) -> String {
    if e.is_owner_required() {
        notice::post(e.to_string());
    }
    failure_text(e)
}

fn load(id: String, state: MutableState<Load>) {
    if is_demo() {
        return;
    }
    run_shared(async move { crate::app::services::services().client.api().manager_forward(&id).await }, move |r| match r {
        Ok(v) => state.set(Load::Ready(v)),
        Err(e) => state.set(Load::Failed(editor_error_text(&e))),
    });
}

fn act(
    id: String,
    action: ForwardAction,
    state: MutableState<Load>,
    busy: MutableState<bool>,
    error: MutableState<Option<String>>,
) {
    if busy.get_untracked() {
        return;
    }
    busy.set(true);
    error.set(None);
    match action {
        ForwardAction::Open => run_shared(
            async move { crate::app::services::services().client.api().open_manager_forward(&id).await },
            move |r| {
                match r {
                    Ok(v) => state.set(Load::Ready(v)),
                    Err(e) => error.set(Some(failure(&e))),
                }
                busy.set(false);
            },
        ),
        ForwardAction::Close => run_shared(
            async move {
                let closed = crate::app::services::services().client.api().close_manager_forward(&id).await;
                closed.map(|()| closed_state(&id))
            },
            move |r| {
                match r {
                    Ok(v) => state.set(Load::Ready(v)),
                    Err(e) => error.set(Some(failure(&e))),
                }
                busy.set(false);
            },
        ),
    }
}

// ---- the section ----------------------------------------------------------------------------

/// The DarkPyonix manager section of a computer's monitor sheet.
pub fn ComputerManagerSection(computer: &str) {
    let ui = shared_ui().clone();
    let who = remember(|| mutable_state_of(None::<Whoami>));
    launched_effect(("manager-forward-who",), move || async move { load_who(who) });
    let owner = can_edit(is_demo(), &ui.owner_claim.get().state, who.get().as_ref());
    ComputerManagerSectionAs(computer, owner);
}

/// [`ComputerManagerSection`] with who may open and close already decided.
pub fn ComputerManagerSectionAs(computer: &str, owner: bool) {
    let p = ember_theme().palette;
    let id = computer.to_string();
    let demo = is_demo();
    let state = remember(|| mutable_state_of(if demo { Load::Ready(closed_state(computer)) } else { Load::Loading }));
    let busy = remember(|| mutable_state_of(false));
    let error = remember(|| mutable_state_of(None::<String>));
    {
        let id = id.clone();
        launched_effect(("manager-forward", id.clone()), move || {
            let id = id.clone();
            async move { load(id, state) }
        });
    }

    { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
        Label(TITLE, Fs::Md, Weight::Semibold, Some(paint(p.text)), Some(1));
        Label(SUBTITLE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(3));
        match state.get() {
            Load::Loading => Label(LOADING, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1)),
            Load::Failed(t) => Label(&t, Fs::Sm, Weight::Regular, Some(paint(p.red.strong)), Some(3)),
            Load::Ready(f) => {
                match shown_url(&f) {
                    Some(url) => {
                        let url = url.to_string();
                        InsetPanel(true, || {
                            { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
                                Txt(&url, TypeRole::Mono, Some(paint(p.text)), Some(1), None, None, None);
                                let copy = url.clone();
                                AppButton(COPY_LABEL, None, ButtonKind::Default, true, true, false, move || {
                                    notice::post(copy_notice(compose_rust::clipboard::set_text(&copy).is_ok()));
                                });
                            }) };
                        });
                        Label(OPEN_NOTE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(3));
                    }
                    None => Label(CLOSED, Fs::Sm, Weight::Regular, Some(paint(p.text_2)), Some(1)),
                }
                match forward_action(&f, owner, demo) {
                    Some((action, enabled)) => {
                        let kind = if action == ForwardAction::Open { ButtonKind::Primary } else { ButtonKind::Default };
                        let id = id.clone();
                        AppButton(action.label(), None, kind, true, enabled && !busy.get(), false, move || {
                            act(id.clone(), action, state, busy, error)
                        });
                        if demo && !enabled {
                            Label(DEMO_NOTE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
                        }
                    }
                    None => Label(OWNER_ONLY, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2)),
                }
                if let Some(t) = error.get() {
                    Label(&t, Fs::Xs, Weight::Regular, Some(paint(p.red.strong)), Some(4));
                }
            }
        }
    }) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_state() -> ManagerForwardState {
        ManagerForwardState {
            computer_id: "c1".into(),
            open: true,
            port: Some(40123),
            url: Some("http://127.0.0.1:40123".into()),
        }
    }

    /// SPEC FR-X12a: the owner opens a closed forward and closes an open one; anyone else gets no
    /// button; the demo's open button is disabled.
    #[test]
    fn fr_x12_the_button_follows_the_state_and_the_owner() {
        let closed = closed_state("c1");
        assert_eq!(forward_action(&closed, true, false), Some((ForwardAction::Open, true)));
        assert_eq!(forward_action(&closed, true, true), Some((ForwardAction::Open, false)));
        assert_eq!(forward_action(&open_state(), true, false), Some((ForwardAction::Close, true)));
        assert_eq!(forward_action(&closed, false, false), None);
        assert_eq!(forward_action(&open_state(), false, false), None);
        assert_eq!(ForwardAction::Open.label(), OPEN);
        assert_eq!(ForwardAction::Close.label(), CLOSE);
    }

    /// SPEC FR-X12a: the two refusals the server names by code are said in the app's words, not
    /// with the node's internal message; any other failure shows the server's message.
    #[test]
    fn fr_x12_a_named_refusal_is_said_in_the_apps_words() {
        let status = |status: u16, code: Option<&str>, message: &str| ApiError::Status {
            status,
            code: code.map(str::to_string),
            message: message.to_string(),
        };
        let node_text = "the computer has no DarkPyonix manager: refused (ManagerNotInstalled)";
        assert_eq!(failure_text(&status(409, Some("manager_not_installed"), node_text)), NOT_INSTALLED);
        assert_eq!(failure_text(&status(502, Some("manager_unreachable"), "connect refused")), UNREACHABLE);
        assert_eq!(failure_text(&status(502, None, "the node did not answer")), "the node did not answer");
        assert_eq!(failure_text(&status(409, Some("other"), "something else")), "something else");
        assert_eq!(refusal_text("owner_required"), None);
    }

    /// SPEC FR-X12a: the URL is shown, and copied, only while the forward is open; the open line
    /// says the address works on the main server's machine.
    #[test]
    fn fr_x12_the_url_shows_only_while_open() {
        assert_eq!(shown_url(&open_state()), Some("http://127.0.0.1:40123"));
        assert_eq!(shown_url(&closed_state("c1")), None);
        let stale = ManagerForwardState { open: false, ..open_state() };
        assert_eq!(shown_url(&stale), None);
        assert_eq!(closed_state("c1"), ManagerForwardState { computer_id: "c1".into(), open: false, port: None, url: None });
        assert!(OPEN_NOTE.contains("메인 서버 컴퓨터"));
    }
}
