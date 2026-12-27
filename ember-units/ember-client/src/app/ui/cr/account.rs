//! The account button's sheets (SPEC `FR-L44`, INTENT D69, #1443; mockup `setupSheet` and
//! `accountSheet`): 메인 서버 설정 while the app runs on demo data, 계정 once a main server is
//! chosen. Texts and what each 연결 saves are in `crate::app::account`; the hub and the
//! hand-typed parts are `super::hub_pairing` and `super::this_device`.

#![allow(non_snake_case)]

use compose_rust::ui::Modifier;
use compose_rust::Alignment;

use compose_rust::runtime::{mutable_state_of, remember, MutableState};

use super::components::{AppButton, ButtonKind, EmberField, EmberSheet, FieldOptions, InsetPanel, Label};
use super::hub_pairing::HubPairingState;
use super::notice;
use super::shell::{NavIcon, ICON_USER_SVG};
use super::theme::*;
use super::this_device::ManualDraft;
use crate::app::account::{self, Choice, LocalServer};
use crate::app::config::AppPlatform;
use crate::app::services::try_services;
use crate::app::ui::coexist::shared_ui;

/// What the account button's sheets keep while they are closed (NFR-L6): the hub registration
/// that is under way, the address typed by hand, and the name that is not saved yet.
#[derive(Clone, Copy)]
pub struct AccountState {
    hub: HubPairingState,
    manual: ManualDraft,
    name: NameDraft,
}

impl AccountState {
    /// Called inside `remember`, by what stays on screen while the sheets are closed.
    pub fn fresh() -> Self {
        Self { hub: HubPairingState::fresh(), manual: ManualDraft::fresh(), name: NameDraft::fresh() }
    }
}

/// The 이름 field's typed text (`None` until something is typed, so the field shows the saved
/// name), its problem and a save under way.
#[derive(Clone, Copy)]
struct NameDraft {
    typed: MutableState<Option<String>>,
    problem: MutableState<Option<&'static str>>,
    saving: MutableState<bool>,
}

impl NameDraft {
    fn fresh() -> Self {
        Self { typed: mutable_state_of(None), problem: mutable_state_of(None), saving: mutable_state_of(false) }
    }
}

/// The sheet of the account button, mounted once by the shell: 메인 서버 설정 in demo, 계정
/// with a server chosen (FR-L44.2). Open while `SharedUi::account_open` is set.
pub fn AccountSheets() {
    let open_state = shared_ui().account_open;
    let open = open_state.get();
    let dismiss = move || open_state.set(false);
    let state = remember(AccountState::fresh);
    if crate::app::demo::is_active() {
        EmberSheet(account::SETUP_TITLE, open, dismiss, None, || SetupContent(state));
    } else {
        EmberSheet(account::ACCOUNT_TITLE, open, dismiss, None, || AccountContent(state));
    }
}

/// This computer's server as the sheet names it: the local default without its scheme.
pub fn local_server_host() -> String {
    crate::core::api::host_port(crate::app::config::DEFAULT_SERVER_URL)
}

/// The line under 이 컴퓨터: the address and what the last check found.
pub fn local_server_line(state: LocalServer) -> String {
    format!("{} · {}", local_server_host(), state.line())
}

fn platform() -> AppPlatform {
    try_services().map_or(AppPlatform::Desktop, |s| s.config.platform)
}

/// 메인 서버 설정 (FR-L44.3): the lead line, then this computer's server (desktop only), the
/// hub and the hand-typed address.
pub fn SetupContent(state: AccountState) {
    let p = ember_theme().palette;
    let fixed = crate::app::server_fixed_by_env();
    { use ::compose_rust::ui::Column; Column!(spacing = SP[3], modifier = Modifier::new().fill_max_width().padding(SP[4]), {
        Label(account::SETUP_LEAD, Fs::Sm, Weight::Regular, Some(paint(p.text_2)), Some(3));
        if fixed {
            Label(account::ENV_FIXED, Fs::Xs, Weight::Regular, Some(paint(p.red.strong)), Some(2));
        }
        if account::local_offered(platform()) {
            { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };
            let local = shared_ui().local_server.get();
            Section(account::LOCAL_TITLE, account::LOCAL_SUBTITLE, || {
                InsetPanel(true, || {
                    { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
                        { use ::compose_rust::ui::Column; Column!(spacing = 2.0, modifier = Modifier::new().weight(1.0), {
                            Label(account::LOCAL_ROW, Fs::Sm, Weight::Medium, Some(paint(p.text)), Some(1));
                            Label(&local_server_line(local), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                        }) };
                        if local == LocalServer::NotRunning {
                            AppButton(account::LOCAL_RECHECK, None, ButtonKind::Default, true, true, false, crate::app::check_local_server);
                        }
                        AppButton(account::CONNECT, None, ButtonKind::Primary, true, !fixed && local.can_connect(), false, || {
                            crate::app::choose_main_server(Choice::Local);
                        });
                    }) };
                });
                if local == LocalServer::NotRunning {
                    Label(account::LOCAL_START_HINT, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
                }
            });
        }
        { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };
        Section(account::HUB_TITLE, super::hub_pairing::SUBTITLE, || super::hub_pairing::HubPairingSection(!fixed, state.hub));
        { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };
        Section(account::MANUAL_TITLE, account::MANUAL_SUBTITLE, || super::this_device::ManualSection(!fixed, state.manual));
    }) };
}

/// 계정's 이름 field (FR-L44.7): the owner's name as the main server keeps it, with 저장. A name
/// the server would refuse is not sent; the reason shows under the field.
fn NameField(current: Option<String>, draft: NameDraft) {
    let p = ember_theme().palette;
    let NameDraft { typed, problem, saving } = draft;
    let saved = current.unwrap_or_default();
    let shown = typed.get_untracked().unwrap_or_else(|| saved.clone());
    Label(account::NAME_ROW, Fs::Xs, Weight::Medium, Some(paint(p.text_2)), Some(1));
    { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
        { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().weight(1.0).width(0.0), content = || {
            EmberField(FieldOptions {
                fill_max_width: true,
                placeholder: account::NAME_PLACEHOLDER.to_string(),
                text: Some(shown),
                on_value_change: Some(Box::new(move |v| {
                    problem.set(None);
                    typed.set(Some(v))
                })),
                ..Default::default()
            });
        }) };
        AppButton(account::NAME_SAVE, None, ButtonKind::Default, false, !saving.get(), false, move || {
            let name = typed.get_untracked().unwrap_or_else(|| saved.clone());
            if let Some(why) = account::name_problem(&name) {
                problem.set(Some(why));
                return;
            }
            saving.set(true);
            crate::app::bridge::save_owner_name(name.trim().to_string(), move |out| {
                use crate::app::bridge::NameSave;
                saving.set(false);
                match out {
                    NameSave::Saved => {
                        typed.set(None);
                        notice::post_to(notice::SHELL_WINDOW, account::NAME_SAVED)
                    }
                    // The worker names the window: the sheet is the shell's. The owner notice
                // opens the owner code sheet (FR-S12).
                    NameSave::OwnerRequired(text) => notice::post_to(notice::SHELL_WINDOW, text),
                    NameSave::Refused => problem.set(Some(account::NAME_REFUSED)),
                    NameSave::Failed => problem.set(Some(account::NAME_FAILED)),
                }
            });
        });
    }) };
    match problem.get() {
        Some(why) => Label(why, Fs::Xs, Weight::Regular, Some(paint(p.red.strong)), Some(2)),
        None => Label(account::NAME_HINT, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2)),
    }
}

/// 계정 (FR-L44.5): the user, the server with its state and 연결 해제, and what disconnecting
/// does. The user is the main server's owner name, edited here (FR-L44.7).
pub fn AccountContent(state: AccountState) {
    let p = ember_theme().palette;
    let fixed = crate::app::server_fixed_by_env();
    let owner = shared_ui().live.owner_name.get();
    let name = account::shown_name(owner.as_deref());
    let letter = account::avatar_letter(owner.as_deref());
    let (line, lit) = super::shell::account_server_line();
    { use ::compose_rust::ui::Column; Column!(spacing = SP[3], modifier = Modifier::new().fill_max_width().padding(SP[4]), {
        { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
            { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new()
                    .size(28.0, 28.0)
                    .background(paint(p.blue.strong))
                    .corner_radius(14.0), alignment = Alignment::Center, {
                match &letter {
                    Some(l) => Label(l, Fs::Sm, Weight::Semibold, Some(paint(compose_rust::Color::rgb(0xffffff))), None),
                    None => NavIcon(ICON_USER_SVG, 0xffff_ffff, 16.0),
                }
            }) };
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[2])) };
            Label(name, Fs::Md, Weight::Semibold, Some(paint(p.text)), Some(1));
        }) };
        NameField(owner.clone(), state.name);
        InsetPanel(true, || {
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                { use ::compose_rust::ui::Column; Column!(spacing = 2.0, modifier = Modifier::new().weight(1.0), {
                    Label(account::SERVER_ROW, Fs::Xs, Weight::Medium, Some(paint(p.text_2)), Some(1));
                    { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, {
                        let dot = if lit { p.green.strong } else { p.muted };
                        { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().size(6.0, 6.0).background(paint(dot)).corner_radius(3.0), {}) };
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(5.0)) };
                        Label(&line, Fs::Sm, Weight::Medium, Some(paint(p.text)), Some(1));
                    }) };
                }) };
                AppButton(account::DISCONNECT, None, ButtonKind::Destructive, true, !fixed, false, || {
                    crate::app::choose_main_server(Choice::None);
                });
            }) };
        });
        Label(account::DISCONNECT_NOTE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(3));
        if fixed {
            Label(account::ENV_FIXED, Fs::Xs, Weight::Regular, Some(paint(p.red.strong)), Some(2));
        }
    }) };
}

/// A titled part of a sheet: the title, the line under it, then its content.
fn Section(title: &str, subtitle: &str, content: impl FnOnce()) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
        Label(title, Fs::Md, Weight::Semibold, Some(paint(p.text)), Some(1));
        Label(subtitle, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(3));
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(2.0)) };
        content();
    }) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use compose_rust::protocol::decode_batch;
    use compose_rust::{Host, Recomposer};

    fn setup() {
        SetupContent(remember(AccountState::fresh));
    }

    fn account_sheet() {
        AccountContent(remember(AccountState::fresh));
    }

    fn texts(content: fn()) -> String {
        let mut host = Host::new(move || Box::new(Recomposer::new(content)));
        let mut text: String = decode_batch(host.rebuild().expect("rebuild")).expect("decode").iter().map(|m| format!("{m:?}")).collect();
        for _ in 0..2 {
            let batch = decode_batch(host.render_frame(16_000_000).expect("render")).expect("decode");
            text.extend(batch.iter().map(|m| format!("{m:?}")));
        }
        text
    }

    /// FR-L44.3: the lead line and the three ways, in the mockup's order, on the desktop.
    #[test]
    fn fr_l44_3_the_setup_sheet_has_the_three_ways_in_order() {
        let _guard = crate::app::services::test_guard();
        let all = texts(setup);
        let at = |want: &str| all.find(want).unwrap_or_else(|| panic!("missing {want}: {all}"));
        assert!(at(account::SETUP_LEAD) < at(account::LOCAL_TITLE));
        assert!(at(account::LOCAL_TITLE) < at(account::HUB_TITLE));
        assert!(at(account::HUB_TITLE) < at(account::MANUAL_TITLE));
        for want in [
            account::LOCAL_ROW,
            // Nothing asked yet in a test: the row says so and 연결 waits for the answer.
            local_server_line(LocalServer::Checking).as_str(),
            account::LOCAL_SUBTITLE,
            super::super::hub_pairing::REGISTER_LABEL,
            super::super::this_device::PEER_ID_LABEL,
            super::super::this_device::ADDR_LABEL,
            super::super::this_device::RELAY_LABEL,
            account::CONNECT,
        ] {
            at(want);
        }
        assert_eq!(local_server_host(), "127.0.0.1:8740");
        assert_eq!(local_server_line(LocalServer::Running), "127.0.0.1:8740 · 실행 중");
        assert!(!all.contains(account::LOCAL_RECHECK), "다시 확인 only after a check found no server: {all}");

        shared_ui().local_server.set(LocalServer::NotRunning);
        let none = texts(setup);
        shared_ui().local_server.set(LocalServer::Checking);
        for want in [account::LOCAL_NOT_RUNNING, account::LOCAL_RECHECK, account::LOCAL_START_HINT] {
            assert!(none.contains(want), "missing {want}: {none}");
        }
    }

    /// FR-L44.2: the test services run on demo data, so the button's sheet is 메인 서버 설정.
    #[test]
    fn fr_l44_2_the_account_button_opens_the_setup_sheet_in_demo() {
        let _guard = crate::app::services::test_guard();
        shared_ui().account_open.set(true);
        let open = texts(AccountSheets);
        assert!(open.contains(account::SETUP_TITLE) && open.contains(account::SETUP_LEAD), "{open}");
        assert!(!open.contains(account::DISCONNECT), "no 연결 해제 in demo: {open}");
        shared_ui().account_open.set(false);
    }

    /// FR-L44.2: with a main server chosen the button's sheet is 계정.
    #[test]
    fn fr_l44_2_the_account_button_opens_the_account_sheet_with_a_server() {
        let _guard = crate::app::services::test_guard();
        let _server = crate::app::demo::test_state::with_server();
        shared_ui().account_open.set(true);
        let open = texts(AccountSheets);
        shared_ui().account_open.set(false);
        assert!(open.contains(account::ACCOUNT_TITLE) && open.contains(account::DISCONNECT), "{open}");
        assert!(!open.contains(account::SETUP_LEAD), "no setup with a server: {open}");
    }

    /// FR-L44.5: the 계정 sheet's rows.
    #[test]
    fn fr_l44_5_the_account_sheet_has_the_user_the_server_and_disconnect() {
        let _guard = crate::app::services::test_guard();
        let all = texts(account_sheet);
        for want in [account::NO_NAME, account::SERVER_ROW, account::DISCONNECT, account::DISCONNECT_NOTE] {
            assert!(all.contains(want), "missing {want}: {all}");
        }
    }

    /// FR-L44.7: 계정 shows the owner's name with the 이름 field and 저장; 메인 서버 설정 (demo)
    /// has no name field.
    #[test]
    fn fr_l44_7_the_account_sheet_edits_the_name_with_a_server_only() {
        let _guard = crate::app::services::test_guard();
        shared_ui().live.owner_name.set(Some("octocat".into()));
        let all = texts(account_sheet);
        for want in ["octocat", account::NAME_ROW, account::NAME_SAVE, account::NAME_HINT] {
            assert!(all.contains(want), "missing {want}: {all}");
        }
        assert!(!all.contains(account::NO_NAME), "{all}");
        let setup = texts(setup);
        assert!(!setup.contains(account::NAME_HINT) && !setup.contains(account::NAME_PLACEHOLDER), "{setup}");
    }
}
