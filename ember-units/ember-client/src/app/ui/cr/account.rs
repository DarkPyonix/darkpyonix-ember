//! The account button's sheets (SPEC `FR-L44`, INTENT D68, #1443; mockup `setupSheet` and
//! `accountSheet`): 메인 서버 설정 while the app runs on demo data, 계정 once a main server is
//! chosen. Texts and what each 연결 saves are in `crate::app::account`; the hub and the
//! hand-typed parts are `super::hub_pairing` and `super::this_device`.

#![allow(non_snake_case)]

use compose_rust::ui::Modifier;
use compose_rust::Alignment;

use super::components::{AppButton, ButtonKind, EmberSheet, InsetPanel, Label};
use super::theme::*;
use crate::app::account::{self, Choice, LocalServer};
use crate::app::config::AppPlatform;
use crate::app::services::try_services;
use crate::app::ui::coexist::shared_ui;
use crate::app::ui::shell::{avatar_initial, DEMO_USER};

/// The sheet of the account button, mounted once by the shell: 메인 서버 설정 in demo, 계정
/// with a server chosen (FR-L44.2). Open while `SharedUi::account_open` is set.
pub fn AccountSheets() {
    let open_state = shared_ui().account_open;
    let open = open_state.get();
    let dismiss = move || open_state.set(false);
    if crate::app::demo::is_active() {
        EmberSheet(account::SETUP_TITLE, open, dismiss, None, SetupContent);
    } else {
        EmberSheet(account::ACCOUNT_TITLE, open, dismiss, None, AccountContent);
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
pub fn SetupContent() {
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
        Section(account::HUB_TITLE, super::hub_pairing::SUBTITLE, || super::hub_pairing::HubPairingSection(!fixed));
        { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };
        Section(account::MANUAL_TITLE, account::MANUAL_SUBTITLE, || super::this_device::ManualSection(!fixed));
    }) };
}

/// 계정 (FR-L44.5): the user, the server with its state and 연결 해제, and what disconnecting
/// does.
pub fn AccountContent() {
    let p = ember_theme().palette;
    let fixed = crate::app::server_fixed_by_env();
    let (name, _) = DEMO_USER;
    let (line, lit) = super::shell::account_server_line();
    { use ::compose_rust::ui::Column; Column!(spacing = SP[3], modifier = Modifier::new().fill_max_width().padding(SP[4]), {
        { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
            { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new()
                    .size(28.0, 28.0)
                    .background(paint(p.blue.strong))
                    .corner_radius(14.0), alignment = Alignment::Center, {
                Label(&avatar_initial(name), Fs::Sm, Weight::Semibold, Some(paint(compose_rust::Color::rgb(0xffffff))), None);
            }) };
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[2])) };
            Label(name, Fs::Md, Weight::Semibold, Some(paint(p.text)), Some(1));
        }) };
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
        let all = texts(SetupContent);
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
        let none = texts(SetupContent);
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
        let all = texts(AccountContent);
        for want in [DEMO_USER.0, account::SERVER_ROW, account::DISCONNECT, account::DISCONNECT_NOTE] {
            assert!(all.contains(want), "missing {want}: {all}");
        }
    }
}
