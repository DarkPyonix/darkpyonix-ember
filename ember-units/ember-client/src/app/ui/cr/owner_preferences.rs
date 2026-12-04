//! The owner preferences on the server (SPEC `FR-S27`): the 시간대, 언어 and 표시 이름 rows of the
//! settings sheet, under 로그인할 때 Ember 시작, as the mockup's `settingsSheet` draws them. Each
//! change is saved at once with `PUT /api/owner/preferences` (the name when the field is left or
//! submitted, as the mockup's `change` event).
//!
//! Both routes are owner routes (`FR-S12`), so the rows show for the owner as the editor
//! settings decide it ([`super::editor_settings::can_edit`]); everyone else sees one line saying
//! so. The pure parts (the zone list, the name, the toasts) are tested without a server.

#![allow(non_snake_case)]

use compose_rust::runtime::{launched_effect, mutable_state_of, remember, MutableState};
use compose_rust::ui::Modifier;
use compose_rust::Alignment;

use super::components::{Choice, ChoiceButton, ChoiceRowFit, EmberField, FieldOptions, Label, NamedSelect};
use super::editor_settings::can_edit;
use super::notice;
use super::theme::*;
use crate::app::services::{run_shared, try_services};
use crate::app::ui::coexist::shared_ui;
use crate::core::api::{editor_error_text, OwnerLanguage, OwnerPreferences, OwnerPreferencesPut, Whoami};

pub const TZ_TITLE: &str = "시간대";
pub const TZ_HINT: &str = "사용량 집계와 주간 요약 메일의 하루와 한 주를 이 시간대로 셉니다";
pub const LANG_TITLE: &str = "언어";
pub const LANG_HINT: &str = "서버가 보내는 메일과 안내문의 언어입니다";
pub const NAME_TITLE: &str = "표시 이름";
pub const NAME_HINT: &str = "연동 채널(Discord 등)에 내 메시지를 보낼 때 쓰는 이름입니다";
pub const NAME_PLACEHOLDER: &str = "이름 없음";
pub const OWNER_ONLY: &str = "시간대와 언어는 서버 소유자만 바꿀 수 있습니다.";
pub const LOADING: &str = "시간대와 언어를 불러오는 중입니다";
/// The zones the list offers after 서버 시간대, as in the mockup.
pub const ZONES: [&str; 6] =
    ["Asia/Seoul", "Asia/Tokyo", "UTC", "Europe/London", "America/New_York", "America/Los_Angeles"];
/// The two languages with their labels.
pub const LANGUAGES: [(OwnerLanguage, &str); 2] = [(OwnerLanguage::Ko, "한국어"), (OwnerLanguage::En, "English")];

/// The first entry of the list: the server's own zone.
pub fn server_zone_label(server_time_zone: &str) -> String {
    format!("서버 시간대 ({server_time_zone})")
}

/// The list's values: `None` (the server's zone), then [`ZONES`], then a stored zone that is not
/// among them, so the list always shows what the server has.
pub fn zone_values(stored: Option<&str>) -> Vec<Option<String>> {
    let mut out: Vec<Option<String>> = vec![None];
    out.extend(ZONES.iter().map(|z| Some(z.to_string())));
    if let Some(z) = stored {
        if !ZONES.contains(&z) {
            out.push(Some(z.to_string()));
        }
    }
    out
}

/// The list's labels for [`zone_values`].
pub fn zone_labels(values: &[Option<String>], server_time_zone: &str) -> Vec<String> {
    values.iter().map(|v| v.clone().unwrap_or_else(|| server_zone_label(server_time_zone))).collect()
}

/// The toast after a time zone is saved.
pub fn zone_toast(time_zone: Option<&str>) -> String {
    match time_zone {
        Some(z) => format!("시간대를 {z}(으)로 바꿨습니다"),
        None => "서버 시간대를 씁니다".to_string(),
    }
}

/// The toast after a language is saved.
pub fn language_toast(language: OwnerLanguage) -> &'static str {
    match language {
        OwnerLanguage::Ko => "서버가 보내는 글을 한국어로 씁니다",
        OwnerLanguage::En => "서버가 보내는 글을 English로 씁니다",
    }
}

/// The display name as typed: trimmed, `None` when blank (the server keeps no name then).
pub fn display_name_of(typed: &str) -> Option<String> {
    let t = typed.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// The toast after a display name is saved.
pub fn name_toast(display_name: Option<&str>) -> String {
    match display_name {
        Some(n) => format!("표시 이름을 {n}(으)로 바꿨습니다"),
        None => "표시 이름을 지웠습니다".to_string(),
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Load {
    Loading,
    Ready(OwnerPreferences),
    Failed(String),
}

fn is_demo() -> bool {
    try_services().is_none_or(|s| s.demo.is_some())
}

/// The demo's server: Asia/Seoul, as in the mockup, with nothing set.
fn demo_preferences() -> OwnerPreferences {
    OwnerPreferences {
        time_zone: None,
        language: OwnerLanguage::Ko,
        display_name: None,
        effective_time_zone: "Asia/Seoul".to_string(),
        server_time_zone: "Asia/Seoul".to_string(),
    }
}

fn initial() -> Load {
    if is_demo() { Load::Ready(demo_preferences()) } else { Load::Loading }
}

fn load(state: MutableState<Load>) {
    if is_demo() {
        return;
    }
    run_shared(async move { crate::app::services::services().client.api().owner_preferences().await }, move |r| {
        state.set(match r {
            Ok(v) => Load::Ready(v),
            Err(e) => Load::Failed(editor_error_text(&e)),
        })
    });
}

/// Saves `body` and posts `toast` once the server keeps it; a refusal posts the server's reason.
fn save(state: MutableState<Load>, body: OwnerPreferencesPut, toast: String) {
    if is_demo() {
        if let Load::Ready(cur) = state.get_untracked() {
            let effective_time_zone = body.time_zone.clone().unwrap_or_else(|| cur.server_time_zone.clone());
            state.set(Load::Ready(OwnerPreferences {
                time_zone: body.time_zone,
                language: body.language,
                display_name: body.display_name,
                effective_time_zone,
                server_time_zone: cur.server_time_zone,
            }));
        }
        notice::post(toast);
        return;
    }
    run_shared(async move { crate::app::services::services().client.api().put_owner_preferences(&body).await }, move |r| {
        match r {
            Ok(v) => {
                state.set(Load::Ready(v));
                notice::post(toast);
            }
            Err(e) => notice::post(editor_error_text(&e)),
        }
    });
}

/// The three rows, for the owner.
pub fn OwnerPreferencesRows() {
    let ui = shared_ui().clone();
    let who = remember(|| mutable_state_of(None::<Whoami>));
    launched_effect(("owner-preferences-who",), move || async move {
        if !is_demo() {
            run_shared(async move { crate::app::services::services().whoami().await }, move |w| who.set(w));
        }
    });
    let owner = can_edit(is_demo(), &ui.owner_claim.get().state, who.get().as_ref());
    OwnerPreferencesRowsAs(owner);
}

/// [`OwnerPreferencesRows`] with who may edit already decided.
pub fn OwnerPreferencesRowsAs(owner: bool) {
    let p = ember_theme().palette;
    let state = remember(|| mutable_state_of(initial()));
    launched_effect(("owner-preferences", owner), move || async move {
        if owner {
            load(state);
        }
    });
    if !owner {
        Label(OWNER_ONLY, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(2));
        return;
    }
    let prefs = match state.get() {
        Load::Loading => {
            Label(LOADING, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1));
            return;
        }
        Load::Failed(t) => {
            Label(&t, Fs::Sm, Weight::Regular, Some(paint(p.red.strong)), Some(3));
            return;
        }
        Load::Ready(v) => v,
    };

    let values = zone_values(prefs.time_zone.as_deref());
    let labels = zone_labels(&values, &prefs.server_time_zone);
    let chosen = values.iter().position(|v| *v == prefs.time_zone).unwrap_or(0);
    let language = prefs.language;
    let display_name = prefs.display_name.clone();
    PrefRow(TZ_TITLE, TZ_HINT, || {
        let values = values.clone();
        let display_name = display_name.clone();
        NamedSelect(TZ_TITLE, &labels[chosen], &labels, chosen, 240.0, move |i| {
            let Some(time_zone) = values.get(i).cloned() else { return };
            let toast = zone_toast(time_zone.as_deref());
            save(state, OwnerPreferencesPut { time_zone, language, display_name: display_name.clone() }, toast);
        });
    });
    let time_zone = prefs.time_zone.clone();
    PrefRow(LANG_TITLE, LANG_HINT, || {
        ChoiceRowFit(|| {
            for (lang, label) in LANGUAGES {
                let (time_zone, display_name) = (time_zone.clone(), display_name.clone());
                ChoiceButton(label, Choice::Radio, language == lang, true, true, move || {
                    let body = OwnerPreferencesPut { time_zone: time_zone.clone(), language: lang, display_name: display_name.clone() };
                    save(state, body, language_toast(lang).to_string());
                });
            }
        });
    });
    // The name is saved when the field is submitted or left, and only when it changed.
    let start = display_name.clone().unwrap_or_default();
    let typed = remember(move || mutable_state_of(start));
    let commit = move || {
        let name = display_name_of(&typed.get_untracked());
        if name == display_name {
            return;
        }
        let toast = name_toast(name.as_deref());
        save(state, OwnerPreferencesPut { time_zone: time_zone.clone(), language, display_name: name }, toast);
    };
    PrefRow(NAME_TITLE, NAME_HINT, || {
        let (on_submit, on_leave) = (commit.clone(), commit);
        EmberField(FieldOptions {
            fill_max_width: true,
            placeholder: NAME_PLACEHOLDER.to_string(),
            text: Some(typed.get_untracked()),
            label: Some(NAME_TITLE),
            on_value_change: Some(Box::new(move |v| typed.set(v))),
            on_submit: Some(Box::new(move |_| on_submit())),
            on_focus_lost: Some(Box::new(move || on_leave())),
            ..Default::default()
        });
    });
}

/// A setting row: its title and hint, and the control at the end.
fn PrefRow(title: &str, hint: &str, control: impl FnOnce()) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0).width(0.0), {
            Label(title, Fs::Sm, Weight::Medium, Some(paint(p.text)), Some(1));
            Label(hint, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
        }) };
        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().width(240.0), {
            control();
        }) };
    }) };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FR-S27: the list starts with the server's zone, then the mockup's zones, then a stored zone
    /// not among them.
    #[test]
    fn fr_s27_zone_list_matches_the_mockup() {
        let values = zone_values(None);
        assert_eq!(values.len(), 7);
        assert_eq!(values[0], None);
        assert_eq!(
            zone_labels(&values, "Asia/Seoul"),
            vec![
                "서버 시간대 (Asia/Seoul)",
                "Asia/Seoul",
                "Asia/Tokyo",
                "UTC",
                "Europe/London",
                "America/New_York",
                "America/Los_Angeles"
            ]
        );
        assert_eq!(zone_values(Some("Asia/Tokyo")).len(), 7);
        let more = zone_values(Some("Europe/Paris"));
        assert_eq!(more.last().cloned().flatten().as_deref(), Some("Europe/Paris"));
    }

    #[test]
    fn fr_s27_toasts_match_the_mockup() {
        assert_eq!(zone_toast(Some("UTC")), "시간대를 UTC(으)로 바꿨습니다");
        assert_eq!(zone_toast(None), "서버 시간대를 씁니다");
        assert_eq!(language_toast(OwnerLanguage::Ko), "서버가 보내는 글을 한국어로 씁니다");
        assert_eq!(language_toast(OwnerLanguage::En), "서버가 보내는 글을 English로 씁니다");
        assert_eq!(name_toast(Some("Brew")), "표시 이름을 Brew(으)로 바꿨습니다");
        assert_eq!(name_toast(None), "표시 이름을 지웠습니다");
    }

    /// FR-S27: the typed name is trimmed, and a blank one is no name.
    #[test]
    fn fr_s27_display_name_is_trimmed_and_blank_is_none() {
        assert_eq!(display_name_of("  Brew "), Some("Brew".to_string()));
        assert_eq!(display_name_of("   "), None);
        assert_eq!(display_name_of(""), None);
    }
}
