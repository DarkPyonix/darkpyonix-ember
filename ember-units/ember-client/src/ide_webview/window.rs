//! Native `tao` window and `wry` webview event loop.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::bridge::{BridgeError, BridgeHost, HostOutcome, WebviewBridge};
use tao::dpi::{LogicalPosition, LogicalSize};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget};
use tao::window::{Theme, Window, WindowBuilder, WindowId};
use wry::{PageLoadEvent, WebContext, WebView, WebViewBuilder};

use crate::ide_webview::cli::{
    classify_navigation, timing_line, window_title_for_page, ChromeMode, Config, NavigationDecision,
    TIMING_ENV, USER_CLOSED_EXIT_CODE, DARKPYONIX_BG_RGBA, DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, MIN_WINDOW_HEIGHT,
    MIN_WINDOW_WIDTH,
};
use crate::ide_webview::closing::{self, Closings, OnClose, Why};
use crate::ide_webview::opener::{
    receive_eval_script, vscode_init_script, OpenWindowCommand, QueuedWindowOpener, WindowRegistry,
};
use crate::ide_webview::parent;

#[derive(Debug)]
pub enum UserEvent {
    Ipc {
        source_window_id: String,
        payload: String,
    },
    PageLoaded {
        logical_id: String,
        url: String,
    },
    SmokeExit,
    /// stdin reached end of file under `--exit-on-stdin-eof`: the process that started the
    /// window has ended (`FR-W5b`, #1128).
    ParentGone,
    /// A line of the process that started the window (`FR-P8` (3), #1579).
    Parent(parent::Message),
    /// Ask the page of a closing window again.
    AskPage { logical_id: String, attempt: u64 },
    /// The page's answer.
    PageAnswered { logical_id: String, may_close: bool },
    /// The page was asked for long enough.
    AskedEnough { logical_id: String, attempt: u64 },
}

struct ManagedWindow {
    logical_id: String,
    fallback_title: String,
    /// When window creation started, for the NFR-B1 timing line.
    created: Instant,
    window: Window,
    webview: WebView,
}

impl WebviewBridge for ManagedWindow {
    fn send_to_native(&self, _payload: &str) -> Result<(), BridgeError> {
        Err(BridgeError::Platform(
            "send_to_native is only driven by the webview IPC callback".to_owned(),
        ))
    }

    fn send_to_webview(&self, payload: &str) -> Result<(), BridgeError> {
        let script = receive_eval_script(payload);
        self.webview
            .evaluate_script(&script)
            .map_err(|e| BridgeError::Platform(e.to_string()))
    }
}

/// Opens an external `http://` or `https://` link in the OS default browser.
fn open_external_link(url: &str) {
    if let Err(err) = ember_platform::open::url(url) {
        tracing::warn!(url = %url, error = %err, "failed to open external link");
    }
}

fn spawn_window(
    target: &EventLoopWindowTarget<UserEvent>,
    proxy: EventLoopProxy<UserEvent>,
    web_context: &mut WebContext,
    session_origin: &str,
    chrome_mode: ChromeMode,
    cmd: &OpenWindowCommand,
) -> Result<(WindowId, ManagedWindow), String> {
    let created = Instant::now();
    let mut wb = WindowBuilder::new()
        .with_title(&cmd.title)
        .with_inner_size(LogicalSize::new(DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT))
        .with_min_inner_size(LogicalSize::new(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT))
        .with_theme(Some(Theme::Dark));

    if chrome_mode == ChromeMode::Integrated {
        wb = ember_platform::webview::integrated_title_bar(wb);
    }

    if let Some(pos) = cmd.screen {
        wb = wb.with_position(LogicalPosition::new(pos.x.max(0.0), pos.y.max(0.0)));
    }
    let window = wb
        .build(target)
        .map_err(|e| format!("failed to create native window: {e}"))?;
    let tao_id = window.id();

    let source_id = cmd.window_id.clone();
    let title_logical_id = cmd.window_id.clone();
    let ipc_proxy = proxy.clone();
    let title_proxy = proxy;
    let nav_origin = session_origin.to_owned();
    let popup_origin = session_origin.to_owned();
    // The VS Code target has no proxy in front of the workbench (INTENT D55), so the window
    // injects tab detach and the workbench defaults itself.
    let init_js = vscode_init_script(&cmd.window_id, chrome_mode);

    let builder = WebViewBuilder::with_web_context(web_context)
        .with_url(&cmd.url)
        .with_background_color(DARKPYONIX_BG_RGBA)
        .with_clipboard(true)
        .with_focused(true)
        .with_initialization_script(&init_js)
        .with_navigation_handler(move |target_url| match classify_navigation(&nav_origin, &target_url) {
            NavigationDecision::Allow => true,
            NavigationDecision::OpenExternal => {
                tracing::info!(url = %target_url, "opening external link outside IDE window");
                open_external_link(&target_url);
                false
            }
            NavigationDecision::Block => {
                tracing::warn!(url = %target_url, "blocked disallowed navigation in IDE window");
                false
            }
        })
        .with_new_window_req_handler(move |target_url| {
            match classify_navigation(&popup_origin, &target_url) {
                NavigationDecision::Allow => true,
                NavigationDecision::OpenExternal => {
                    tracing::info!(url = %target_url, "opening external popup outside IDE window");
                    open_external_link(&target_url);
                    false
                }
                NavigationDecision::Block => {
                    tracing::warn!(url = %target_url, "blocked disallowed popup in IDE window");
                    false
                }
            }
        })
        // The window keeps the `<folder> - Ember IDE` title: a finished page load re-derives it
        // from the page's folder, and the page's own document.title is ignored.
        .with_on_page_load_handler(move |event, url| {
            if matches!(event, PageLoadEvent::Finished) {
                let _ = title_proxy.send_event(UserEvent::PageLoaded {
                    logical_id: title_logical_id.clone(),
                    url,
                });
            }
        })
        .with_ipc_handler(move |req| {
            let payload = req.into_body();
            let _ = ipc_proxy.send_event(UserEvent::Ipc {
                source_window_id: source_id.clone(),
                payload,
            });
        });

    let webview = ember_platform::webview::build(builder, &window)?;

    Ok((
        tao_id,
        ManagedWindow {
            logical_id: cmd.window_id.clone(),
            fallback_title: cmd.title.clone(),
            created,
            window,
            webview,
        },
    ))
}

/// Asks the page of `logical_id` whether it may close, again and again until its time is over. The
/// thread only sends events; the loop drops those of an attempt that ended.
fn ask_page_repeatedly(proxy: &EventLoopProxy<UserEvent>, logical_id: &str, attempt: u64) {
    let (proxy, logical_id) = (proxy.clone(), logical_id.to_owned());
    std::thread::spawn(move || {
        let started = Instant::now();
        while started.elapsed() < closing::ASK_FOR {
            if proxy.send_event(UserEvent::AskPage { logical_id: logical_id.clone(), attempt }).is_err() {
                return;
            }
            std::thread::sleep(closing::ASK_EVERY);
        }
        let _ = proxy.send_event(UserEvent::AskedEnough { logical_id, attempt });
    });
}

/// Closes the window and tells its siblings. The exit when it was the last one: the user's own code
/// (FR-P8 (3)), so the app forgets the window, or 0 with the app, so it is kept.
fn close_window(
    registry: &mut WindowRegistry<ManagedWindow>,
    tao_to_logical: &mut HashMap<WindowId, String>,
    logical_id: &str,
    why: Why,
) -> Option<ControlFlow> {
    tao_to_logical.retain(|_, id| id != logical_id);
    let report = registry.close(logical_id);
    for (sibling_id, err) in &report.errors {
        tracing::warn!(
            sibling_id = %sibling_id,
            closed_id = %logical_id,
            error = %err,
            "failed to notify sibling window of close"
        );
    }
    if report.removed {
        tracing::info!(
            closed_id = %logical_id,
            notified = report.notified.len(),
            remaining = report.remaining,
            "closed IDE window"
        );
    }
    registry.is_empty().then_some(match why {
        Why::User => ControlFlow::ExitWithCode(USER_CLOSED_EXIT_CODE),
        Why::App => ControlFlow::Exit,
    })
}

pub fn run(config: Config) -> Result<(), String> {
    if config.validate_only {
        println!(
            "ember-ide-webview ok: window_id={} origin={} url={} chrome={:?} data_dir={}",
            config.window_id,
            config.origin,
            config.url,
            config.chrome_mode,
            config
                .data_dir
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<ephemeral>".to_owned())
        );
        return Ok(());
    }

    if let Some(dir) = config.data_dir.as_deref()
        && let Err(err) = std::fs::create_dir_all(dir)
    {
        tracing::warn!(
            dir = %dir.display(),
            error = %err,
            "could not create webview data directory; continuing with platform default"
        );
    }

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let mut web_context = WebContext::new(config.data_dir.clone());

    let initial = OpenWindowCommand {
        window_id: config.window_id.clone(),
        url: config.url.clone(),
        title: config.title.clone(),
        screen: None,
    };

    let session_origin = config.origin.clone();
    let chrome_mode = config.chrome_mode;

    let mut registry: WindowRegistry<ManagedWindow> = WindowRegistry::new();
    let mut tao_to_logical: HashMap<WindowId, String> = HashMap::new();
    let (first_tao_id, first_win) = spawn_window(
        &event_loop,
        proxy.clone(),
        &mut web_context,
        &session_origin,
        chrome_mode,
        &initial,
    )?;
    tao_to_logical.insert(first_tao_id, first_win.logical_id.clone());
    registry.insert(first_win.logical_id.clone(), first_win);

    if let Some(ms) = config.smoke_exit_ms {
        let smoke_proxy = proxy.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(ms));
            let _ = smoke_proxy.send_event(UserEvent::SmokeExit);
        });
    }

    if config.exit_on_stdin_eof {
        let parent_proxy = proxy.clone();
        let message_proxy = proxy.clone();
        let on_message = move |message| {
            let _ = message_proxy.send_event(UserEvent::Parent(message));
        };
        let started = parent::spawn_stdin_watcher(on_message, move || {
            tracing::info!("the parent process ended (stdin closed); closing the IDE window");
            // The loop may already be gone (the user closed the window first); the process is
            // then exiting anyway.
            let _ = parent_proxy.send_event(UserEvent::ParentGone);
            std::thread::sleep(parent::PARENT_GONE_EXIT_GRACE);
            tracing::warn!("the event loop did not exit after the parent ended; exiting directly");
            std::process::exit(0);
        });
        if let Err(err) = started {
            return Err(format!("failed to start the parent watch: {err}"));
        }
    }

    let prefix = format!("ide-{}", std::process::id());
    let mut host = BridgeHost::new(QueuedWindowOpener::new(config.origin, config.title), prefix);

    let first_window = config.window_id;
    let mut closings = Closings::default();

    event_loop.run(move |event, target, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::UserEvent(UserEvent::SmokeExit) => {
                tracing::info!("smoke timer elapsed; exiting");
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UserEvent::ParentGone) => {
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UserEvent::Parent(parent::Message::Show)) => {
                let shown = registry.get(&first_window).or_else(|| tao_to_logical.values().find_map(|id| registry.get(id)));
                if let Some(managed) = shown {
                    managed.window.set_minimized(false);
                    managed.window.set_focus();
                }
            }
            Event::UserEvent(UserEvent::Parent(parent::Message::AppEnded)) => {
                for logical_id in tao_to_logical.values() {
                    if let OnClose::Ask(attempt) = closings.request(logical_id, Why::App) {
                        ask_page_repeatedly(&proxy, logical_id, attempt);
                    }
                }
            }
            Event::UserEvent(UserEvent::AskPage { logical_id, attempt }) => {
                if closings.asks(&logical_id, attempt)
                    && let Some(managed) = registry.get(&logical_id)
                {
                    let answer_proxy = proxy.clone();
                    let id = logical_id.clone();
                    let asked = managed.webview.evaluate_script_with_callback(closing::ASK_PAGE_JS, move |answer| {
                        let _ = answer_proxy
                            .send_event(UserEvent::PageAnswered { logical_id: id.clone(), may_close: answer == "true" });
                    });
                    if let Err(err) = asked {
                        tracing::warn!(window_id = %logical_id, error = %err, "could not ask the page whether it may close");
                    }
                }
            }
            // A workbench that lets the window go has shut down, so also a late answer closes it.
            Event::UserEvent(UserEvent::PageAnswered { logical_id, may_close }) => {
                if may_close && registry.get(&logical_id).is_some() {
                    let why = closings.close(&logical_id);
                    if let Some(exit) = close_window(&mut registry, &mut tao_to_logical, &logical_id, why) {
                        *control_flow = exit;
                    }
                }
            }
            Event::UserEvent(UserEvent::AskedEnough { logical_id, attempt }) => {
                match (closings.give_up(&logical_id, attempt), registry.get(&logical_id)) {
                    (Some(Why::User), Some(managed)) => {
                        if let Err(err) = managed.webview.evaluate_script(&closing::question_script()) {
                            tracing::warn!(window_id = %logical_id, error = %err, "could not ask before closing");
                        }
                    }
                    (Some(Why::App), _) => {
                        tracing::info!(window_id = %logical_id, "the app ended; the window stays, its text is not kept yet");
                    }
                    _ => {}
                }
            }
            Event::UserEvent(UserEvent::Ipc { source_window_id, payload })
                if payload == closing::CLOSE_ANYWAY || payload == closing::KEEP_OPEN =>
            {
                if payload == closing::KEEP_OPEN {
                    closings.keep_open(&source_window_id);
                } else {
                    let why = closings.close(&source_window_id);
                    if let Some(exit) = close_window(&mut registry, &mut tao_to_logical, &source_window_id, why) {
                        *control_flow = exit;
                    }
                }
            }
            Event::UserEvent(UserEvent::PageLoaded { logical_id, url }) => {
                if let Some(managed) = registry.get(&logical_id) {
                    let next = window_title_for_page(&url, &managed.fallback_title);
                    managed.window.set_title(&next);                }
            }
            Event::UserEvent(UserEvent::Ipc {
                source_window_id,
                payload,
            }) => {
                match host.handle_from_webview(&payload) {
                    HostOutcome::Opened(req) => {
                        tracing::info!(
                            source = %source_window_id,
                            new_window_id = %req.window_id,
                            latency_ms = ?host.last_detach_latency_ms(),
                            "opening detached IDE window"
                        );
                    }
                    HostOutcome::OpenFailed { request, error } => {
                        tracing::warn!(
                            source = %source_window_id,
                            window_id = %request.window_id,
                            error = %error,
                            "failed to queue detached IDE window"
                        );
                    }
                    HostOutcome::Ignored { kind, reason } => {
                        tracing::debug!(
                            source = %source_window_id,
                            kind = %kind,
                            reason = %reason,
                            "ignored bridge message"
                        );
                    }
                    HostOutcome::WorkbenchReady { source_window_id: ready_id } => {
                        // The id is the logical one `detach.js` read from the shim, the key
                        // of the registry.
                        if let Some(managed) = registry.get(&ready_id) {
                            let timing_env = std::env::var(TIMING_ENV).ok();
                            if let Some(line) =
                                timing_line(timing_env.as_deref(), &ready_id, managed.created.elapsed())
                            {
                                println!("{line}");
                            }
                        }
                    }
                    HostOutcome::Rejected(err) => {
                        tracing::warn!(
                            source = %source_window_id,
                            error = %err,
                            "rejected invalid bridge payload"
                        );
                    }
                }

                for cmd in host.opener_mut().take_pending() {
                    match spawn_window(
                        target,
                        proxy.clone(),
                        &mut web_context,
                        &session_origin,
                        chrome_mode,
                        &cmd,
                    ) {
                        Ok((tao_id, managed)) => {
                            tao_to_logical.insert(tao_id, managed.logical_id.clone());
                            registry.insert(managed.logical_id.clone(), managed);
                        }
                        Err(err) => {
                            tracing::error!(
                                window_id = %cmd.window_id,
                                error = %err,
                                "failed to spawn detached IDE window"
                            );
                        }
                    }
                }
            }
            Event::WindowEvent {
                window_id,
                event: WindowEvent::CloseRequested,
                ..
            } => {
                if let Some(logical_id) = tao_to_logical.get(&window_id).cloned() {
                    match closings.request(&logical_id, Why::User) {
                        OnClose::Ask(attempt) => ask_page_repeatedly(&proxy, &logical_id, attempt),
                        OnClose::Wait => {}
                        OnClose::CloseNow => {
                            let why = closings.close(&logical_id);
                            if let Some(exit) = close_window(&mut registry, &mut tao_to_logical, &logical_id, why) {
                                *control_flow = exit;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    });
}
