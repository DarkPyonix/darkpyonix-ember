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
    let init_js = vscode_init_script(&cmd.window_id, chrome_mode, ember_platform::os::current());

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
        let started = parent::spawn_stdin_watcher(move || {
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
                if let Some(logical_id) = tao_to_logical.remove(&window_id) {
                    let report = registry.close(&logical_id);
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
                }
                // The user closed the last window: its own exit code, so the app forgets the
                // window (FR-P8 (3)); a quit or the parent's end exits with 0 and is kept.
                if registry.is_empty() {
                    *control_flow = ControlFlow::ExitWithCode(USER_CLOSED_EXIT_CODE);
                }
            }
            _ => {}
        }
    });
}
