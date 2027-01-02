//! The 직접 입력 part of 메인 서버 설정 (FR-L44.3, FR-N9, #856): this device's peer id with a
//! 복사 button, so the owner can allow it on the server, and the server's peer address and relay
//! typed by hand. 연결 saves them as the main server choice and the app starts again into it
//! (FR-L44.4). Logic in `crate::app::device_link`.

#![allow(non_snake_case)]

use compose_rust::runtime::{mutable_state_of, MutableState};
use compose_rust::ui::Modifier;
use compose_rust::TypeRole;

use super::components::{copy_notice, AppButton, ButtonKind, EmberField, FieldOptions, InsetPanel, Label, Txt, COPY_LABEL};
use super::notice;
use super::theme::*;
use crate::app::account::{self, Choice};
use crate::app::device_link::{self, PeerSetting};
use crate::app::services::try_services;

/// The line under the peer id.
pub const ADD_HINT: &str = "서버에서 ember-server owner devices add <peer id> <이름>을 실행하면 이 기기가 등록됩니다.";
pub const PEER_ID_LABEL: &str = "이 기기의 peer id";
pub const ADDR_LABEL: &str = "서버 주소";
pub const ADDR_PLACEHOLDER: &str = "서버가 출력한 기기 주소 줄 (<서버 peer id> relay letify://...)";
/// The line under the address field: the device line survives a server restart (#863, #898).
pub const ADDR_HINT: &str = "서버를 시작할 때 출력되는 ember server device address: 줄을 그대로 붙여 넣으면 서버 주소와 릴레이가 함께 저장됩니다. 서버를 다시 시작해도 바뀌지 않습니다.";
pub const RELAY_LABEL: &str = "릴레이 (선택)";
pub const RELAY_PLACEHOLDER: &str = "letify://<서버 peer id>@<호스트>:7443";
/// What 연결 does with the two fields: the main server choice to save, or the Korean line to
/// show. An empty address is refused. A device line pasted into the address field
/// (`<peer id> relay <relay URL>`, #898) is saved as its two parts; a relay typed in the relay
/// field beats the one in the line. Plain HTTP to another computer is not offered (FR-S11, D37),
/// so a URL does not parse.
pub fn connect_choice(peer: &str, relay: &str) -> Result<Choice, &'static str> {
    let (peer, relay) = (peer.trim(), relay.trim());
    if peer.is_empty() {
        return Err(account::ADDRESS_NEEDED);
    }
    // The parts are saved on one line each, also when the paste was wrapped.
    let (addr, line_relay) = device_link::split_relay(peer);
    let relay = if relay.is_empty() { line_relay.unwrap_or_default() } else { relay.to_string() };
    PeerSetting::parse(&addr, Some(relay.as_str())).map_err(|e| e.text_ko())?;
    Ok(Choice::Peer { peer: addr, relay: (!relay.is_empty()).then_some(relay) })
}

/// The peer id in two halves of 32 characters, so it fits a phone's width without breaking.
pub fn id_lines(id: &str) -> (String, String) {
    let split = id.char_indices().nth(32).map_or(id.len(), |(i, _)| i);
    (id[..split].to_string(), id[split..].to_string())
}

/// What was typed by hand, kept while the sheet is closed (NFR-L6).
#[derive(Clone, Copy)]
pub struct ManualDraft {
    peer: MutableState<String>,
    relay: MutableState<String>,
    error: MutableState<Option<&'static str>>,
}

impl ManualDraft {
    /// Called inside `remember`, by what stays on screen while the sheet is closed.
    pub fn fresh() -> Self {
        Self { peer: mutable_state_of(String::new()), relay: mutable_state_of(String::new()), error: mutable_state_of(None) }
    }
}

/// `enabled` is false when the environment names the server for this run (FR-L44.4).
pub fn ManualSection(enabled: bool, draft: ManualDraft) {
    let p = ember_theme().palette;
    let data_dir = try_services().and_then(|s| s.config.data_dir.clone());
    let me = device_link::this_device(data_dir.as_deref());
    let ManualDraft { peer: typed_peer, relay: typed_relay, error } = draft;

    InsetPanel(true, || {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
            Label(PEER_ID_LABEL, Fs::Xs, Weight::Medium, Some(paint(p.text_2)), Some(1));
            match &me {
                Ok(id) => {
                    let id = id.to_string();
                    let (a, b) = id_lines(&id);
                    Txt(&a, TypeRole::Mono, Some(paint(p.text)), Some(1), None, None, None);
                    Txt(&b, TypeRole::Mono, Some(paint(p.text)), Some(1), None, None, None);
                    AppButton(COPY_LABEL, None, ButtonKind::Default, true, true, false, move || {
                        notice::post(copy_notice(compose_rust::clipboard::set_text(&id).is_ok()));
                    });
                    Label(ADD_HINT, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(3));
                }
                Err(t) => Label(t, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(3)),
            }
        }) };
    });

    Label(ADDR_LABEL, Fs::Xs, Weight::Medium, Some(paint(p.text_2)), Some(1));
    {
        let (t, e) = (typed_peer, error);
        EmberField(FieldOptions {
            fill_max_width: true,
            placeholder: ADDR_PLACEHOLDER.to_string(),
            text: Some(typed_peer.get_untracked()),
            on_value_change: Some(Box::new(move |v| {
                e.set(None);
                t.set(v)
            })),
            ..Default::default()
        });
    }
    Label(ADDR_HINT, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(3));
    Label(RELAY_LABEL, Fs::Xs, Weight::Medium, Some(paint(p.text_2)), Some(1));
    {
        let (t, e) = (typed_relay, error);
        EmberField(FieldOptions {
            fill_max_width: true,
            placeholder: RELAY_PLACEHOLDER.to_string(),
            text: Some(typed_relay.get_untracked()),
            on_value_change: Some(Box::new(move |v| {
                e.set(None);
                t.set(v)
            })),
            ..Default::default()
        });
    }
    {
        let (tp, tr, e) = (typed_peer, typed_relay, error);
        { use ::compose_rust::ui::Row; Row!(modifier = Modifier::new().fill_max_width(), {
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
            AppButton(account::CONNECT, None, ButtonKind::Default, false, enabled, false, move || {
                match connect_choice(&tp.get_untracked(), &tr.get_untracked()) {
                    Ok(choice) => {
                        e.set(None);
                        crate::app::choose_main_server(choice);
                    }
                    Err(t) => e.set(Some(t)),
                }
            });
        }) };
    }
    if let Some(t) = error.get() {
        Label(t, Fs::Xs, Weight::Regular, Some(paint(p.red.strong)), Some(2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l44_3_connect_saves_a_peer_choice_or_refuses() {
        let save_values = |peer: &str, relay: &str| {
            connect_choice(peer, relay).map(|c| match c {
                Choice::Peer { peer, relay } => Some((peer, relay)),
                other => panic!("a typed address is a peer choice, got {other:?}"),
            })
        };
        assert_eq!(connect_choice("  ", "letify://x"), Err(account::ADDRESS_NEEDED), "an empty address saves nothing");
        let peer = ember_network::transport::SecretKey::from_bytes([5; 32]).peer_id().to_string();
        assert_eq!(save_values(&format!(" {peer} "), " "), Ok(Some((peer.clone(), None))));
        let relay = format!("letify://{peer}@relay.example:7443");
        assert_eq!(save_values(&peer, &relay), Ok(Some((peer.clone(), Some(relay)))));
        assert_eq!(save_values("abc", ""), Err(device_link::AddrError::BadPeer(String::new()).text_ko()));
        assert_eq!(save_values(&peer, "https://x"), Err(device_link::AddrError::BadRelay(String::new()).text_ko()));
        assert!(save_values("http://192.0.2.1:8740", "").is_err(), "no plain HTTP to a remote host");
    }

    #[test]
    fn fr_n9_a_pasted_device_line_saves_peer_and_relay_apart() {
        let save_values = |peer: &str, relay: &str| {
            connect_choice(peer, relay).map(|c| match c {
                Choice::Peer { peer, relay } => Some((peer, relay)),
                other => panic!("a typed address is a peer choice, got {other:?}"),
            })
        };
        let peer = ember_network::transport::SecretKey::from_bytes([5; 32]).peer_id().to_string();
        let relay = format!("letify://{peer}@203.0.113.4:7443");
        let line = format!("ember server device address: {peer} relay {relay}");
        assert_eq!(save_values(&line, ""), Ok(Some((peer.clone(), Some(relay.clone())))));
        assert_eq!(save_values(&format!("{peer} relay {relay}"), " "), Ok(Some((peer.clone(), Some(relay)))));
        let typed = format!("letify://{peer}@relay.example:7443");
        assert_eq!(save_values(&line, &typed), Ok(Some((peer.clone(), Some(typed)))), "the relay field wins");
        let placeholder = format!("{peer} relay letify://{peer}@<host>:7443");
        assert_eq!(save_values(&placeholder, ""), Err(device_link::AddrError::BadRelay(String::new()).text_ko()));
        assert!(!ADDR_HINT.is_ascii() && !ADDR_PLACEHOLDER.is_ascii());
    }

    #[test]
    fn fr_n9_the_peer_id_shows_in_two_halves() {
        let id = "a".repeat(32) + &"b".repeat(32);
        assert_eq!(id_lines(&id), ("a".repeat(32), "b".repeat(32)));
        assert_eq!(id_lines("short"), ("short".to_string(), String::new()));
    }
}
