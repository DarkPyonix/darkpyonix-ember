//! The window the app opens in place of its shell when it cannot get this device's key (SPEC
//! `FR-S13`, #1496): the reason, what to do, 다시 시도 and 끝내기. The words are
//! `crate::app::key_problem`'s. No services are installed behind it, so it draws the system theme.

#![allow(non_snake_case)]

use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};

use compose_rust::runtime::{Composable, MutableState, disposable_effect, mutable_state_of, on_dispose, remember};
use compose_rust::schema::Window;
use compose_rust::ui::Modifier;

use super::components::{AppButton, ButtonKind, Label, WrapLabel};
use super::shell::{MULTI_WINDOW, window_chrome};
use super::theme::*;
use crate::app::key_problem::{KeyProblem, LEAD, QUIT, REOPEN, RETRY, TITLE};

/// The window's size, and the room its own title bar controls take at the top.
const SIZE: (u16, u16) = (560, 520);
pub(super) const TOP_PADDING: f32 = 48.0;

static PROBLEM: OnceLock<KeyProblem> = OnceLock::new();
static RETRY_ASKED: AtomicBool = AtomicBool::new(false);

/// Opens the window and returns when it is closed: whether 다시 시도 closed it.
pub fn launch(problem: KeyProblem) -> bool {
    let (builder, root) = launch_parts(problem);
    builder.launch(root);
    RETRY_ASKED.load(Ordering::SeqCst)
}

/// The builder and the root of the window, for the Android entry too. The process shows one
/// problem, the first.
pub fn launch_parts(problem: KeyProblem) -> (compose_rust::LaunchBuilder, fn()) {
    let _ = PROBLEM.set(problem);
    (question_builder(), KeyProblemRoot)
}

/// The builder of a process whose only window is a [`question_window`].
pub(super) fn question_builder() -> compose_rust::LaunchBuilder {
    let builder = compose_rust::LaunchBuilder::new()
        .with_theme(crate::app::ui::fonts::app_theme(ThemePref::default().color_scheme()))
        .with_window(window_chrome(Window::new().with_title("Ember").with_size(SIZE.0, SIZE.1)));
    if MULTI_WINDOW {
        builder.windows().on_last_window_closed(compose_rust::schema::LastWindowClosed::Exit)
    } else {
        builder
    }
}

/// On a desktop a window that its buttons close; on Android the one screen, with no buttons,
/// because the OS starts apps there.
#[Composable]
pub fn KeyProblemRoot() {
    let Some(problem) = PROBLEM.get() else { return };
    if !MULTI_WINDOW {
        KeyProblemScreen(problem, None::<fn(bool)>);
        return;
    }
    question_window(move |open| {
        KeyProblemScreen(
            problem,
            Some(move |retry: bool| {
                RETRY_ASKED.store(retry, Ordering::SeqCst);
                open.set(false);
            }),
        );
    });
}

/// A window of its own for one question of a process without a shell. `screen` closes it by setting
/// its argument to false.
pub(super) fn question_window(screen: impl Fn(MutableState<bool>) + Clone + 'static) {
    use compose_rust::ui::Window;
    // The appearance is reported after the first composition, and nothing else redraws this window
    // (reading `system_scheme` does not subscribe).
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
        move || open.set(false),
        title = "Ember",
        size = (f32::from(SIZE.0), f32::from(SIZE.1)),
        chrome = chrome,
        {
            screen(open);
        }
    );
}

/// The reason and the advice. `on_end` takes whether the user asked to try again; without it the
/// screen says to open the app again.
pub fn KeyProblemScreen(problem: &KeyProblem, on_end: Option<impl FnMut(bool) + Clone + 'static>) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(modifier = Modifier::new().fill_max_size().background(paint(p.bg)).padding(24.0), {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[3], modifier = Modifier::new().fill_max_width(), {
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(TOP_PADDING - 24.0)) };
            Label(TITLE, Fs::Xl, Weight::Semibold, Some(paint(p.text)), None);
            Label(LEAD, Fs::Sm, Weight::Regular, Some(paint(p.text_2)), None);
            Label(problem.reason(), Fs::Md, Weight::Medium, Some(paint(p.text)), None);
            Label(problem.advice(), Fs::Sm, Weight::Regular, Some(paint(p.text)), None);
            if let Some(line) = problem.start_over() {
                WrapLabel(&line, Fs::Xs, Weight::Regular, Some(paint(p.text_2)), None);
            }
            match on_end {
                Some(end) => {
                    let (mut again, mut quit) = (end.clone(), end);
                    { use ::compose_rust::ui::Row; Row!(spacing = SP[2], {
                        AppButton(RETRY, None, ButtonKind::Primary, false, true, false, move || again(true));
                        AppButton(QUIT, None, ButtonKind::Default, false, true, false, move || quit(false));
                    }) };
                }
                None => Label(REOPEN, Fs::Sm, Weight::Medium, Some(paint(p.text)), None),
            }
            WrapLabel(&problem.detail, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
        }) };
    }) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::key_problem::Cause;
    use compose_rust::protocol::{HostEvent, Mutation, PropertyValue, decode_batch};
    use compose_rust::schema::PropertyKind;
    use compose_rust::{EventPayload, Host, Recomposer};

    fn refused() -> KeyProblem {
        KeyProblem {
            cause: Cause::Refused,
            detail: "the keychain said no".into(),
            marker: Some("/data/device.key.migrated".into()),
        }
    }

    /// FR-S13: the window shows the reason, the advice, the file that starts over and the
    /// driver's own text. 다시 시도 closes it and asks for a new start; 끝내기 only closes it.
    #[test]
    fn fr_s13_the_window_gives_the_reason_and_retry_closes_it() {
        let _guard = crate::app::services::test_guard();
        let _ = PROBLEM.set(refused());
        for (button, retries) in [(0, true), (1, false)] {
            RETRY_ASKED.store(false, Ordering::SeqCst);
            let mut host = Host::new(|| Box::new(Recomposer::new(KeyProblemRoot)));
            host.set_window(Window::new().with_windows());
            let first = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
            let shown: String = first.iter().map(|m| format!("{m:?}")).collect();
            let problem = refused();
            for text in [TITLE, problem.reason(), problem.advice(), "/data/device.key.migrated", "the keychain said no", RETRY, QUIT] {
                assert!(shown.contains(text), "missing {text}: {shown}");
            }
            let windows: Vec<u32> = first
                .iter()
                .filter_map(|m| match m {
                    Mutation::Create { node_id, widget: compose_rust::schema::WidgetKind::Window } => Some(*node_id),
                    _ => None,
                })
                .collect();
            assert_eq!(windows.len(), 1);
            let clicks: Vec<(u32, u64)> = first
                .iter()
                .filter_map(|m| match m {
                    Mutation::SetProp { node_id, property: PropertyKind::OnClick, value: PropertyValue::Integer(h) } => {
                        Some((*node_id, *h as u64))
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(clicks.len(), 2, "다시 시도 and 끝내기");
            let (node, handler) = clicks[button];
            let (bytes, _) = host.dispatch(HostEvent::new(node, handler, EventPayload::Clicked)).expect("click");
            let mut after = format!("{:?}", decode_batch(bytes).expect("decode"));
            after.push_str(&format!("{:?}", decode_batch(host.render_frame(16_000_000).expect("render")).expect("decode")));
            assert!(after.contains(&format!("{:?}", Mutation::Remove { node_id: windows[0] })), "the window closes: {after}");
            assert_eq!(RETRY_ASKED.load(Ordering::SeqCst), retries);
        }
    }

    /// FR-S13: the window follows the system's appearance, which is reported after its first
    /// composition.
    #[test]
    fn fr_s13_the_window_turns_dark_when_the_system_reports_dark() {
        let _guard = crate::app::services::test_guard();
        let _ = PROBLEM.set(refused());
        compose_rust::theme::reset_system_color_scheme();
        let mut host = Host::new(|| Box::new(Recomposer::new(KeyProblemRoot)));
        host.set_window(Window::new().with_windows());
        let dark = format!("{:?}", paint(DARK.bg));
        let first = format!("{:?}", decode_batch(host.rebuild().expect("rebuild")).expect("decode"));
        assert!(!first.contains(&dark), "light before the report: {first}");
        let report = EventPayload::ColorSchemeChanged(compose_rust::SystemColorScheme::Dark);
        let (bytes, _) = host.dispatch(HostEvent::new(0, 0, report)).expect("report");
        let mut after = format!("{:?}", decode_batch(bytes).expect("decode"));
        after.push_str(&format!("{:?}", decode_batch(host.render_frame(16_000_000).expect("render")).expect("decode")));
        compose_rust::theme::reset_system_color_scheme();
        assert!(after.contains(&dark), "dark after it: {after}");
    }

    /// FR-S13: where the OS starts apps, the screen has no button that could not work.
    #[test]
    fn fr_s13_without_a_way_to_restart_the_screen_says_to_open_the_app_again() {
        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| Box::new(Recomposer::new(|| KeyProblemScreen(&refused(), None::<fn(bool)>))));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let shown = format!("{batch:?}");
        assert!(shown.contains(REOPEN) && !shown.contains(QUIT), "{shown}");
        let clicks = batch.iter().any(|m| matches!(m, Mutation::SetProp { property: PropertyKind::OnClick, .. }));
        assert!(!clicks, "nothing to press: {shown}");
    }
}
