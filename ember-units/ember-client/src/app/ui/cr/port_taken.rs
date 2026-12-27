//! The question a VS Code window's helper asks while another program holds the window's port (SPEC
//! `FR-P8` (3), #1579): the unsaved text of that window belongs to the port, so opening on another
//! one is the user's choice.

#![allow(non_snake_case)]

use std::sync::atomic::{AtomicU8, AtomicU16, Ordering};

use compose_rust::runtime::Composable;
use compose_rust::ui::Modifier;

use super::components::{AppButton, ButtonKind, Label, WrapLabel};
use super::key_problem::{TOP_PADDING, question_builder, question_window};
use super::theme::*;

const TITLE: &str = "VS Code 창을 열 수 없습니다";
const REASON: &str = "다른 프로그램이 이 창이 쓰던 포트를 쓰고 있습니다.";
const ADVICE: &str = "저장하지 않은 글이 있었다면 이 포트로 열어야 다시 나타납니다. 그냥 열면 이번에는 다른 포트로 열립니다. 그 글은 지워지지 않으며, 포트가 빈 뒤에 창을 다시 열면 나타납니다.";
const RETRY: &str = "다시 시도";
const ANY_PORT: &str = "그냥 열기";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Choice {
    /// The question was closed.
    Leave = 0,
    Retry = 1,
    AnyPort = 2,
}

static PORT: AtomicU16 = AtomicU16::new(0);
static CHOICE: AtomicU8 = AtomicU8::new(Choice::Leave as u8);

fn choice() -> Choice {
    match CHOICE.load(Ordering::SeqCst) {
        1 => Choice::Retry,
        2 => Choice::AnyPort,
        _ => Choice::Leave,
    }
}

/// Opens the question and returns the answer when its window is closed.
pub fn launch(port: u16) -> Choice {
    PORT.store(port, Ordering::SeqCst);
    question_builder().launch(PortTakenRoot);
    choice()
}

#[Composable]
pub fn PortTakenRoot() {
    question_window(|open| {
        PortTakenScreen(PORT.load(Ordering::SeqCst), move |choice: Choice| {
            CHOICE.store(choice as u8, Ordering::SeqCst);
            open.set(false);
        });
    });
}

fn PortTakenScreen(port: u16, on_choice: impl FnMut(Choice) + Clone + 'static) {
    let p = ember_theme().palette;
    let detail = format!("127.0.0.1:{port}");
    { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(modifier = Modifier::new().fill_max_size().background(paint(p.bg)).padding(24.0), {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[3], modifier = Modifier::new().fill_max_width(), {
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(TOP_PADDING - 24.0)) };
            Label(TITLE, Fs::Xl, Weight::Semibold, Some(paint(p.text)), None);
            Label(REASON, Fs::Md, Weight::Medium, Some(paint(p.text)), None);
            WrapLabel(ADVICE, Fs::Sm, Weight::Regular, Some(paint(p.text)), None);
            let (mut again, mut any) = (on_choice.clone(), on_choice);
            { use ::compose_rust::ui::Row; Row!(spacing = SP[2], {
                AppButton(RETRY, None, ButtonKind::Primary, false, true, false, move || again(Choice::Retry));
                AppButton(ANY_PORT, None, ButtonKind::Default, false, true, false, move || any(Choice::AnyPort));
            }) };
            WrapLabel(&detail, Fs::Xs, Weight::Regular, Some(paint(p.muted)), None);
        }) };
    }) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use compose_rust::protocol::{HostEvent, Mutation, PropertyValue, decode_batch};
    use compose_rust::schema::{PropertyKind, Window};
    use compose_rust::{EventPayload, Host, Recomposer};

    /// SPEC FR-P8 (3), #1579: the question names the port and what happens to the text, and each
    /// button gives its own answer.
    #[test]
    fn fr_p8_windows_the_question_about_a_taken_port_gives_the_answer() {
        let _guard = crate::app::services::test_guard();
        PORT.store(23_456, Ordering::SeqCst);
        for (button, answer) in [(0, Choice::Retry), (1, Choice::AnyPort)] {
            CHOICE.store(Choice::Leave as u8, Ordering::SeqCst);
            let mut host = Host::new(|| Box::new(Recomposer::new(PortTakenRoot)));
            host.set_window(Window::new().with_windows());
            let first = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
            let shown: String = first.iter().map(|m| format!("{m:?}")).collect();
            for text in [TITLE, REASON, ADVICE, RETRY, ANY_PORT, "127.0.0.1:23456"] {
                assert!(shown.contains(text), "missing {text}: {shown}");
            }
            let clicks: Vec<(u32, u64)> = first
                .iter()
                .filter_map(|m| match m {
                    Mutation::SetProp { node_id, property: PropertyKind::OnClick, value: PropertyValue::Integer(h) } => {
                        Some((*node_id, *h as u64))
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(clicks.len(), 2, "다시 시도 and 그냥 열기");
            assert_eq!(choice(), Choice::Leave, "closing the window alone opens nothing");
            let (node, handler) = clicks[button];
            host.dispatch(HostEvent::new(node, handler, EventPayload::Clicked)).expect("click");
            assert_eq!(choice(), answer);
        }
    }
}
