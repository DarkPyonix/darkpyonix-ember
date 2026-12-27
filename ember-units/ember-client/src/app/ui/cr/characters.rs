//! compose-rust version of the drawn team characters (#220 phase 4): [`Character`] and the
//! [`StylePicker`] of the project settings sheet.
//!
//! The drawing itself (`svg`, styles, states, seeds) is pure code in `ui::characters` and is
//! used as it is; only the two components are rewritten.

#![allow(non_snake_case)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;

use compose_rust::runtime::{
    MutableState, delay, launched_effect, mutable_state_of, remember_with_key,
};
use compose_rust::ui::{Modifier, Role};
use compose_rust::{
    Alignment, AssetKind, GraphicsLayer, ReducedMotion, TextAlign, TextOverflow, TypeRole,
    reduced_motion,
};

pub use crate::app::ui::characters::{
    crown_shown, family_of, svg, CharSpec, CharState, CharStyle, Family,
};

use super::components::{Label, Txt};
use super::theme::*;

thread_local! {
    /// Drawn documents by their text. The toolkit takes `'static` bytes, so each distinct
    /// character (style, name, state, size, scheme) is leaked once and reused.
    static DOCS: RefCell<HashMap<String, &'static [u8]>> = RefCell::new(HashMap::new());
}

fn doc_bytes(doc: String) -> &'static [u8] {
    DOCS.with(|cache| {
        *cache
            .borrow_mut()
            .entry(doc.clone())
            .or_insert_with(|| Box::leak(doc.into_bytes().into_boxed_slice()))
    })
}

/// Subtle periodic motion parameters for an active team character (FR-L22, #1089).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CharAnim {
    pub interval_ms: u64,
    pub scale_delta: f32,
    pub offset_y: f32,
}

/// Returns the subtle animation cadence and transform deltas for active character states
/// (`Run`, `Wait`), or `None` for static states (`Idle`, `Done`, `Fail`) so idle characters
/// spawn zero timers (FR-L22, #1089).
pub fn char_anim_for(state: CharState) -> Option<CharAnim> {
    match state {
        CharState::Run => Some(CharAnim {
            interval_ms: 900,
            scale_delta: 0.03,
            offset_y: -1.5,
        }),
        CharState::Wait => Some(CharAnim {
            interval_ms: 1200,
            scale_delta: 0.02,
            offset_y: -1.0,
        }),
        CharState::Idle | CharState::Done | CharState::Fail => None,
    }
}

fn char_anim_modifier(size: f32, anim: CharAnim, active_phase: bool) -> Modifier {
    let layer = if active_phase {
        GraphicsLayer {
            scale_x: 1.0 + anim.scale_delta,
            scale_y: 1.0 + anim.scale_delta,
            translation_y: anim.offset_y,
            ..GraphicsLayer::default()
        }
    } else {
        GraphicsLayer::default()
    };
    Modifier::new().size(size, size).graphics_layer(layer)
}

/// A drawn character. `project` picks the project's style from the server (FR-L26.3) and decides the crown
/// (never in 기본 프로젝트); an empty project means the default style.
pub fn Character(
    agent: &str,
    leader: bool,
    size: f32,
    name: &str,
    project: &str,
    state: CharState,
    role: Option<&str>,
) {
    let theme = ember_theme();
    // The style and the per-member overrides from the server only (FR-L26.3).
    let (server, server_overrides) = crate::app::services::try_services()
        .map(|s| {
            s.client.read(|st| {
                st.project(project)
                    .map(|p| (p.character_style.clone(), Some(p.character_overrides.clone())))
                    .unwrap_or((None, None))
            })
        })
        .unwrap_or((None, None));
    let style = crate::app::ui::project::effective_style(server.as_deref());
    let overrides = crate::app::ui::characters::effective_character_overrides(server_overrides.as_ref());
    let base = CharSpec {
        style,
        name: name.to_string(),
        agent: agent.to_string(),
        state,
        lead: crown_shown(project, leader),
        role: role.map(str::to_string),
        dark: theme.scheme == Scheme::Dark,
        pin: None,
    };
    let spec = crate::app::ui::characters::apply_character_override(base, project, overrides.get(name));
    let anim = if reduced_motion() == ReducedMotion::On {
        None
    } else {
        char_anim_for(spec.state)
    };
    if let Some(anim) = anim {
        let phase: MutableState<bool> = remember_with_key(spec.state, || mutable_state_of(false));
        let phase_effect = phase;
        launched_effect((spec.state, anim.interval_ms), move || async move {
            loop {
                delay(Duration::from_millis(anim.interval_ms)).await;
                phase_effect.set(!phase_effect.get_untracked());
            }
        });
        let modifier = char_anim_modifier(size, anim, phase.get());
        draw_with_modifier(&spec, modifier);
    } else {
        draw(&spec, size);
    }
}

fn draw_with_modifier(spec: &CharSpec, modifier: Modifier) {
    let id = compose_rust::asset(AssetKind::Svg, doc_bytes(svg(spec)));
    { use ::compose_rust::ui::Image; Image!(id, modifier = modifier) };
}

pub fn draw(spec: &CharSpec, size: f32) {
    draw_with_modifier(spec, Modifier::new().size(size, size));
}

/// The gap between style cards (`.cs-grid` gap `--sp2`).
pub const STYLE_CARD_GAP: f32 = 8.0;
/// A style card's padding (`.cs-card` padding `--sp3`).
pub const STYLE_CARD_PAD: f32 = 12.0;
/// The character box of a card (`.cs-art` 56 px) and the character in it (48 px).
pub const STYLE_CARD_ART: (f32, f32) = (56.0, 48.0);
/// The gap between the art, the name and the description (`.cs-card` gap `--sp1`).
pub const STYLE_CARD_INNER_GAP: f32 = 4.0;
/// The description's lines at 12/18: three in three columns, four in two (the mockup's copy
/// takes two to three lines at 1440), with an ellipsis after that.
pub fn style_card_desc_lines(columns: usize) -> u32 {
    if columns >= 3 { 3 } else { 4 }
}

/// One card's height for `columns`: padding, art, name (13/20), the description's lines (12/18),
/// padding. Every card of a row is this high, as the mockup's grid row stretches them.
pub fn style_card_height(columns: usize) -> f32 {
    STYLE_CARD_PAD
        + STYLE_CARD_ART.0
        + STYLE_CARD_INNER_GAP
        + 20.0
        + STYLE_CARD_INNER_GAP
        + 18.0 * style_card_desc_lines(columns) as f32
        + STYLE_CARD_PAD
}

/// The picker's columns: three, two at a window 560 dp wide or narrower (`.cs-grid` and its
/// `@media (max-width:560px)`). A window that has not reported its width counts as wide.
pub fn style_picker_columns(window_width_dp: f32) -> usize {
    if window_width_dp > 0.0 && window_width_dp <= 560.0 {
        2
    } else {
        3
    }
}

/// The picker's height for `columns`: its rows of cards and the gaps between them.
pub fn style_picker_height(columns: usize) -> f32 {
    let rows = CharStyle::ALL.len().div_ceil(columns.max(1));
    rows as f32 * style_card_height(columns) + rows.saturating_sub(1) as f32 * STYLE_CARD_GAP
}

/// The 팀 캐릭터 picker of the 새 프로젝트 and project settings sheets: the mockup's six
/// `.cs-card`s in a grid of three columns (two at 560 dp and below), FR-L26.1. The whole card is
/// a radio button; a pick goes to `on_pick`, and the sheet keeps it in its draft and saves it
/// with 저장 or 만들기 (FR-L26).
pub fn StylePicker(seed_name: &str, current: CharStyle, on_pick: impl FnMut(CharStyle) + Clone + 'static) {
    let columns = style_picker_columns(crate::app::ui::window_size::current_window_size().width_dp);
    StyleGrid(seed_name, current, columns, on_pick);
}

fn StyleGrid(seed_name: &str, current: CharStyle, columns: usize, on_pick: impl FnMut(CharStyle) + Clone + 'static) {
    { use ::compose_rust::ui::Column; Column!(spacing = STYLE_CARD_GAP, modifier = Modifier::new().fill_max_width(), {
        for row in CharStyle::ALL.chunks(columns.max(1)) {
            { use ::compose_rust::ui::Row; Row!(spacing = STYLE_CARD_GAP, modifier = Modifier::new().fill_max_width(), {
                for &style in row {
                    let mut pick = on_pick.clone();
                    StyleCard(seed_name, style, style == current, columns, move || pick(style));
                }
                // A short last row keeps the cards at the grid's column width.
                for _ in row.len()..columns.max(1) {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                }
            }) };
        }
    }) };
}

/// One `.cs-card`: the character, the style name and its description, chosen or not.
fn StyleCard(seed_name: &str, style: CharStyle, chosen: bool, columns: usize, on_click: impl FnMut() + 'static) {
    let theme = ember_theme();
    let p = theme.palette;
    let dark = theme.scheme == Scheme::Dark;
    let (fill, line) = super::components::card_colors(chosen, p);
    let card = Modifier::new()
        .weight(1.0)
        .height(style_card_height(columns))
        .background(paint(fill))
        .border(1.0, paint(line))
        .squircle(CORNER_MD)
        .role(Role::RadioButton)
        .checked(chosen)
        .label(style.label());
    super::components::ClickableAs(card, super::components::Press::Card, Alignment::TopCenter, on_click, || {
        { use ::compose_rust::ui::Column; Column!(alignment = Alignment::TopCenter, spacing = STYLE_CARD_INNER_GAP, modifier = Modifier::new().fill_max_width().padding(STYLE_CARD_PAD), {
                { use ::compose_rust::ui::Box; Box!(alignment = Alignment::Center, modifier = Modifier::new().size(STYLE_CARD_ART.0, STYLE_CARD_ART.0), {
                        draw(
                            &CharSpec {
                                style,
                                name: seed_name.to_string(),
                                agent: "claude".into(),
                                state: CharState::Idle,
                                lead: false,
                                role: Some("리뷰어".into()),
                                dark,
                                pin: None,
                            },
                            STYLE_CARD_ART.1,
                        );
                    }) };
                Label(style.label(), Fs::Sm, Weight::Semibold, None, Some(1));
                // `.cs-s`: 12/18 muted, centred like the card (`text-align:center`).
                Txt(
                    style.blurb(),
                    TypeRole::Caption,
                    Some(paint(p.muted)),
                    Some(style_card_desc_lines(columns)),
                    Some(TextOverflow::Ellipsis),
                    None,
                    Some(TextAlign::Center),
                );
            }) };
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use compose_rust::{Host, Recomposer};

    /// #1627: a character that is drawn no more is let go of.
    #[test]
    fn nfr_l5_100_names_leave_one_picture_of_a_character() {
        fn member(n: usize) {
            let spec = CharSpec {
                style: CharStyle::Mongle,
                name: format!("member {n}"),
                agent: "codex".into(),
                state: CharState::Idle,
                lead: false,
                role: None,
                dark: false,
                pin: None,
            };
            draw(&spec, 48.0);
        }
        let (first, last) = super::super::picture_count::over_100_steps(member);
        assert_eq!(first, 1);
        assert!(last <= 2, "{last} pictures after 100 names");
    }

    #[test]
    fn fr_l26_1_picker_is_three_columns_and_two_at_560_and_below() {
        assert_eq!(style_picker_columns(1440.0), 3);
        assert_eq!(style_picker_columns(561.0), 3);
        assert_eq!(style_picker_columns(560.0), 2);
        assert_eq!(style_picker_columns(390.0), 2);
        assert_eq!(style_picker_columns(0.0), 3, "an unreported window counts as wide");
        // 12 + 56 + 4 + 20 + 4 + 3 x 18 + 12 in three columns (the mockup's card is 163 px at
        // 1440), four description lines in two.
        assert_eq!((style_card_desc_lines(3), style_card_desc_lines(2)), (3, 4));
        assert_eq!(style_card_height(3), 162.0);
        assert_eq!(style_card_height(2), 180.0);
        assert_eq!(style_picker_height(3), 2.0 * 162.0 + 8.0);
        assert_eq!(style_picker_height(2), 3.0 * 180.0 + 16.0);
    }

    #[test]
    fn fr_l26_1_card_description_is_the_mockups_copy() {
        // chars.js STYLES[].desc, which project.html loads (r5: the cards showed one short line).
        let want = [
            (CharStyle::Mongle, "눈, 입, 볼이 있는 기본 캐릭터입니다. 이름에 따라 몸 모양과 색이 조금씩 달라집니다."),
            (CharStyle::Malang, "이름으로 정해지는 말랑한 블롭입니다. 얼굴은 눈만 있고 상태는 몸의 움직임으로 보입니다."),
            (CharStyle::Crew, "짧은 팔다리가 달린 둥근 사각 몸에 역할 소품(왕관, 넥타이, 헤드폰, 모자)을 답니다."),
            (CharStyle::Pocket, "삼각형, 구름, 토끼, 물방울 같은 단순한 몸에 소품 하나를 단 마스코트입니다. 둥둥 떠 있습니다."),
            (CharStyle::Cream, "크림색 둥근 몸에 하네스 색 옷을 입습니다. 점 눈과 작은 입만 있습니다."),
            (CharStyle::Keyring, "고리에 매달려 흔들리는 작은 참입니다. 좁은 자리에 맞습니다."),
        ];
        assert_eq!(want.len(), CharStyle::ALL.len());
        for (style, text) in want {
            assert_eq!(style.blurb(), text, "{style:?}");
        }
    }

    #[test]
    fn fr_l26_1_card_sends_its_description_lines_and_height_per_column_count() {
        use compose_rust::protocol::{decode_batch, Mutation, PropertyValue};
        use compose_rust::PropertyKind;
        let _guard = crate::app::services::test_guard();
        for (columns, lines, height) in [(3usize, 3i64, 162.0f32), (2, 4, 180.0)] {
            let mut host = Host::new(move || {
                Box::new(Recomposer::new(move || StyleGrid("ember", CharStyle::Crew, columns, |_| {})))
            });
            let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
            let line_props = batch
                .iter()
                .filter(|m| matches!(m, Mutation::SetProp { property: PropertyKind::MaxLines, value: PropertyValue::Integer(n), .. } if *n == lines))
                .count();
            assert!(line_props >= CharStyle::ALL.len(), "{columns} columns: each description takes {lines} lines");
            let h = format!("Height({height:?})");
            let cards = batch
                .iter()
                .filter(|m| matches!(m, Mutation::SetModifier { modifier, .. } if format!("{modifier:?}") == h))
                .count();
            assert_eq!(cards, CharStyle::ALL.len(), "{columns} columns: every card is {height} high");
            // The character is 48 px in its 56 px box, as the mockup draws it.
            let mods: Vec<String> = batch
                .iter()
                .filter_map(|m| match m {
                    Mutation::SetModifier { modifier, .. } => Some(format!("{modifier:?}")),
                    _ => None,
                })
                .collect();
            assert!(mods.windows(2).any(|w| w[0] == "Width(48.0)" && w[1] == "Height(48.0)"), "{mods:?}");
        }
    }

    #[test]
    fn fr_l26_1_each_style_is_one_bordered_clickable_card() {
        use compose_rust::protocol::{decode_batch, Mutation, PropertyValue};
        use compose_rust::PropertyKind;
        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| Box::new(Recomposer::new(|| StyleGrid("ember", CharStyle::Crew, 3, |_| {}))));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let clicks = batch
            .iter()
            .filter(|m| matches!(m, Mutation::SetProp { property: PropertyKind::OnClick, value: PropertyValue::Integer(_), .. }))
            .count();
        assert_eq!(clicks, CharStyle::ALL.len(), "the card is the control, no inner button");
        let mods: Vec<String> = batch
            .iter()
            .filter_map(|m| match m {
                Mutation::SetModifier { modifier, .. } => Some(format!("{modifier:?}")),
                _ => None,
            })
            .collect();
        assert_eq!(mods.iter().filter(|m| *m == "Height(162.0)").count(), CharStyle::ALL.len(), "{mods:?}");
        assert!(mods.iter().filter(|m| m.starts_with("Border")).count() >= CharStyle::ALL.len(), "{mods:?}");
        assert!(mods.iter().any(|m| m == "Padding(12.0)"), "{mods:?}");
        // `Modifier::size` is sent as a width and a height.
        assert!(mods.windows(2).any(|w| w[0] == "Width(56.0)" && w[1] == "Height(56.0)"), "the 56 px art box: {mods:?}");
        let buttons = batch
            .iter()
            .filter(|m| matches!(m, Mutation::Create { widget, .. } if format!("{widget:?}") == "Button"))
            .count();
        assert_eq!(buttons, 0, "no AppButton inside the card");
        let src = include_str!("characters.rs");
        let card = &src[src.find("fn StyleCard(").unwrap()..];
        assert!(card.contains(".role(Role::RadioButton)") && card.contains(".checked(chosen)"));
        assert!(card.contains("card_colors(chosen, p)"));
    }

    #[test]
    fn fr_l24_the_style_picker_lists_every_style_label() {
        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| Box::new(Recomposer::new(|| StylePicker("ember", CharStyle::Crew, |_| {}))));
        let batch = compose_rust::protocol::decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let text: String = batch.iter().map(|m| format!("{m:?}")).collect();
        for style in CharStyle::ALL {
            assert!(text.contains(style.label()), "missing {}", style.label());
        }
    }

    #[test]
    fn fr_l22_char_anim_for_animates_active_states_only() {
        for state in [CharState::Run, CharState::Wait] {
            let anim = char_anim_for(state).unwrap_or_else(|| panic!("{state:?} should animate"));
            assert!(
                (700..=1500).contains(&anim.interval_ms),
                "{state:?} interval_ms={} should be calm and non-distracting",
                anim.interval_ms
            );
            assert!(
                anim.scale_delta > 0.0 && anim.scale_delta <= 0.05,
                "{state:?} scale_delta={} should be subtle",
                anim.scale_delta
            );
            assert!(
                anim.offset_y < 0.0 && anim.offset_y.abs() <= 3.0,
                "{state:?} offset_y={} should be a subtle upward bob",
                anim.offset_y
            );
            assert_ne!(
                char_anim_modifier(48.0, anim, false),
                char_anim_modifier(48.0, anim, true),
                "{state:?} phase toggle must change the visual transform"
            );
        }
        for state in [CharState::Idle, CharState::Done, CharState::Fail] {
            assert_eq!(
                char_anim_for(state),
                None,
                "{state:?} must stay static with zero timer overhead"
            );
        }
        // Exhaustively account for every CharState variant.
        let animated_count = CharState::ALL
            .into_iter()
            .filter(|&s| char_anim_for(s).is_some())
            .count();
        assert_eq!(animated_count, 2);
    }

    #[test]
    fn fr_l22_character_renders_cleanly_for_animated_and_static_states() {
        use compose_rust::protocol::{decode_batch, Mutation};
        let _guard = crate::app::services::test_guard();
        for state in CharState::ALL {
            let mut host = Host::new(move || {
                Box::new(Recomposer::new(move || {
                    Character("claude", false, 48.0, "ember", "demo", state, None);
                }))
            });
            let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
            let mods: Vec<String> = batch
                .iter()
                .filter_map(|m| match m {
                    Mutation::SetModifier { modifier, .. } => Some(format!("{modifier:?}")),
                    _ => None,
                })
                .collect();
            assert!(
                mods.windows(2).any(|w| w[0] == "Width(48.0)" && w[1] == "Height(48.0)"),
                "{state:?} must preserve outer 48x48 dimensions: {mods:?}"
            );
            let has_transform = batch.iter().any(|m| {
                matches!(
                    m,
                    Mutation::SetModifier {
                        modifier: compose_rust::schema::Modifier::Transform { .. },
                        ..
                    }
                )
            });
            let expect_animated = char_anim_for(state).is_some();
            assert_eq!(
                has_transform, expect_animated,
                "{state:?}: animated states apply a graphics_layer transform, static states do not ({mods:?})"
            );
        }
    }
}
