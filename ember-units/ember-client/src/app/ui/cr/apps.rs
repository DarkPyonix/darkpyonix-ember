//! The 앱 section of the settings sheet (SPEC `FR-L41.2`, #1243): the web-screen apps installed
//! on this computer, each with 열기 and 제거, and the server's web screens with an install
//! button per build mode. Removing asks first, then deletes the OS entry and the app's files.
//! On a phone an app also says whether its shortcut is on the home screen (`FR-L41.6` (5)). Logic
//! and texts in `app/installed_apps.rs` and `app/home_apps.rs`.

#![allow(non_snake_case)]

use compose_rust::runtime::{launched_effect, mutable_state_of, remember, MutableState};
use compose_rust::ui::Modifier;
use compose_rust::{Alignment, TypeRole};

use ember_platform::app_entry::{AppMode, InstallRecord};

use super::components::{AppButton, ButtonKind, EmberCard, InsetPanel, Label, Pill, PillTone, Txt, WrapLabel};
use super::session::ICON_GLOBE_SVG;
use super::shell::NavIcon;
use super::theme::*;
use crate::app::home_apps::{self, HomeList, OnHome};
use crate::app::installed_apps::*;
use crate::app::native_app;
use crate::app::services::{run_shared, try_services};
use crate::app::web_window::{self, Target};
use crate::core::api::{NativeStatus, WebScreen};

/// A list that loads.
#[derive(Debug, Clone, PartialEq)]
pub enum Load<T> {
    Loading,
    Ready(T),
    Failed(String),
}

/// Where the install of a screen's native app stands.
#[derive(Debug, Clone, PartialEq)]
pub enum NativeStep {
    Checking,
    /// The report is shown, and 빌드하고 설치 waits for a click.
    Checked(NativeStatus),
    Building,
}

/// The section's state, shared by its buttons.
#[derive(Clone, Copy)]
pub struct AppsState {
    pub installed: MutableState<Load<Vec<InstallRecord>>>,
    pub screens: MutableState<Load<Vec<WebScreen>>>,
    /// What a phone's home screen holds; `None` on a computer.
    pub home: MutableState<Option<HomeList>>,
    /// What is running (설치하는 중입니다, 제거하는 중입니다); a click meanwhile does nothing.
    pub busy: MutableState<Option<&'static str>>,
    /// The app whose 제거 waits for 제거하기.
    pub confirm: MutableState<Option<String>>,
    pub error: MutableState<Option<String>>,
    /// The screen whose native app is looked at or built.
    pub native: MutableState<Option<(String, NativeStep)>>,
    /// Whether the PWA window is beside this binary ([`web_window_present`]): without it 열기
    /// and the install buttons are disabled with [`WINDOW_MISSING`].
    pub window: bool,
}

impl AppsState {
    /// The state, remembered in the composition, both lists loading.
    pub fn remember() -> AppsState {
        AppsState::remember_with(Load::Loading, Load::Loading, remember(web_window_present))
    }

    /// The state with these lists to start from.
    pub fn remember_with(installed: Load<Vec<InstallRecord>>, screens: Load<Vec<WebScreen>>, window: bool) -> AppsState {
        AppsState {
            installed: remember(move || mutable_state_of(installed)),
            screens: remember(move || mutable_state_of(screens)),
            home: remember(|| mutable_state_of(None)),
            busy: remember(|| mutable_state_of(None)),
            confirm: remember(|| mutable_state_of(None)),
            error: remember(|| mutable_state_of(None)),
            native: remember(|| mutable_state_of(None)),
            window,
        }
    }
}

fn load(st: AppsState) {
    if try_services().is_none() {
        st.installed.set(Load::Ready(vec![]));
        st.screens.set(Load::Ready(vec![]));
        return;
    }
    run_shared(list(), move |v| st.installed.set(Load::Ready(v)));
    run_shared(home_list(), move |home| st.home.set(home));
    run_shared(async move { crate::app::services::services().web_screens().await }, move |r| {
        st.screens.set(match r {
            Ok(v) => Load::Ready(v),
            Err(e) => Load::Failed(format!("웹 화면을 불러오지 못했습니다: {e}")),
        })
    });
}

fn start(st: AppsState, what: &'static str) -> bool {
    if st.busy.get_untracked().is_some() || try_services().is_none() {
        return false;
    }
    st.busy.set(Some(what));
    st.error.set(None);
    true
}

fn finish(st: AppsState, r: Result<Vec<InstallRecord>, AppError>) {
    st.busy.set(None);
    match r {
        Ok(v) => st.installed.set(Load::Ready(v)),
        Err(e) => st.error.set(Some(error_text(&e))),
    }
}

fn do_install(st: AppsState, screen: WebScreen, mode: AppMode) {
    if mode == AppMode::Native {
        check_native(st, screen.id);
    } else if start(st, INSTALLING) {
        run_shared(install(screen, mode, None), move |r| finish(st, r));
    }
}

/// Shows what the screen's native app would lose, before anything is built.
fn check_native(st: AppsState, screen: String) {
    if try_services().is_none() || matches!(st.native.get_untracked(), Some((_, NativeStep::Building))) {
        return;
    }
    st.error.set(None);
    st.native.set(Some((screen.clone(), NativeStep::Checking)));
    run_shared(native_app::check(screen.clone()), move |r| {
        // Another screen was chosen, or 취소 clicked, meanwhile.
        if st.native.get_untracked() != Some((screen.clone(), NativeStep::Checking)) {
            return;
        }
        match r {
            Ok(status) => st.native.set(Some((screen, NativeStep::Checked(status)))),
            Err(e) => {
                st.native.set(None);
                st.error.set(Some(error_text(&e)));
            }
        }
    });
}

/// Builds and installs the native app. Other apps can be installed and removed meanwhile.
fn build_native(st: AppsState, screen: WebScreen) {
    if try_services().is_none() {
        return;
    }
    st.error.set(None);
    st.native.set(Some((screen.id.clone(), NativeStep::Building)));
    run_shared(install(screen, AppMode::Native, None), move |r| {
        st.native.set(None);
        match r {
            Ok(v) => st.installed.set(Load::Ready(v)),
            Err(e) => st.error.set(Some(error_text(&e))),
        }
    });
}

/// The height the words of a page scroll in.
const WORDS_HEIGHT: f32 = 160.0;

/// What a native app of the page holds and loses, or why the server cannot build it, with the
/// button that builds it (SPEC `FR-L41.5` (5)). `captured`: the page is as its window shows it,
/// not as its file is.
pub fn NativeCheck(status: &NativeStatus, captured: bool, build: impl FnMut() + 'static, cancel: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
        if captured {
            WrapLabel(native_app::CAPTURED, Fs::Sm, Weight::Regular, Some(paint(p.text)), None);
        } else if native_app::has_scripts(status) {
            WrapLabel(native_app::FROM_WINDOW, Fs::Sm, Weight::Regular, Some(paint(p.text)), None);
        }
        WrapLabel(&native_app::contents_line(&status.contents), Fs::Xs, Weight::Regular, Some(paint(p.text_2)), None);
        if !status.contents.text.is_empty() {
            { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(modifier = Modifier::new().fill_max_width().max_height(WORDS_HEIGHT).background(paint(p.surface_2)).padding(SP[1]), {
                WrapLabel(&status.contents.text, Fs::Xs, Weight::Regular, Some(paint(p.text_2)), None);
            }) };
        }
        WrapLabel(native_app::verdict_line(status.report.verdict), Fs::Sm, Weight::Regular, Some(paint(p.text)), None);
        for lost in &status.report.items {
            WrapLabel(&native_app::lost_line(lost), Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
        }
        if let Some(reason) = &status.reason {
            WrapLabel(&native_app::reason_line(reason), Fs::Sm, Weight::Regular, Some(paint(p.red.strong)), None);
        }
        { use ::compose_rust::ui::Row; Row!(spacing = SP[1], {
            AppButton(native_app::BUILD, None, ButtonKind::Primary, true, status.reason.is_none(), false, build);
            AppButton(CANCEL, None, ButtonKind::Default, true, true, false, cancel);
        }) };
    }) };
}

fn do_remove(st: AppsState, id: String) {
    st.confirm.set(None);
    if start(st, REMOVING) {
        run_shared(remove(id), move |r| finish(st, r));
    }
}

fn do_add(st: AppsState, app: InstallRecord) {
    st.error.set(None);
    run_shared(add_to_home(app), move |r| {
        if let Err(e) = r {
            st.error.set(Some(error_text(&e)));
        }
    });
}

fn do_open(st: AppsState, app: &InstallRecord) {
    st.error.set(None);
    if let Err(e) = open(app) {
        st.error.set(Some(error_text(&e)));
    }
}

/// A web screen in a conversation (FR-L41.4 (6), mockup `.webcard`): its title and the button
/// that opens its window, or `why` it cannot open here.
pub fn WebCard(target: Target, why: Option<&'static str>) {
    let p = ember_theme().palette;
    EmberCard(false, true, None, Some(SP[2]), None, move || {
        let title = target.title.as_str();
        let open = target.clone();
        { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
            NavIcon(ICON_GLOBE_SVG, p.text_2.to_argb(), 18.0);
            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
                Label(title, Fs::Sm, Weight::Semibold, Some(paint(p.text)), Some(1));
                Label(why.unwrap_or("웹 화면"), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
            }) };
            AppButton(web_window::OPEN_CARD, None, ButtonKind::Default, true, why.is_none(), false, move || {
                web_window::open_or_notice(open.clone())
            });
        }) };
    });
}

/// The section: loads its lists when it is composed, which 설정 does at each opening, when the app
/// comes back to the foreground and when the user took a shortcut, then [`AppsBody`].
pub fn AppsSection() {
    let st = AppsState::remember();
    let background = compose_rust::use_app_lifecycle() == compose_rust::AppLifecycle::Background;
    launched_effect((background, home_apps::TAKEN.get()), move || {
        let st = st;
        async move {
            if !background {
                load(st)
            }
        }
    });
    AppsBody(st);
}

/// The section's rows for `st`.
pub fn AppsBody(st: AppsState) {
    let p = ember_theme().palette;
    let installed = st.installed.get();
    let confirm = st.confirm.get();
    let home = st.home.get();
    InsetPanel(true, || {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
            match &installed {
                Load::Loading => Label(LOADING, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1)),
                Load::Failed(t) => Label(t, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(2)),
                Load::Ready(list) if list.is_empty() => Label(NO_APPS, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1)),
                Load::Ready(list) => {
                    for app in list {
                        let not_on_home = home.as_ref().is_some_and(|h| h.place_of(&app.id) == OnHome::No);
                        { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
                                Label(&app.title, Fs::Sm, Weight::Medium, Some(paint(p.text)), Some(1));
                                { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, {
                                    Pill(mode_label(app.mode), PillTone::Grey, true);
                                    Txt(&app.id, TypeRole::Mono, Some(paint(p.muted)), Some(1), None, None, None);
                                }) };
                                if not_on_home {
                                    Label(home_apps::NOT_ON_HOME, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                                }
                            }) };
                            let (this, can_open) = (app.clone(), st.window || app.mode == AppMode::Native);
                            AppButton(OPEN, None, ButtonKind::Default, true, can_open, false, move || do_open(st, &this));
                            let id = app.id.clone();
                            AppButton(REMOVE, None, ButtonKind::Destructive, true, true, false, move || {
                                st.confirm.set(Some(id.clone()))
                            });
                        }) };
                        // Its own line: a phone's row has no room for a third button.
                        if not_on_home {
                            let this = app.clone();
                            AppButton(home_apps::ADD_TO_HOME, None, ButtonKind::Default, true, true, false, move || do_add(st, this.clone()));
                        }
                        if confirm.as_deref() == Some(app.id.as_str()) {
                            let question = if home.is_some() { home_apps::remove_question(&app.title) } else { remove_question(&app.title) };
                            Label(&question, Fs::Xs, Weight::Regular, Some(paint(p.text_2)), Some(3));
                            { use ::compose_rust::ui::Row; Row!(spacing = SP[1], {
                                let id = app.id.clone();
                                AppButton(REMOVE_CONFIRM, None, ButtonKind::Destructive, true, true, false, move || {
                                    do_remove(st, id.clone())
                                });
                                AppButton(CANCEL, None, ButtonKind::Default, true, true, false, move || st.confirm.set(None));
                            }) };
                        }
                    }
                }
            }
        }) };
    });
    if home.as_ref().is_some_and(|h| !h.can_pin) {
        WrapLabel(home_apps::CANNOT_PIN, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
    }
    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(SP[1])) };
    Label(SCREENS_HEADING, Fs::Sm, Weight::Semibold, Some(paint(p.text)), Some(1));
    let screens = st.screens.get();
    InsetPanel(true, || {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
            match (&screens, &installed) {
                (Load::Failed(t), _) => Label(t, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(2)),
                (Load::Ready(all), Load::Ready(have)) => {
                    let rows = screen_rows(all, have, ember_platform::os::current());
                    if rows.is_empty() {
                        Label(NO_SCREENS, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1));
                    }
                    for row in rows {
                        let Some(screen) = all.iter().find(|s| s.id == row.screen).cloned() else { continue };
                        Label(&row.title, Fs::Sm, Weight::Medium, Some(paint(p.text)), Some(1));
                        { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                            let target = Target::of(&screen);
                            AppButton(web_window::OPEN_ROW, None, ButtonKind::Default, true, st.window, false, move || {
                                web_window::open_or_notice(target.clone())
                            });
                            for offer in &row.offers {
                                if let Offer::Install(mode) = offer {
                                    let (screen, mode) = (screen.clone(), *mode);
                                    AppButton(&install_label(mode), None, ButtonKind::Default, true, st.window || mode == AppMode::Native, false, move || {
                                        do_install(st, screen.clone(), mode)
                                    });
                                }
                            }
                        }) };
                        match st.native.get() {
                            Some((id, step)) if id == row.screen => match step {
                                NativeStep::Checking => Label(native_app::CHECKING, Fs::Xs, Weight::Regular, Some(paint(p.text_2)), Some(1)),
                                NativeStep::Building => WrapLabel(native_app::BUILDING, Fs::Xs, Weight::Regular, Some(paint(p.text_2)), None),
                                NativeStep::Checked(status) => {
                                    let screen = screen.clone();
                                    NativeCheck(&status, false, move || build_native(st, screen.clone()), move || st.native.set(None))
                                }
                            },
                            _ => {}
                        }
                        for offer in &row.offers {
                            if let Offer::Unavailable(why) = offer {
                                Label(why, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
                            }
                        }
                    }
                }
                _ => Label(SCREENS_LOADING, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1)),
            }
        }) };
    });
    if !st.window {
        Label(WINDOW_MISSING, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
    }
    if let Some(t) = st.busy.get() {
        Label(t, Fs::Xs, Weight::Regular, Some(paint(p.text_2)), Some(1));
    }
    if let Some(t) = st.error.get() {
        WrapLabel(&t, Fs::Xs, Weight::Regular, Some(paint(p.red.strong)), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::api::WebSource;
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

    /// SPEC FR-L41.2: the 앱 list shows each installed app with its mode, 열기 and 제거; the install
    /// part offers the modes a screen has left, and says why a CLI's page has no offline page.
    #[test]
    fn fr_l41_2_apps_list_shows_installed_apps_and_install_buttons() {
        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                let st = AppsState::remember_with(
                    Load::Ready(vec![InstallRecord {
                    id: "sales-board".into(),
                    screen: "s1".into(),
                    mode: AppMode::OnlinePage,
                    title: "Sales Board".into(),
                    entry: None,
                    icon: None,
                    paths: vec![],
                    port: None,
                }]),
                    Load::Ready(vec![
                    WebScreen {
                        id: "s1".into(),
                        title: "Sales Board".into(),
                        source: WebSource::Files { computer: "c".into(), root: "/w".into(), entry: "index.html".into() },
                        session: None,
                        created_at: 0,
                    },
                    WebScreen {
                        id: "s3".into(),
                        title: "Notes".into(),
                        source: WebSource::Files { computer: "c".into(), root: "/n".into(), entry: "index.html".into() },
                        session: None,
                        created_at: 0,
                    },
                    WebScreen { id: "s2".into(), title: "CLI 화면".into(), source: WebSource::Cli { cli: "t".into() }, session: None, created_at: 0 },
                ]),
                    true,
                );
                AppsBody(st);
            }))
        });
        let raw = host.rebuild().expect("rebuild").to_vec();
        let mut all = texts(&decode_batch(&raw).expect("decode"));
        all.extend(texts(&decode_batch(host.render_frame(16_000_000).expect("render")).expect("decode")));
        for want in ["Sales Board", web_window::OPEN_ROW, "sales-board", "온라인 페이지", OPEN, REMOVE, SCREENS_HEADING, "CLI 화면", "오프라인 페이지로 설치", "온라인 페이지로 설치", "네이티브 (dioxus-compose)로 설치", OFFLINE_NEEDS_SERVER, NATIVE_NEEDS_SERVER] {
            assert!(all.iter().any(|t| t == want), "missing {want}: {all:?}");
        }
        assert!(!all.iter().any(|t| t == NO_APPS), "{all:?}");
    }

    /// The section's texts on a phone whose home screen is `home`.
    fn on_phone(home: HomeList) -> Vec<String> {
        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(move || {
            let home = home.clone();
            Box::new(Recomposer::new(move || {
                let app = |id: &str| InstallRecord {
                    id: id.into(),
                    screen: id.into(),
                    mode: AppMode::OnlinePage,
                    title: id.into(),
                    entry: None,
                    icon: None,
                    paths: vec![],
                    port: None,
                };
                let st = AppsState::remember_with(Load::Ready(vec![app("one"), app("two")]), Load::Ready(vec![]), true);
                let home = home.clone();
                remember(move || st.home.set(Some(home)));
                AppsBody(st);
            }))
        });
        let raw = host.rebuild().expect("rebuild").to_vec();
        texts(&decode_batch(&raw).expect("decode"))
    }

    /// SPEC FR-L41.6 (5): an app without a shortcut says so and offers it, the other does not, and a
    /// launcher that cannot pin is named once.
    #[test]
    fn fr_l41_6_the_list_says_which_app_is_not_on_the_home_screen() {
        let count = |all: &[String], text: &str| all.iter().filter(|t| *t == text).count();
        let all = on_phone(HomeList::of(&["one"], true));
        assert!(count(&all, home_apps::NOT_ON_HOME) > 0, "{all:?}");
        let (add, open) = (count(&all, home_apps::ADD_TO_HOME), count(&all, OPEN));
        assert!(add > 0 && open == 2 * add, "one button for the two apps: {all:?}");
        assert_eq!(count(&all, home_apps::CANNOT_PIN), 0);
        let all = on_phone(HomeList::of(&[], false));
        assert_eq!((count(&all, home_apps::NOT_ON_HOME), count(&all, home_apps::ADD_TO_HOME)), (0, 0), "{all:?}");
        assert_eq!(count(&all, home_apps::CANNOT_PIN), 1, "{all:?}");
    }

    fn card(why: Option<&'static str>) -> Vec<String> {
        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(move || {
            Box::new(Recomposer::new(move || {
                WebCard(Target { screen: "w1".into(), title: "주간 사용량".into(), session: Some("s1".into()) }, why);
            }))
        });
        let raw = host.rebuild().expect("rebuild").to_vec();
        texts(&decode_batch(&raw).expect("decode"))
    }

    /// SPEC FR-L41.4 (6): the card has the screen's title and its button, and says why when the
    /// window cannot open here.
    #[test]
    fn fr_l41_4_web_card() {
        let all = card(None);
        for want in ["주간 사용량", web_window::OPEN_CARD] {
            assert!(all.iter().any(|t| t == want), "missing {want}: {all:?}");
        }
        let all = card(Some(WINDOW_MISSING));
        assert!(all.iter().any(|t| t == WINDOW_MISSING), "{all:?}");
    }

    /// SPEC FR-L41.5 (5): the report and the reason are on the screen before anything is built.
    #[test]
    fn fr_l41_5_the_native_check_shows_the_report_and_the_reason() {
        use crate::core::api::{Lost, LostKind, NativeBuild, NativeContents, NativeReason, NativeReport, NativeVerdict};
        let _guard = crate::app::services::test_guard();
        let status = NativeStatus {
            contents: NativeContents { title: "T".into(), text: "서울 42".into(), chars: 5, images: 0 },
            report: NativeReport {
                verdict: NativeVerdict::Static,
                items: vec![Lost { kind: LostKind::ScriptLost, count: 1, first: vec!["<script>".into()] }],
            },
            reason: Some(NativeReason { code: "no_rust".into(), error: "x".into() }),
            build: NativeBuild::None,
        };
        let want = [
            "서울 42".to_string(),
            native_app::contents_line(&status.contents),
            native_app::verdict_line(NativeVerdict::Static).to_string(),
            native_app::lost_line(&status.report.items[0]),
            native_app::reason_line(status.reason.as_ref().unwrap()),
            native_app::BUILD.to_string(),
        ];
        for (captured, line, other) in
            [(true, native_app::CAPTURED, native_app::FROM_WINDOW), (false, native_app::FROM_WINDOW, native_app::CAPTURED)]
        {
            let status = status.clone();
            let mut host = Host::new(move || {
                let status = status.clone();
                Box::new(Recomposer::new(move || NativeCheck(&status, captured, || {}, || {})))
            });
            let raw = host.rebuild().expect("rebuild").to_vec();
            let all = texts(&decode_batch(&raw).expect("decode"));
            for want in want.iter().map(String::as_str).chain([line]) {
                assert!(all.iter().any(|t| t == want), "missing {want}: {all:?}");
            }
            assert!(!all.iter().any(|t| t == other), "{all:?}");
        }
    }

    /// SPEC FR-L41.2: with nothing installed and no screens, the list says so.
    #[test]
    fn fr_l41_2_apps_list_empty() {
        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                let st = AppsState::remember_with(Load::Ready(vec![]), Load::Ready(vec![]), false);
                AppsBody(st);
            }))
        });
        let raw = host.rebuild().expect("rebuild").to_vec();
        let mut all = texts(&decode_batch(&raw).expect("decode"));
        all.extend(texts(&decode_batch(host.render_frame(16_000_000).expect("render")).expect("decode")));
        assert!(all.iter().any(|t| t == NO_APPS), "{all:?}");
        assert!(all.iter().any(|t| t == NO_SCREENS), "{all:?}");
        // No window beside the binary: the list says why 열기 and install are off.
        assert!(all.iter().any(|t| t == WINDOW_MISSING), "{all:?}");
    }
}
