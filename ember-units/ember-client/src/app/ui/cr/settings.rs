//! compose-rust settings sheet (#220 phase 8): theme preference (FR-L28), editor keymap and
//! shortcut reference (FR-L30), archived-session visibility (FR-L9), starting at login (FR-P8
//! (4b)), the installed web-screen apps (FR-L41.2), the owner's time zone and language on the
//! server (FR-S27), the editor server settings for the owner (FR-W7), updates (NFR-R2), and
//! server/data paths.

#![allow(non_snake_case)]

use std::cell::Cell;
use std::rc::Rc;

use compose_rust::runtime::{key, mutable_state_of, remember};
use compose_rust::ui::Modifier;
use compose_rust::{Alignment, ShapeRole, TypeRole};

use super::components::{
    AppButton, ButtonKind, Choice, ChoiceButton, ChoiceRow, Clickable, EmberSheet, InsetPanel, Label, Pill, PillTone,
    SheetFooter, Txt,
};
use super::theme::*;
use crate::app::services::try_services;
use crate::app::ui::coexist::shared_ui;
use crate::app::ui::keymap::{Action, Keymap, Os};

/// What 연결 및 저장소 shows for the main server while the app runs on demo data (FR-L44.1).
pub const NO_SERVER: &str = "없음 (데모 데이터로 실행 중)";
/// The section of starting at login (FR-P8 (4b)).
pub const START_TITLE: &str = "시작";
pub const START_SUBTITLE: &str = "로그인하면 Ember를 열고, 지난번에 열려 있던 에디터와 IDE 창을 다시 엽니다.";
/// The switch of starting at login.
pub const START_AT_LOGIN: &str = "로그인할 때 Ember 시작";

/// One row of the shortcut reference table (`Action::ALL`) for `keymap` on `os`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutRow {
    pub action: Action,
    pub label: &'static str,
    pub chord: String,
}

/// All bound shortcuts for `keymap` on `os` (unbound actions are omitted).
pub fn shortcut_rows(keymap: Keymap, os: Os) -> Vec<ShortcutRow> {
    Action::ALL
        .into_iter()
        .filter_map(|action| {
            let chord = keymap.hint(action, os);
            if chord.is_empty() {
                None
            } else {
                let label = match action {
                    Action::Find => keymap.find_label(),
                    Action::Palette => keymap.palette_label(),
                    other => other.label(),
                };
                Some(ShortcutRow { action, label, chord })
            }
        })
        .collect()
}

/// `content` composed anew each time `open` turns true: what it remembers and loads starts over,
/// so a list read at an earlier opening is read again (#1549). It stays as it was while closed, for
/// the sheet's way out, and nothing is composed before the first opening.
fn PerOpening(open: bool, content: impl FnOnce()) {
    let seen = remember(|| Rc::new(Cell::new((false, 0u32))));
    let (was_open, openings) = seen.get();
    let openings = if open && !was_open { openings + 1 } else { openings };
    seen.set((open, openings));
    if openings > 0 {
        key(openings, content);
    }
}

/// The settings modal (`EmberSheet`), composed with `open` and `on_dismiss`. Its sections read
/// their lists at each opening.
pub fn SettingsSheet(open: bool, on_dismiss: impl FnMut() + Clone + 'static) {
    let close_footer = on_dismiss.clone();
    // FR-L32: the body scrolls between the fixed title row and 닫기 (#1484).
    let w = crate::app::ui::window_size::current_window_size();
    let body_h = super::components::sheet_body_max_height(w.width_dp, w.height_dp, false, super::components::SHEET_HEADER_CHROME_H + super::components::SHEET_FOOTER_H);
    let body_scroll = compose_rust::ui::remember_scroll_state();
    EmberSheet("설정", open, on_dismiss, None, move || {
        { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(scroll_state = &body_scroll, modifier = Modifier::new().fill_max_width().max_height(body_h), content = move || PerOpening(open, SettingsContent)) };
        SheetFooter(move || {
            let dismiss = close_footer.clone();
            AppButton("닫기", None, ButtonKind::Default, true, true, false, dismiss);
        });
    });
}

/// Body of the settings sheet: theme (FR-L28), keymap (FR-L30), archived sessions (FR-L9), the
/// editor server settings (FR-W7), and server/data paths. There is no device-wide default IDE:
/// the chooser remembers the last pick per project (FR-W7b), and the default for a project with
/// no pick is the server's editor settings (`default_ide`, FR-W7, INTENT D56), edited in the
/// "에디터 서버" section by the owner.
pub fn SettingsContent() {
    let theme = ember_theme();
    let p = theme.palette;
    let ui = shared_ui().clone();
    let current_theme = ui.theme_pref.get();
    let prefs = ui.prefs.get();
    let current_keymap = prefs.keymap;
    let show_archived = ui.show_archived.get();
    let start_at_login = prefs.start_at_login;
    let desktop = try_services().is_none_or(|s| s.config.platform == crate::app::config::AppPlatform::Desktop);
    let shortcuts_open = remember(|| mutable_state_of(false));

    let (server_url, data_dir) = match try_services() {
        Some(s) => (
            // On demo data no server is chosen (FR-L44.1).
            if s.demo.is_some() { NO_SERVER.to_string() } else { s.config.server_url.clone() },
            s.config
                .data_dir
                .as_ref()
                .map(|d| d.display().to_string())
                .unwrap_or_else(|| "메모리 전용".to_string()),
        ),
        None => ("http://127.0.0.1:8880".to_string(), "기본 경로".to_string()),
    };

    { use ::compose_rust::ui::Column; Column!(spacing = SP[3], modifier = Modifier::new().fill_max_width().padding(SP[4]), {
            // 1. Theme preference (FR-L28)
            SectionBlock("화면 테마", "앱 전체의 색상 모드를 선택합니다.", || {
                ChoiceRow(|| {
                    for pref in [ThemePref::System, ThemePref::Light, ThemePref::Dark] {
                        let u = ui.clone();
                        ChoiceButton(pref.label(), Choice::Radio, current_theme == pref, true, true, move || {
                            u.set_theme_pref(pref);
                        });
                    }
                });
            });

            { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };

            // 2. Editor keymap (FR-L30)
            SectionBlock(
                "에디터 단축키",
                "Ember 에디터의 기본 단축키 체계를 선택합니다.",
                || {
                    { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                        // The choices wrap in the room the table button leaves: a zero width
                        // keeps a weighted child from asking for its whole line first.
                        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0).width(0.0), {
                            ChoiceRow(|| {
                                for km in Keymap::ALL {
                                    let u = ui.clone();
                                    ChoiceButton(km.label(), Choice::Radio, current_keymap == km, true, true, move || {
                                        u.update_prefs(|pr| pr.keymap = km);
                                    });
                                }
                            });
                        }) };
                        let toggle = shortcuts_open;
                        let is_open = shortcuts_open.get();
                        AppButton(
                            if is_open { "단축키 표 접기" } else { "단축키 표 보기" },
                            None,
                            ButtonKind::Default,
                            true,
                            true,
                            false,
                            move || toggle.set(!is_open),
                        );
                    }) };
                    if shortcuts_open.get() {
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(SP[1])) };
                        ShortcutTableView(current_keymap, Os::current());
                    }
                },
            );

            { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };

            // 3. Archived sessions visibility (FR-L9)
            SectionBlock(
                "세션 목록",
                "보관 처리된 이전 세션을 목록에 함께 표시합니다.",
                || {
                    let u = ui.clone();
                    SwitchRow("보관된 세션 표시", show_archived, move || u.set_show_archived(!show_archived));
                },
            );

            // Starting at login (FR-P8 (4b)): the desktop app only; a phone has no login item.
            if desktop {
                { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };
                SectionBlock(START_TITLE, START_SUBTITLE, || {
                    let u = ui.clone();
                    SwitchRow(START_AT_LOGIN, start_at_login, move || {
                        let on = !start_at_login;
                        u.update_prefs(|pr| pr.start_at_login = on);
                        crate::app::login_start::apply(on);
                    });
                });
            }

            // Installed web-screen apps: the desktop app (FR-L41.2), and a phone whose home screen
            // Ember can ask (FR-L41.6).
            let phone = ember_platform::home_screen::current().is_some();
            if desktop || phone {
                { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };
                SectionBlock(
                    crate::app::installed_apps::TITLE,
                    if phone { crate::app::home_apps::SUBTITLE } else { crate::app::installed_apps::SUBTITLE },
                    super::apps::AppsSection,
                );
            }

            // The owner's time zone and language on the server (FR-S27), under the login switch
            // as in the mockup's settings sheet.
            { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };
            { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
                super::owner_preferences::OwnerPreferencesRows();
            }) };

            { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };

            // 5. Per-device scope (FR-N8, #817)
            SectionBlock(
                "기기 권한",
                "서버에 등록된 기기마다 할 수 있는 작업을 정합니다.",
                super::device_scope::DeviceScopeSection,
            );

            { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };

            // 6. The editor server settings, owner only (FR-W7, INTENT D56)
            SectionBlock(
                super::editor_settings::TITLE,
                super::editor_settings::SUBTITLE,
                super::editor_settings::EditorServerSection,
            );

            { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };

            // 7. Updates of the installed app (NFR-R2, #880)
            SectionBlock(
                super::self_update::TITLE,
                super::self_update::SUBTITLE,
                super::self_update::SelfUpdateSection,
            );

            { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };

            // 8. Connection & local storage info
            SectionBlock("연결 및 저장소", "현재 연결된 메인 서버 주소와 로컬 데이터 폴더입니다.", || {
                InsetPanel(true, || {
                    { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
                        InfoRow("메인 서버", &server_url);
                        InfoRow("데이터 경로", &data_dir);
                    }) };
                });
            });
        }) };
}

fn SectionBlock(title: &str, subtitle: &str, content: impl FnOnce()) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
        Label(title, Fs::Md, Weight::Semibold, Some(paint(p.text)), Some(1));
        Label(subtitle, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(2.0)) };
        content();
    }) };
}

/// A row that turns a setting on and off: its label, and 켜짐 or 꺼짐 at the end. The whole row
/// is the switch.
fn SwitchRow(label: &str, on: bool, toggle: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    let label = label.to_owned();
    Clickable(
        Modifier::new()
            .fill_max_width()
            .height(H_BTN)
            .background(paint(p.surface_2))
            .squircle(CORNER_MD),
        Alignment::CenterStart,
        toggle,
        move || {
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[2])) };
                    Label(
                        &label,
                        Fs::Sm,
                        Weight::Medium,
                        Some(paint(p.text)),
                        Some(1),
                    );
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                    Pill(
                        if on { "켜짐" } else { "꺼짐" },
                        if on { PillTone::Green } else { PillTone::Grey },
                        true,
                    );
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[2])) };
                }) };
        },
    );
}

fn InfoRow(label: &str, value: &str) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width().height(24.0), {
            Label(label, Fs::Xs, Weight::Medium, Some(paint(p.text_2)), Some(1));
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
            Txt(value, TypeRole::Mono, Some(paint(p.text)), Some(1), None, None, None);
        }) };
}

fn ShortcutTableView(keymap: Keymap, os: Os) {
    let p = ember_theme().palette;
    let rows = shortcut_rows(keymap, os);
    InsetPanel(true, || {
        { use ::compose_rust::ui::Column; Column!(spacing = 4.0, modifier = Modifier::new().fill_max_width(), {
            for row in rows.iter().take(8) {
                { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width().height(24.0), {
                        Label(row.label, Fs::Xs, Weight::Regular, Some(paint(p.text_2)), Some(1));
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                        { use ::compose_rust::ui::Row; Row!(alignment = Alignment::Center, modifier = Modifier::new()
                                    .height(20.0)
                                    .background(paint(p.surface))
                                    .border(1.0, paint(p.line))
                                    .shape_role(ShapeRole::Full), {
                                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
                                Txt(
                                    &row.chord,
                                    TypeRole::Mono,
                                    Some(paint(p.text)),
                                    Some(1),
                                    None,
                                    None,
                                    None,
                                );
                                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
                            }) };
                    }) };
            }
        }) };
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use compose_rust::protocol::{decode_batch, Mutation, PropertyValue};
    use compose_rust::{Host, Recomposer};

    fn texts(mutations: &[Mutation<'_>]) -> Vec<String> {
        mutations
            .iter()
            .filter_map(|m| match m {
                Mutation::SetProp { value: PropertyValue::String(s), .. } => Some(s.to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn fr_l30_shortcut_rows_reflect_selected_keymap_and_os() {
        let vs_mac = shortcut_rows(Keymap::VsCode, Os::Mac);
        let jb_mac = shortcut_rows(Keymap::JetBrains, Os::Mac);
        assert!(vs_mac.iter().any(|r| r.action == Action::Find && r.label == "파일로 이동" && r.chord == "\u{2318}P"));
        assert!(jb_mac.iter().any(|r| r.action == Action::Find && r.label == "모든 곳에서 찾기" && r.chord == "\u{21E7}\u{21E7}"));
        assert!(vs_mac.iter().all(|r| !r.chord.is_empty()));
        assert!(jb_mac.iter().all(|r| !r.chord.is_empty()));
    }

    /// FR-L41.2 (#1549): the sheet's content starts over at each opening, so the 앱 list shows an
    /// app installed since the last one. Before the first opening nothing loads.
    #[test]
    fn fr_l41_2_the_settings_sections_start_over_at_each_opening() {
        use compose_rust::runtime::MutableState;
        // Of this test's thread, which composes: the Host takes a factory any thread may hold.
        thread_local! {
            static STARTS: Cell<i32> = const { Cell::new(0) };
            static SWITCH: Cell<Option<MutableState<bool>>> = const { Cell::new(None) };
        }
        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                let open = remember(|| mutable_state_of(false));
                SWITCH.set(Some(open));
                PerOpening(open.get(), || {
                    remember(|| STARTS.set(STARTS.get() + 1));
                });
            }))
        });
        host.rebuild().expect("rebuild");
        assert_eq!(STARTS.get(), 0, "nothing is composed before the first opening");
        let mut at = 0;
        for (open, want) in [(true, 1), (false, 1), (true, 2), (false, 2), (true, 3)] {
            SWITCH.get().expect("composed").set(open);
            at += 16_000_000;
            host.render_frame(at).expect("render");
            assert_eq!(STARTS.get(), want, "after open = {open}");
        }
    }

    #[test]
    fn fr_l28_fr_l30_settings_sheet_composes_and_updates_prefs() {
        let _guard = crate::app::services::test_guard();
        let ui = shared_ui();
        ui.set_theme_pref(ThemePref::System);
        ui.update_prefs(|p| {
            p.keymap = Keymap::VsCode;
        });
        ui.set_show_archived(false);

        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                SettingsSheet(true, || {});
            }))
        });
        let raw = host.rebuild().expect("rebuild").to_vec();
        let batch = decode_batch(&raw).expect("decode");
        let all = texts(&batch);
        for want in [
            "설정",
            "화면 테마",
            "시스템",
            "라이트",
            "다크",
            "에디터 단축키",
            "VS Code",
            "JetBrains",
            "보관된 세션 표시",
            "꺼짐",
            "메인 서버",
            "닫기",
        ] {
            assert!(all.iter().any(|t| t == want), "missing {want}: {all:?}");
        }
        // FR-L44.3: the server is set in 메인 서버 설정 only; 설정 has no 이 기기 section.
        for gone in ["이 기기", crate::app::ui::cr::this_device::PEER_ID_LABEL, crate::app::ui::cr::this_device::ADDR_LABEL] {
            assert!(!all.iter().any(|t| t == gone), "{gone} is in 메인 서버 설정 now: {all:?}");
        }
        // FR-W7: the demo is the owner, so the sheet has the editor server section's form.
        for want in [crate::app::ui::cr::editor_settings::TITLE, "Code OSE", "직접 스크립트", crate::app::ui::cr::editor_settings::LICENSE_URL, "IDE 기본값"] {
            assert!(all.iter().any(|t| t == want), "missing {want}: {all:?}");
        }
        // FR-W7b, INTENT D56: no device-wide default IDE; the chooser remembers per project and
        // the server's editor settings hold the default (FR-W7).
        // FR-S27: the demo is the owner, so the sheet has the time zone and language rows.
        {
            use crate::app::ui::cr::owner_preferences as prefs;
            for want in [prefs::TZ_TITLE, prefs::TZ_HINT, "서버 시간대 (Asia/Seoul)", prefs::LANG_TITLE, prefs::LANG_HINT, "한국어", "English"] {
                assert!(all.iter().any(|t| t == want), "missing {want}: {all:?}");
            }
        }
        for gone in ["기본 IDE", "매번 선택", "JetBrains Gateway"] {
            assert!(!all.iter().any(|t| t == gone), "{gone} is not in the settings: {all:?}");
        }

        // Updating theme, keymap and show_archived re-renders the sheet cleanly.
        ui.set_theme_pref(ThemePref::Dark);
        ui.update_prefs(|p| {
            p.keymap = Keymap::JetBrains;
        });
        ui.set_show_archived(true);

        let next = decode_batch(host.render_frame(16_000_000).expect("render")).expect("decode");
        let next_texts = texts(&next);
        assert!(next_texts.iter().any(|t| t == "켜짐"), "expected 켜짐 after toggling show_archived: {next_texts:?}");
        assert_eq!(ui.prefs.get_untracked().keymap, Keymap::JetBrains);
        assert_eq!(ui.theme_pref.get_untracked(), ThemePref::Dark);

        // Restore defaults for other tests.
        ui.set_theme_pref(ThemePref::System);
        ui.set_show_archived(false);
        ui.update_prefs(|p| {
            p.keymap = Keymap::VsCode;
        });
    }

    #[test]
    fn nfr_r2_settings_show_the_version_and_the_update_state() {
        use crate::app::self_update::{Stage, UpdateState};
        let _guard = crate::app::services::test_guard();
        let ui = shared_ui();
        let before = ui.self_update.get_untracked();
        ui.self_update.set(UpdateState::NotInstalled);

        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                SettingsSheet(true, || {});
            }))
        });
        let raw = host.rebuild().expect("rebuild").to_vec();
        let all = texts(&decode_batch(&raw).expect("decode"));
        for want in [
            "업데이트",
            "현재 버전",
            env!("CARGO_PKG_VERSION"),
            "업데이트 확인",
            "설치 프로그램으로 설치한 앱이 아니므로 업데이트를 확인하지 않습니다.",
        ] {
            assert!(all.iter().any(|t| t == want), "missing {want}: {all:?}");
        }
        assert!(!all.iter().any(|t| t == "업데이트 후 다시 시작"), "no restart without a downloaded update");

        ui.self_update.set(UpdateState::Ready("9.9.9".into()));
        let next = texts(&decode_batch(host.render_frame(16_000_000).expect("render")).expect("decode"));
        assert!(next.iter().any(|t| t == "업데이트 후 다시 시작"), "{next:?}");
        assert!(next.iter().any(|t| t == "새 버전 9.9.9을(를) 내려받았습니다. 다시 시작하면 적용됩니다."), "{next:?}");
        assert!(!next.iter().any(|t| t == "다운로드 페이지"), "{next:?}");

        ui.self_update.set(UpdateState::Failed { stage: Stage::Install, reason: "x".into() });
        let next = texts(&decode_batch(host.render_frame(32_000_000).expect("render")).expect("decode"));
        assert!(next.iter().any(|t| t == "다운로드 페이지"), "{next:?}");
        assert!(next.iter().any(|t| t.starts_with("업데이트를 설치하지 못했습니다.")), "{next:?}");

        ui.self_update.set(before);
    }

    /// Find the `Clickable` ancestor of the `Text` node carrying `label` and return its
    /// `(node_id, handler_id)` for `PropertyKind::OnPointer`.
    fn clickable_for_label(batch: &[Mutation<'_>], label: &str) -> (u32, u64) {
        use compose_rust::PropertyKind;
        use std::collections::HashMap;

        let mut parent_of: HashMap<u32, u32> = HashMap::new();
        let mut pointer_handlers: HashMap<u32, u64> = HashMap::new();
        let mut label_node: Option<u32> = None;

        for m in batch {
            match m {
                Mutation::Insert {
                    parent_id, node_id, ..
                } => {
                    parent_of.insert(*node_id, *parent_id);
                }
                Mutation::SetProp {
                    node_id,
                    property: PropertyKind::OnClick,
                    value: PropertyValue::Integer(h),
                } => {
                    pointer_handlers.insert(*node_id, *h as u64);
                }
                Mutation::SetProp {
                    node_id,
                    property: PropertyKind::Text,
                    value: PropertyValue::String(s),
                } if *s == label => {
                    label_node = Some(*node_id);
                }
                _ => {}
            }
        }

        let mut cur = label_node.unwrap_or_else(|| panic!("missing label node for {label}"));
        loop {
            if let Some(&h) = pointer_handlers.get(&cur) {
                return (cur, h);
            }
            cur = *parent_of
                .get(&cur)
                .unwrap_or_else(|| panic!("no Clickable ancestor for label {label}"));
        }
    }

    /// The renderer fires `OnClick` for a container `on_click` (compose-rust#372).
    fn pointer_up_event(node_id: u32, handler_id: u64) -> compose_rust::protocol::HostEvent<'static> {
        use compose_rust::protocol::HostEvent;
        use compose_rust::EventPayload;
        HostEvent::new(node_id, handler_id, EventPayload::Clicked)
    }

    #[test]
    fn fr_l28_fr_l30_clicking_settings_chips_updates_theme_keymap_and_archived() {
        let _guard = crate::app::services::test_guard();
        let ui = shared_ui();
        ui.set_theme_pref(ThemePref::System);
        ui.update_prefs(|p| {
            p.keymap = Keymap::VsCode;
        });
        ui.set_show_archived(false);

        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                SettingsSheet(true, || {});
            }))
        });
        let raw = host.rebuild().expect("rebuild").to_vec();
        let batch = decode_batch(&raw).expect("decode");

        // 1. Click "다크" theme chip -> theme_pref becomes Dark.
        let (node, handler) = clickable_for_label(&batch, "다크");
        host.dispatch(pointer_up_event(node, handler)).expect("click 다크");
        assert_eq!(ui.theme_pref.get_untracked(), ThemePref::Dark);

        // 2. Click "JetBrains" keymap chip -> prefs.keymap becomes JetBrains.
        let (node, handler) = clickable_for_label(&batch, "JetBrains");
        host.dispatch(pointer_up_event(node, handler)).expect("click JetBrains");
        assert_eq!(ui.prefs.get_untracked().keymap, Keymap::JetBrains);

        // 3. Click "꺼짐" archived toggle -> show_archived becomes true.
        let (node, handler) = clickable_for_label(&batch, "꺼짐");
        host.dispatch(pointer_up_event(node, handler)).expect("click 꺼짐");
        assert!(ui.show_archived.get_untracked());

        // Restore defaults.
        ui.set_theme_pref(ThemePref::System);
        ui.set_show_archived(false);
        ui.update_prefs(|p| {
            p.keymap = Keymap::VsCode;
        });
    }

    /// SPEC FR-P8 (4b): the 시작 section has the switch 로그인할 때 Ember 시작, on by default; the
    /// row turns `Prefs::start_at_login` off and on (a test build never touches the OS entry:
    /// `login_start::login_action`).
    #[test]
    fn fr_p8_login_settings_switch_turns_start_at_login_off_and_on() {
        let _guard = crate::app::services::test_guard();
        let ui = shared_ui();
        ui.update_prefs(|p| p.start_at_login = true);
        // The archived row reads 켜짐 too, so the start row is the only 꺼짐 once it is off.
        ui.set_show_archived(true);

        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                SettingsSheet(true, || {});
            }))
        });
        let raw = host.rebuild().expect("rebuild").to_vec();
        let batch = decode_batch(&raw).expect("decode");
        let all = texts(&batch);
        for want in [START_TITLE, START_SUBTITLE, START_AT_LOGIN, crate::app::installed_apps::TITLE, crate::app::installed_apps::SUBTITLE] {
            assert!(all.iter().any(|t| t == want), "missing {want}: {all:?}");
        }
        assert!(!all.iter().any(|t| t == "꺼짐"), "both switches are on: {all:?}");

        let (node, handler) = clickable_for_label(&batch, START_AT_LOGIN);
        // The click's own batch carries the recomposition; a frame after it has the rest.
        let (clicked, _) = host.dispatch(pointer_up_event(node, handler)).expect("click the switch");
        let mut next = texts(&decode_batch(clicked).expect("decode"));
        assert!(!ui.prefs.get_untracked().start_at_login);
        next.extend(texts(&decode_batch(host.render_frame(16_000_000).expect("render")).expect("decode")));
        assert!(next.iter().any(|t| t == "꺼짐"), "the switch reads 꺼짐: {next:?}");

        ui.update_prefs(|p| p.start_at_login = true);
        assert!(ui.prefs.get_untracked().start_at_login);
        ui.set_show_archived(false);
    }

    /// FR-L32 (#1484): the 설정 sheet's body is a scroll column no taller than the sheet's room
    /// after its header and footer, and 닫기 sits outside it, so the 에디터 서버 section and the
    /// footer are reachable in a window shorter than the content.
    #[test]
    fn fr_l32_the_settings_sheet_body_scrolls_between_its_header_and_footer() {
        let source = include_str!("settings.rs");
        let production = &source[..source.find("#[cfg(test)]").unwrap()];
        let sheet = &production[production.find("pub fn SettingsSheet(").unwrap()..production.find("pub fn SettingsContent(").unwrap()];
        assert!(sheet.contains("sheet_body_max_height(w.width_dp, w.height_dp, false, super::components::SHEET_HEADER_CHROME_H + super::components::SHEET_FOOTER_H)"));
        let scroll = sheet.find("ScrollColumn!(scroll_state = &body_scroll, modifier = Modifier::new().fill_max_width().max_height(body_h), content = move || PerOpening(open, SettingsContent))").expect("the body scrolls");
        let footer = sheet.find("SheetFooter(").expect("the footer");
        assert!(scroll < footer, "닫기 follows the scroll column, outside it");
    }
}
