//! The window itself (SPEC `FR-L41.4`): Ember's bar (mockup `pwa.html`) above the toolkit's web
//! view. Behind the feature `web-window`.

#![allow(non_snake_case)]

use std::io::Write;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use compose_rust::runtime::{Composable, MutableState, disposable_effect, mutable_state_of, on_dispose, remember};
use compose_rust::schema::{LastWindowClosed, ShapeRole};
use compose_rust::ui::{Modifier, WebViewConfig, use_web_view_handle};
use compose_rust::web_view::{WebNavigation, WebResourceRequest, WebViewHandle, WebViewUnavailable};
use compose_rust::Alignment;
use ember_platform::app_entry::{AppMode, InstallRecord};
use ember_platform::app_install::{record_path_in, snapshot_dir_in};

use super::capture::{self, NOT_CAPTURED};
use super::cli::{Args, CONVERSATION_LINE, FOCUS_LINE, Show, USER_CLOSED_EXIT_CODE, parse};
use super::page::{Go, PageError, PageRequest, SCHEME, Source, go, page_path, page_url};
use crate::app::config::{AppConfig, AppPlatform};
use crate::app::installed_apps::{self, Offer};
use crate::app::native_app;
use crate::app::ui::cr::apps::NativeCheck;
use crate::app::services::{run_shared, services, try_services};
use crate::core::api::{NativeStatus, WebScreen};
use crate::app::ui::cr::components::{AppButton, ButtonKind, Clickable, IconButton, Label, Pill, PillTone, WrapLabel};
use crate::app::ui::cr::session::ICON_GLOBE_SVG;
use crate::app::ui::cr::shell::{NavIcon, window_chrome};
use crate::app::ui::cr::theme::*;

const ICON_REFRESH_SVG: &str = include_str!("../../assets/nav/refresh.svg");
const ICON_CHAT_SVG: &str = include_str!("../../assets/nav/chat.svg");

const SIZE: (u16, u16) = (1100, 760);
/// The bar's height, and the width below which it keeps only the title and the buttons
/// (`pwa.css`).
const BAR_HEIGHT: f32 = 52.0;
const NARROW: f32 = 640.0;

const RELOAD: &str = "새로 고침";
const INSTALL: &str = "앱으로 설치";
const INSTALLED: &str = "설치했습니다. OS 앱 목록과 Ember의 앱 목록에 있습니다.";
const ALL_INSTALLED: &str = "이 화면은 이미 앱으로 설치되어 있습니다.";
const STOPPED: &str = "페이지가 멈췄습니다. 새로 고침하면 다시 엽니다.";
const NOT_LOADED: &str = "페이지를 불러오지 못했습니다. 새로 고침해 보세요.";

/// What this process shows, set before its window opens.
struct Shown {
    screen: String,
    title: String,
    /// The conversation link: whether there is one, and its text.
    conversation: Option<String>,
    /// Whether the bar offers 앱으로 설치: a screen of the main server, not an installed app.
    installable: bool,
    /// The page's source, or why there is none.
    source: Result<Source, String>,
}

static SHOWN: OnceLock<Shown> = OnceLock::new();
static CLOSED_BY_USER: AtomicBool = AtomicBool::new(false);
/// Goes up when the app asks for this window.
static FOCUS: LazyLock<MutableState<u32>> = LazyLock::new(|| mutable_state_of(0));
/// The line below the bar: why the page is not there.
static PROBLEM: LazyLock<MutableState<Option<String>>> = LazyLock::new(|| mutable_state_of(None));
/// The address the page itself is at or going to.
static DOCUMENT: Mutex<String> = Mutex::new(String::new());

/// The capture the page was asked for: its number and who waits for it.
type Waiting = (u32, Box<dyn FnOnce(Option<String>) + Send>);
static CAPTURE: Mutex<Option<Waiting>> = Mutex::new(None);

/// Asks the page as it stands; `then` hears the script's answer, `None` when there is none.
fn ask_page(view: &WebViewHandle, then: impl FnOnce(Option<String>) + Send + 'static) {
    match view.evaluate_javascript(capture::SCRIPT) {
        Some(number) => *CAPTURE.lock().unwrap_or_else(|e| e.into_inner()) = Some((number, Box::new(then))),
        None => then(None),
    }
}

/// Hands the page's answer over; `number` is `None` when the page ended and none comes.
fn page_answered(number: Option<u32>, answer: Option<String>) {
    let waiting = CAPTURE.lock().unwrap_or_else(|e| e.into_inner()).take_if(|(n, _)| number.is_none_or(|a| a == *n));
    if let Some((_, then)) = waiting {
        then(answer);
    }
}

fn shown() -> &'static Shown {
    SHOWN.get().expect("set before the window opens")
}

fn document() -> String {
    DOCUMENT.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_document(url: &str) {
    *DOCUMENT.lock().unwrap_or_else(|e| e.into_inner()) = url.to_owned();
}

/// The binary's `main`.
pub fn main() -> ExitCode {
    // The key problem of a window started by the app is asked in another process of this program.
    if crate::app::question::is_asked(std::env::args()) {
        crate::app::show_question();
    }
    let Args { show, with_app } = match parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(e) => {
            eprintln!("ember-web-window: {e}");
            return ExitCode::from(2);
        }
    };
    let shown = match show {
        Show::Screen { screen, title, session, session_title } => Shown {
            source: main_server(with_app),
            screen,
            title,
            conversation: session.filter(|_| with_app).map(|id| session_title.unwrap_or(id)),
            installable: true,
        },
        Show::App { id } => match installed(&id) {
            Ok(shown) => shown,
            Err(e) => {
                eprintln!("ember-web-window: the app {id}: {e}");
                return ExitCode::from(2);
            }
        },
    };
    set_document(&page_url(&shown.screen));
    if SHOWN.set(shown).is_err() {
        unreachable!("main runs once");
    }
    if with_app {
        watch_app();
    }
    let scheme = try_services().map(|s| s.ui.theme_pref.get_untracked()).unwrap_or_default().color_scheme();
    compose_rust::LaunchBuilder::new()
        .with_theme(crate::app::ui::fonts::app_theme(scheme))
        .with_window(window_chrome(compose_rust::schema::Window::new().with_title(self::shown().title.as_str()).with_size(SIZE.0, SIZE.1)))
        .windows()
        .on_last_window_closed(LastWindowClosed::Exit)
        .launch(Root);
    if CLOSED_BY_USER.load(Ordering::SeqCst) && with_app {
        std::process::exit(USER_CLOSED_EXIT_CODE);
    }
    ExitCode::SUCCESS
}

/// The main server as the app reaches it. Without this device's key the process shows why and
/// ends. `with_app`: the process that tries again keeps this one's pipes.
fn main_server(with_app: bool) -> Result<Source, String> {
    if let Err(problem) = crate::app::prepare_as(AppPlatform::Desktop, true) {
        crate::app::show_key_problem(problem, with_app);
    }
    let s = services();
    if s.demo.is_some() {
        return Err(crate::app::demo::UNAVAILABLE.to_owned());
    }
    Ok(Source::Online(s.client.api().clone()))
}

/// The installed app `id`. An offline one reads its folder only: no key, no server.
fn installed(id: &str) -> Result<Shown, String> {
    let data = AppConfig::from_env().data_dir.ok_or("no data folder; set EMBER_DATA_DIR")?;
    let apps = installed_apps::apps_dir(&data);
    let path = record_path_in(&apps, id);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let record = InstallRecord::from_json(&text).map_err(|e| format!("{}: {e:?}", path.display()))?;
    let source = match record.mode {
        AppMode::OnlinePage => main_server(false),
        AppMode::OfflinePage => Ok(Source::Offline {
            root: snapshot_dir_in(&apps, id),
            entry: record.entry.unwrap_or_else(|| "index.html".to_owned()),
        }),
        AppMode::Native => return Err("a native app is a program of its own".to_owned()),
    };
    Ok(Shown { screen: record.screen, title: record.title, conversation: None, installable: false, source })
}

/// Reads the app's lines, and ends with it.
fn watch_app() {
    let watch = std::thread::Builder::new().name("app-watch".into()).spawn(|| {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if line == FOCUS_LINE {
                FOCUS.update(|n| *n += 1);
            }
        }
        std::process::exit(0);
    });
    if let Err(e) = watch {
        tracing::warn!("cannot watch the app: {e}");
    }
}

/// Answers one request of the page, off the UI thread.
fn answer(source: &'static Source, request: WebResourceRequest) {
    let screen = shown().screen.as_str();
    let document = request.method == "GET" || request.method == "POST";
    let document = document && page_path(&request.url, screen).is_some() && same_page(&request.url, &self::document());
    let WebResourceRequest { method, url, headers, body, responder, .. } = request;
    let page = PageRequest { method, url, headers, body, document };
    let work = async move {
        match source.answer(screen, page).await {
            Ok(a) => {
                if document {
                    PROBLEM.set(None);
                }
                responder.answer(a.status, a.mime, &a.headers, a.body);
            }
            Err(why) => {
                tracing::warn!(document, "a page request has no answer: {why}");
                if document {
                    PROBLEM.set(Some(why.to_string()));
                }
                responder.fail();
            }
        }
    };
    match source {
        Source::Online(_) => drop(services().rt.spawn(work)),
        // Files only: nothing in it waits on a runtime.
        Source::Offline { .. } => {
            std::thread::spawn(move || futures_util::future::FutureExt::now_or_never(work));
        }
    }
}

/// Whether two addresses are one page: the same but for the part after `#`.
fn same_page(a: &str, b: &str) -> bool {
    let page = |u: &str| u.split_once('#').map_or(u, |(p, _)| p).to_owned();
    page(a).eq_ignore_ascii_case(&page(b))
}

/// Asks the app for the conversation this page came from.
fn ask_conversation() {
    let mut out = std::io::stdout();
    if let Err(e) = writeln!(out, "{CONVERSATION_LINE}").and_then(|()| out.flush()) {
        tracing::warn!("the app does not hear this window: {e}");
    }
}

fn open_in_browser(url: &str) {
    if let Err(e) = ember_platform::open::url(url) {
        tracing::warn!("cannot open the browser: {e}");
    }
}

#[Composable]
fn Root() {
    use compose_rust::ui::Window;
    // The system's appearance is reported after the first composition, and nothing else redraws
    // the window for it (reading `system_scheme` does not subscribe).
    let reports = remember(|| mutable_state_of(0u32));
    disposable_effect((), move || {
        let subscription =
            compose_rust::subscribe_system_color_scheme(Arc::new(move || reports.update(|n| *n += 1)));
        on_dispose(move || drop(subscription))
    });
    reports.get();
    let open = remember(|| mutable_state_of(true));
    if !open.get() {
        return;
    }
    let chrome = crate::app::ui::safe_area::chrome_for(crate::app::ui::safe_area::current_platform());
    Window!(
        move || {
            CLOSED_BY_USER.store(true, Ordering::SeqCst);
            open.set(false);
        },
        title = shown().title.as_str(),
        size = (f32::from(SIZE.0), f32::from(SIZE.1)),
        report_size = true,
        chrome = chrome,
        {
            Body();
        }
    );
}

fn Body() {
    let p = ember_theme().palette;
    let window = compose_rust::windows::current_window();
    let focus = FOCUS.get();
    disposable_effect(focus, move || {
        if focus > 0
            && let Some(window) = window
        {
            window.focus();
        }
        on_dispose(|| {})
    });
    let view = use_web_view_handle();
    // A new number makes the view again: a page that never loaded has nothing to reload.
    let made = remember(|| mutable_state_of(0u32));
    let address = remember(|| mutable_state_of(document()));
    let install = remember(|| mutable_state_of(false));
    let reload = {
        let view = view.clone();
        move || {
            if PROBLEM.get_untracked().is_some() {
                PROBLEM.set(None);
                made.update(|n| *n += 1);
            } else {
                view.reload();
            }
        }
    };
    let problem = PROBLEM.get();
    { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_size().background(paint(p.bg)), {
        Bar(&address.get(), reload, move || install.set(true));
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().fill_max_width().height(1.0).background(paint(p.line))) };
        let source = match &shown().source {
            Ok(source) => Some(source),
            Err(why) => {
                Problem(why);
                None
            }
        };
        if let Some(why) = &problem {
            Problem(why);
        }
        if let Some(source) = source {
            compose_rust::runtime::key(made.get(), || Page(source, &view, address));
        }
    }) };
    if install.get() {
        InstallSheet(install, &view);
    }
}

/// The line below the bar.
fn Problem(why: &str) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().fill_max_width().background(paint(p.surface)).padding(SP[2]), {
        WrapLabel(why, Fs::Sm, Weight::Regular, Some(paint(p.red.strong)), None);
    }) };
}

/// The bar (`.pwa-top`): title and conversation, address, **PWA**, reload and install, clear of
/// the window's own controls.
fn Bar(address: &str, reload: impl FnMut() + 'static, install: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    let area = crate::app::ui::safe_area::safe_area();
    let narrow = crate::app::ui::window_size::current_window_size().width_dp <= NARROW;
    let shown = shown();
    { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width().height(BAR_HEIGHT).background(paint(p.surface)), {
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(area.leading.max(SP[2]))) };
        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
            Label(&shown.title, Fs::Md, Weight::Semibold, Some(paint(p.text)), Some(1));
            if let Some(name) = shown.conversation.as_deref().filter(|_| !narrow) {
                Clickable(Modifier::new().shape_role(ShapeRole::Small), Alignment::CenterStart, ask_conversation, move || {
                    { use ::compose_rust::ui::Row; Row!(spacing = 4.0, alignment = Alignment::CenterStart, {
                        NavIcon(ICON_CHAT_SVG, p.muted.to_argb(), 12.0);
                        Label(&format!("{name} 대화에서 열림"), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                    }) };
                });
            }
        }) };
        if !narrow {
            { use ::compose_rust::ui::Row; Row!(spacing = 6.0, alignment = Alignment::CenterStart, modifier = Modifier::new().weight(1.0).height(30.0).background(paint(p.surface_2)).border(1.0, paint(p.line)).shape_role(ShapeRole::Full), {
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(6.0)) };
                NavIcon(ICON_GLOBE_SVG, p.muted.to_argb(), 14.0);
                Label(address, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
            }) };
        }
        Pill("PWA", PillTone::Blue, true);
        IconButton(ICON_REFRESH_SVG, RELOAD, true, reload);
        if shown.installable && shown.source.is_ok() {
            AppButton(INSTALL, None, ButtonKind::Primary, true, true, false, install);
        }
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(area.trailing.max(SP[2]))) };
    }) };
}

/// The page.
fn Page(source: &'static Source, view: &compose_rust::ui::WebViewHandle, address: MutableState<String>) {
    use compose_rust::ui::WebView;
    let screen = shown().screen.as_str();
    let start = remember(document);
    let same_window = view.clone();
    WebView!(
        start,
        modifier = Modifier::new().fill_max_size(),
        handle = view,
        config = WebViewConfig { schemes: vec![SCHEME.to_owned()], profile: Some(format!("web-{screen}")), ..WebViewConfig::default() },
        on_navigation_starting = Some(move |to: WebNavigation| match go(to.url(), screen, to.user_initiated()) {
            Go::Here => set_document(to.url()),
            Go::Browser => {
                to.consume();
                open_in_browser(to.url());
            }
            Go::Stop => to.consume(),
        }),
        on_new_window_requested = Some(move |url: String, by_user: bool| match go(&url, screen, by_user) {
            Go::Here => {
                if let Ok(url) = serde_json::to_string(&url) {
                    same_window.evaluate_javascript(format!("location.href = {url}"));
                }
            }
            Go::Browser => open_in_browser(&url),
            Go::Stop => {}
        }),
        on_load_finished = Some(move |url: String, loaded: bool| {
            if page_path(&url, screen).is_none() {
                return;
            }
            // A request with no answer has its own reason already.
            if !loaded && PROBLEM.get_untracked().is_none() {
                PROBLEM.set(Some(NOT_LOADED.to_owned()));
            }
            address.set(url);
        }),
        on_resource_requested = Some(move |request: WebResourceRequest| answer(source, request)),
        on_script_result = Some(|number: u32, answer: Result<String, String>| {
            page_answered(Some(number), answer.inspect_err(|e| tracing::warn!("a script of the window failed: {e}")).ok());
        }),
        on_process_gone = Some(|reason: String| {
            page_answered(None, None);
            tracing::warn!("the page's process ended: {reason}");
            PROBLEM.set(Some(STOPPED.to_owned()));
        }),
        on_unavailable = Some(|why: WebViewUnavailable| {
            PROBLEM.set(Some(PageError::Failed(why.reason().to_owned()).to_string()));
        }),
    );
}

/// The install sheet's state.
#[derive(Clone, PartialEq)]
enum Installing {
    Loading,
    /// What the screen offers, and the reason the last try failed.
    Offers(WebScreen, Vec<Offer>, Option<String>),
    /// What a native app of the captured page holds and loses, or why the server cannot build it,
    /// with the page's name.
    Native(WebScreen, Vec<Offer>, NativeStatus, String),
    /// Something runs; its line.
    Busy(&'static str),
    Done,
    Failed(String),
}

async fn offers() -> Installing {
    match services().client.api().web_screen(&shown().screen).await {
        Ok(screen) => {
            let rows = installed_apps::screen_rows(std::slice::from_ref(&screen), &installed_apps::list().await, ember_platform::os::current());
            let offers = rows.into_iter().next().map(|r| r.offers).unwrap_or_default();
            Installing::Offers(screen, offers, None)
        }
        Err(e) => Installing::Failed(installed_apps::error_text(&installed_apps::AppError::Server(e.to_string()))),
    }
}

/// Installs `screen` in `mode`, from the captured `page` when it is native, saying `line` meanwhile.
fn start_install(state: MutableState<Installing>, screen: WebScreen, all: Vec<Offer>, mode: AppMode, page: Option<String>, line: &'static str) {
    state.set(Installing::Busy(line));
    run_shared(installed_apps::install(screen.clone(), mode, page), move |r| {
        state.set(match r {
            Ok(_) => Installing::Done,
            Err(e) => Installing::Offers(screen, all, Some(installed_apps::error_text(&e))),
        })
    });
}

/// Captures the page as it stands and shows what a native app of it holds (SPEC `FR-L41.1` (4)).
fn check_native(state: MutableState<Installing>, view: &WebViewHandle, screen: WebScreen, all: Vec<Offer>) {
    state.set(Installing::Busy(native_app::CHECKING));
    ask_page(view, move |answer| {
        let Some(page) = answer.and_then(|a| capture::read(&a, &screen.id)) else {
            return state.set(Installing::Offers(screen, all, Some(NOT_CAPTURED.to_owned())));
        };
        let id = screen.id.clone();
        let checked = async move { native_app::check_captured(services().client.api(), &id, &page).await };
        run_shared(checked, move |r| {
            state.set(match r {
                Ok((status, name)) => Installing::Native(screen, all, status, name),
                Err(e) => Installing::Offers(screen, all, Some(installed_apps::error_text(&e))),
            })
        });
    });
}

/// 앱으로 설치 (mockup `pwa.html#install`): the modes the screen offers, each its own button.
fn InstallSheet(open: MutableState<bool>, view: &WebViewHandle) {
    let theme = ember_theme();
    let p = theme.palette;
    let state = remember(|| {
        let state = mutable_state_of(Installing::Loading);
        run_shared(offers(), move |s| state.set(s));
        state
    });
    let now = state.get();
    // A build takes long and goes on without the sheet, and a page that hangs never answers.
    let busy = matches!(now, Installing::Busy(line) if line == installed_apps::INSTALLING);
    let close = move || {
        if !busy {
            open.set(false);
        }
    };
    { use ::compose_rust::ui::Dialog; Dialog!(true, close, modifier = with_shadows(Modifier::new(), theme.shadow_lg())
            .width(460.0)
            .background(paint(p.surface))
            .border(1.0, paint(p.line))
            .squircle(CORNER_MD)
            .padding(SP[3]), {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
            Label(INSTALL, Fs::Lg, Weight::Semibold, None, Some(1));
            Label(&shown().title, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1));
            match now {
                Installing::Loading => Label(installed_apps::SCREENS_LOADING, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1)),
                Installing::Busy(line) => WrapLabel(line, Fs::Sm, Weight::Regular, Some(paint(p.text_2)), None),
                Installing::Native(screen, all, status, page) => {
                    let back = Installing::Offers(screen.clone(), all.clone(), None);
                    NativeCheck(
                        &status,
                        true,
                        move || start_install(state, screen.clone(), all.clone(), AppMode::Native, Some(page.clone()), native_app::BUILDING),
                        move || state.set(back.clone()),
                    )
                }
                Installing::Done => WrapLabel(INSTALLED, Fs::Sm, Weight::Regular, Some(paint(p.text)), None),
                Installing::Failed(why) => WrapLabel(&why, Fs::Sm, Weight::Regular, Some(paint(p.red.strong)), None),
                Installing::Offers(screen, offers, failed) => {
                    if offers.is_empty() {
                        Label(ALL_INSTALLED, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(2));
                    }
                    for offer in &offers {
                        match offer {
                            Offer::Install(mode) => {
                                let (screen, all, mode, view) = (screen.clone(), offers.clone(), *mode, view.clone());
                                AppButton(&installed_apps::install_label(mode), None, ButtonKind::Default, false, true, true, move || {
                                    let (screen, all) = (screen.clone(), all.clone());
                                    if mode != AppMode::Native {
                                        return start_install(state, screen, all, mode, None, installed_apps::INSTALLING);
                                    }
                                    check_native(state, &view, screen, all);
                                });
                            }
                            Offer::Unavailable(why) => WrapLabel(why, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None),
                        }
                    }
                    if let Some(why) = failed {
                        WrapLabel(&why, Fs::Sm, Weight::Regular, Some(paint(p.red.strong)), None);
                    }
                }
            }
            AppButton("닫기", None, ButtonKind::Default, true, !busy, false, close);
        }) };
    }) };
}
