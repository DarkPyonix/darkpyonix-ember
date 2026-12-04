//! The 새 채널 sheet (FR-T10, FR-L12, #499): the `+` button of the channel list opens a form for
//! the name, the project and the project's agent sessions that join the channel.
//!
//! The decisions (name rules, members subset, hint, error sentences) are
//! `ui::channels::NewChannelDraft` and its functions. This file draws the sheet and sends
//! `Api::create_channel`. In review captures there is no channel list to write to, so the button tells why instead of opening a form that cannot create.

#![allow(non_snake_case)]

use compose_rust::runtime::{mutable_state_of, remember, MutableState};
use compose_rust::ui::Modifier;
use compose_rust::{Alignment, ShapeRole};

use super::channels::Feed;
use super::components::{AppButton, ButtonKind, EmberField, EmberSheet, FieldOptions, FilterChip, Label, NamedClickable, SheetFooter};
use super::notice;
use super::theme::*;
use crate::app::ui::channels::{
    agent_choices, create_error_text, default_new_project, AgentChoice, NewChannelDraft, Room, SAMPLE_NO_CREATE,
};
use crate::app::ui::project::{display_name, CloseAction, SettingsGuard, DISCARD_QUESTION};

/// What the sheet holds between recompositions.
#[derive(Clone)]
pub struct NewChannelState {
    pub open: MutableState<bool>,
    pub(super) draft: MutableState<NewChannelDraft>,
    busy: MutableState<bool>,
    /// The last failure, a fixed sentence.
    failure: MutableState<Option<String>>,
    pub(super) confirm: MutableState<bool>,
    /// A review window (debug builds, `EMBER_CR_NEWCHANNEL=1`): sample choices, 만들기 never sends.
    review: bool,
}

impl Default for NewChannelState {
    fn default() -> Self {
        Self::new()
    }
}

impl NewChannelState {
    pub fn new() -> NewChannelState {
        remember(|| {
            let review = review_hook();
            let draft = if review {
                let (projects, _) = review_sources();
                let mut d = NewChannelDraft::new(projects.first().map(String::as_str).unwrap_or(""));
                d.name = "리뷰 채널 (예시)".to_string();
                d
            } else {
                NewChannelDraft::default()
            };
            NewChannelState {
                open: mutable_state_of(review),
                draft: mutable_state_of(draft),
                busy: mutable_state_of(false),
                failure: mutable_state_of(None),
                confirm: mutable_state_of(false),
                review,
            }
        })
    }

    /// Starts an empty draft on the filtered project, else the first.
    pub(super) fn start(&self, filter: Option<&str>) {
        let projects = project_names();
        self.draft.set(NewChannelDraft::new(&default_new_project(filter, &projects)));
        self.failure.set(None);
        self.confirm.set(false);
        self.open.set(true);
    }

    fn close(&self) {
        self.open.set(false);
        self.confirm.set(false);
    }
}

/// The review hook (debug builds only): `EMBER_CR_NEWCHANNEL=1` with `EMBER_CR_ROUTE=channels`.
fn review_hook() -> bool {
    crate::app::ui::channels::new_channel_review_hook(
        crate::app::ui::review::var("EMBER_CR_NEWCHANNEL").ok().as_deref(),
        crate::app::ui::review::var("EMBER_CR_ROUTE").ok().as_deref(),
        cfg!(debug_assertions),
    )
}

/// Review sample choices: the sample rooms' projects and their agent members.
fn review_sources() -> (Vec<String>, Vec<AgentChoice>) {
    let mut projects: Vec<String> = Vec::new();
    let mut agents: Vec<AgentChoice> = Vec::new();
    for r in super::channels::sample_rooms() {
        if !projects.contains(&r.project) {
            projects.push(r.project.clone());
        }
        for m in r.members.iter().filter(|m| m.is_agent) {
            if !agents.iter().any(|a| a.id == m.id && a.project == r.project) {
                agents.push(AgentChoice { id: m.id.clone(), project: r.project.clone(), label: m.name.clone(), harness: m.harness.clone() });
            }
        }
    }
    (projects, agents)
}

fn project_names() -> Vec<String> {
    crate::app::services::try_services()
        .map(|s| {
            s.client.read(|st| {
                st.projects()
                    .into_iter()
                    .filter(|p| !st.project(&p.name).is_some_and(|pr| pr.archived))
                    .map(|p| p.name)
                    .collect()
            })
        })
        .unwrap_or_default()
}

/// The sessions of every project, for the member chips.
fn all_sessions() -> Vec<crate::core::wire::SessionRecord> {
    crate::app::services::try_services()
        .map(|s| {
            s.client.read(|st| {
                st.projects()
                    .iter()
                    .flat_map(|p| p.sessions.iter())
                    .filter_map(|id| st.session(id).map(|v| v.record.clone()))
                    .collect()
            })
        })
        .unwrap_or_default()
}

/// The sample name of the list header's `+`: 새 채널 and [`SAMPLE_NO_CREATE`], written out because a
/// name on a container is one of a fixed set (`components::NamedClickable`). A test keeps the
/// two in step.
pub const NEW_CHANNEL_SAMPLE_LABEL: &str = "새 채널, 예시 채널 목록에서는 채널을 만들 수 없습니다";

/// The round `+` of the list header. `live` is false for review captures and without services: a tap
/// then says why nothing is created. The ring itself is the control: a clickable container named
/// with `Modifier::label` (compose-rust#429, `components::NamedClickable`), so the press and the
/// focus ring follow the 32 px circle.
///
/// The button is the mockup's `.icon-btn.sm` at full opacity in every mode (review row CH6,
/// #894): it is never disabled, so it is not dimmed; when it cannot create, the toast and the
/// accessible name say why nothing is created.
pub fn NewChannelButton(st: &NewChannelState, live: bool, filter: Option<String>) {
    let p = ember_theme().palette;
    let st = st.clone();
    let label = if live { "새 채널" } else { NEW_CHANNEL_SAMPLE_LABEL };
    NamedClickable(
        label,
        Modifier::new()
            .size(H_CTL, H_CTL)
            .background(paint(p.surface))
            .border(1.0, paint(p.line))
            .shape_role(ShapeRole::Full),
        Alignment::Center,
        move || {
            if live {
                st.start(filter.as_deref());
            } else {
                notice::post(SAMPLE_NO_CREATE);
            }
        },
        move || {
            super::shell::NavIcon(super::shell::ICON_PLUS_SVG, p.text_2.to_argb(), 16.0);
        },
    );
}

/// Sends the draft. On success the list is read again, the new room opens and the sheet closes;
/// a failure is told in a fixed sentence and the draft stays.
fn create(st: &NewChannelState, feed: &Feed, open: &MutableState<Option<String>>, rooms: &[Room], agents: &[AgentChoice]) {
    if st.busy.get_untracked() {
        return;
    }
    let Some(body) = st.draft.get_untracked().to_new_channel(rooms, agents) else { return };
    st.busy.set(true);
    st.failure.set(None);
    let (st, feed, open) = (st.clone(), feed.clone(), *open);
    crate::app::services::run_shared(
        async move {
            let api = crate::app::services::services().client.api();
            let made = api.create_channel(&body).await?;
            // A failed re-read does not undo the create; the new room is added by hand then.
            let list = api.channels(None).await.ok();
            Ok::<_, crate::core::api::ApiError>((made, list))
        },
        move |r| {
            st.busy.set(false);
            match r {
                Ok((made, list)) => {
                    let old = feed.rooms.get_untracked();
                    match list {
                        Some(list) => feed.rooms.set(crate::app::ui::channels::rooms_from(&list, &old)),
                        None => feed.rooms.update(|v| v.push(crate::app::ui::channels::room_from(&made))),
                    }
                    if let Some(d) = crate::app::services::try_services().map(|s| s.ui.detail_open) {
                        d.set(true);
                    }
                    open.set(Some(made.id));
                    st.close();
                }
                Err(e) => {
                    tracing::warn!("create channel failed: {e}");
                    st.failure.set(Some(create_error_text(e.status(), e.code()).to_string()));
                }
            }
        },
    );
}

/// The sheet. `rooms` are the existing channels (a taken name is caught here), `feed` is `None`
/// when nothing can be created.
pub(super) fn NewChannelSheet(st: &NewChannelState, rooms: &[Room], feed: Option<Feed>, open: &MutableState<Option<String>>) {
    let p = ember_theme().palette;
    let draft = st.draft.get();
    let busy = st.busy.get();
    let request_close = {
        let st = st.clone();
        move || match SettingsGuard::new(st.busy.get_untracked(), !st.draft.get_untracked().is_dirty()).on_close() {
            CloseAction::Ignore => {}
            CloseAction::Confirm => st.confirm.set(true),
            CloseAction::Close => st.close(),
        }
    };
    let review = st.review;
    let (projects, agents) = if review {
        let (ps, all) = review_sources();
        (ps, all.into_iter().filter(|a| a.project == draft.project).collect::<Vec<_>>())
    } else {
        (project_names(), agent_choices(&all_sessions(), &draft.project))
    };
    let problem = draft.problem(rooms);
    let valid = problem.is_none() && (feed.is_some() || review) && !busy;
    let failure = st.failure.get();
    let sheet_open = st.open.get();

    EmberSheet("새 채널", sheet_open, request_close.clone(), None, || {
        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width(), {
            { use ::compose_rust::ui::Column; Column!(spacing = SP[3], modifier = Modifier::new().fill_max_width().padding(SP[4]), {
                // Name.
                { use ::compose_rust::ui::Column; Column!(spacing = 4.0, modifier = Modifier::new().fill_max_width(), {
                    Label("이름", Fs::Xs, Weight::Medium, Some(paint(p.text_2)), Some(1));
                    let d = st.draft;
                    EmberField(FieldOptions {
                        fill_max_width: true,
                        placeholder: "채널 이름".to_string(),
                        text: Some(draft.name.clone()),
                        enabled: Some(!busy),
                        on_value_change: Some(Box::new(move |v| {
                            let mut x = d.get_untracked();
                            x.name = v;
                            d.set(x);
                        })),
                        ..Default::default()
                    });
                    // An empty name is not an error yet; the 만들기 button simply waits.
                    if let Some(e) = problem.filter(|_| !draft.name.trim().is_empty()) {
                        Label(e.text(), Fs::Sm, Weight::Regular, Some(paint(p.red.strong)), None);
                    }
                }) };
                // Project.
                { use ::compose_rust::ui::Column; Column!(spacing = 4.0, modifier = Modifier::new().fill_max_width(), {
                    Label("프로젝트", Fs::Xs, Weight::Medium, Some(paint(p.text_2)), Some(1));
                    if projects.is_empty() {
                        Label("프로젝트가 없습니다", Fs::Sm, Weight::Regular, Some(paint(p.muted)), None);
                    }
                    { use ::compose_rust::ui::ScrollRow; ScrollRow!(modifier = Modifier::new().fill_max_width().height(H_CTL + SP[0]), {
                        for name in projects.iter() {
                            let (d, n) = (st.draft, name.clone());
                            FilterChip(&display_name(name), *name == draft.project, move || {
                                let mut x = d.get_untracked();
                                x.set_project(&n);
                                d.set(x);
                            });
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
                        }
                    }) };
                }) };
                // Members.
                { use ::compose_rust::ui::Column; Column!(spacing = 4.0, modifier = Modifier::new().fill_max_width(), {
                    Label("멤버 (에이전트)", Fs::Xs, Weight::Medium, Some(paint(p.text_2)), Some(1));
                    if agents.is_empty() {
                        Label("이 프로젝트에는 에이전트 세션이 없습니다", Fs::Sm, Weight::Regular, Some(paint(p.muted)), None);
                    }
                    { use ::compose_rust::ui::ScrollRow; ScrollRow!(modifier = Modifier::new().fill_max_width().height(H_CTL + SP[0]), {
                        for a in agents.iter() {
                            let (d, id) = (st.draft, a.id.clone());
                            FilterChip(&a.label, draft.has_member(&a.id), move || {
                                let mut x = d.get_untracked();
                                x.toggle_member(&id);
                                d.set(x);
                            });
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
                        }
                    }) };
                    if let Some(h) = draft.members_hint() {
                        Label(h, Fs::Sm, Weight::Regular, Some(paint(p.muted)), None);
                    }
                }) };
                if let Some(f) = failure.as_ref() {
                    Label(f, Fs::Sm, Weight::Regular, Some(paint(p.red.strong)), None);
                }
                if feed.is_none() && !review {
                    Label(SAMPLE_NO_CREATE, Fs::Sm, Weight::Regular, Some(paint(p.muted)), None);
                }
            }) };
        }) };
        SheetFooter(|| {
            AppButton("취소", None, ButtonKind::Default, true, !busy, false, request_close.clone());
            let (s2, f2, o2) = (st.clone(), feed.clone(), *open);
            let (rooms2, agents2) = (rooms.to_vec(), agents.clone());
            AppButton(if busy { "만드는 중" } else { "만들기" }, None, ButtonKind::Primary, true, valid, false, move || {
                if s2.review {
                    notice::post(SAMPLE_NO_CREATE);
                } else if let Some(f) = &f2 {
                    create(&s2, f, &o2, &rooms2, &agents2);
                }
            });
        });
    });
    // The unsaved-changes question (FR-L26 pattern): 닫기 leaves, 계속 편집 goes back.
    {
        let keep = {
            let c = st.confirm;
            move || c.set(false)
        };
        EmberSheet("변경 사항", st.confirm.get() && sheet_open, keep, None, || {
            { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width().padding(SP[4]), {
                Label(DISCARD_QUESTION, Fs::Md, Weight::Regular, None, Some(3));
            }) };
            SheetFooter(|| {
                AppButton("계속 편집", None, ButtonKind::Default, true, true, false, keep);
                let s = st.clone();
                AppButton("닫기", None, ButtonKind::Primary, true, true, false, move || s.close());
            });
        });
    }
}

/// Review row CH6 (#894): what the list header's "+" sends to the toolkit.
#[cfg(test)]
mod review_tests {
    use super::*;
    use compose_rust::protocol::{decode_batch, Mutation};
    use compose_rust::{Host, Recomposer};

    /// Every modifier and property the button sends, as debug text.
    fn sent(live: bool) -> (Vec<String>, Vec<String>) {
        let mut host = Host::new(move || {
            Box::new(Recomposer::new(move || {
                let st = NewChannelState::new();
                NewChannelButton(&st, live, None);
            }))
        });
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let (mut mods, mut props) = (Vec::new(), Vec::new());
        for m in batch.iter() {
            match m {
                Mutation::SetModifier { modifier, .. } => mods.push(format!("{modifier:?}")),
                Mutation::SetProp { property, value, .. } => props.push(format!("{property:?}={value:?}")),
                _ => {}
            }
        }
        (mods, props)
    }

    #[test]
    fn fr_l12_new_channel_button_keeps_full_opacity_in_every_mode() {
        let _guard = crate::app::services::test_guard();
        for live in [false, true] {
            let (mods, _) = sent(live);
            assert!(!mods.is_empty(), "the button sends its ring");
            assert!(!mods.iter().any(|m| m.starts_with("Alpha(")), "live={live}: the button is dimmed: {mods:?}");
        }
        let src = include_str!("new_channel.rs");
        let src = &src[..src.find("mod review_tests {").unwrap()];
        let button = &src[src.find("pub fn NewChannelButton(").unwrap()..];
        let button = &button[..button.find("\n}\n").unwrap()];
        assert!(!button.contains(".alpha("));
        // `.icon-btn.sm`: 32 px, `surface`, a 1 px `line` border, a `text-2` glyph.
        assert!(button.contains(".size(H_CTL, H_CTL)"));
        assert!(button.contains(".background(paint(p.surface))"));
        assert!(button.contains(".border(1.0, paint(p.line))"));
        assert!(button.contains("NavIcon(super::shell::ICON_PLUS_SVG, p.text_2.to_argb(), 16.0);"));
    }

    #[test]
    fn fr_l12_new_channel_button_says_why_over_sample_rooms() {
        let _guard = crate::app::services::test_guard();
        let (_, sample) = sent(false);
        let name = format!("AccessibleName=String({:?})", format!("새 채널, {SAMPLE_NO_CREATE}"));
        assert!(sample.contains(&name), "the sample name carries the reason: {sample:?}");
        assert_eq!(NEW_CHANNEL_SAMPLE_LABEL, format!("새 채널, {SAMPLE_NO_CREATE}"));
        let (_, live) = sent(true);
        assert!(live.contains(&"AccessibleName=String(\"새 채널\")".to_string()), "{live:?}");
        // The ring is the control (compose-rust#429, #673): one clickable box, no button over it.
        for live in [false, true] {
            let (mods, props) = sent(live);
            assert_eq!(props.iter().filter(|p| p.starts_with("OnClick=")).count(), 1, "{props:?}");
            assert!(mods.iter().any(|m| m.starts_with("Semantics") && m.contains("Button")), "{mods:?}");
            assert_eq!(mods.iter().filter(|m| m.starts_with("PressFeedback")).count(), 1, "{mods:?}");
        }
        let src = include_str!("new_channel.rs").split("mod review_tests {").next().unwrap();
        assert!(!src.contains(&["cu::", "Button("].concat()), "no toolkit button over the ring");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use compose_rust::protocol::{decode_batch, Mutation, PropertyValue};
    use compose_rust::{Host, PropertyKind, Recomposer, WidgetKind};

    #[test]
    fn fr_t10_new_channel_name_field_emits_controlled_text() {
        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                let st = NewChannelState::new();
                remember(|| {
                    st.open.set(true);
                    let mut draft = NewChannelDraft::new("alpha");
                    draft.name = "설계 채널".to_string();
                    st.draft.set(draft);
                });
                let open = remember(|| mutable_state_of(None::<String>));
                NewChannelSheet(&st, &[], None, &open);
            }))
        });
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let text_fields: Vec<u32> = batch
            .iter()
            .filter_map(|m| match m {
                Mutation::Create { node_id, widget: WidgetKind::TextField } => Some(*node_id),
                _ => None,
            })
            .collect();
        assert_eq!(text_fields.len(), 1, "expected one channel-name TextField");
        let field_id = text_fields[0];
        let field_texts: Vec<&str> = batch
            .iter()
            .filter_map(|m| match m {
                Mutation::SetProp { node_id, property: PropertyKind::Text, value: PropertyValue::String(s) }
                    if *node_id == field_id =>
                {
                    Some(*s)
                }
                _ => None,
            })
            .collect();
        assert_eq!(field_texts, vec!["설계 채널"], "channel-name TextField must emit controlled PropertyKind::Text");
    }
}
