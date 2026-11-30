//! The strip of a 지식 conversation and 에이전트 만들기 (SPEC FR-S19 (3), FR-L42; INTENT D59).
//!
//! The strip sits under the top bar of a 지식 conversation. 에이전트 만들기 opens a sheet where the
//! person edits the name and the instructions; creating it asks the server to make another agent
//! from this conversation (`POST /api/sessions/{id}/agents`), every press makes one more. The
//! agents made from the conversation are listed under the strip, and each can start a session
//! that gets the conversation as reference.

#![allow(non_snake_case)]

use compose_rust::runtime::{launched_effect, mutable_state_of, remember_with_key};
use compose_rust::ui::Modifier;
use compose_rust::{Alignment, SpaceRole};

use super::components::{AppButton, ButtonKind, EmberField, EmberSheet, FieldOptions, Label, SheetFooter};
use super::ko;
use super::notice;
use super::theme::*;
use crate::app::server::{CreateSession, KnowledgeAgent};
use crate::app::services::{run_shared, services};
use crate::app::ui::coexist::shared_ui;
use crate::core::wire::ChatMode;

/// The name the create sheet starts with.
pub fn default_agent_name(title: &str) -> String {
    let t = title.trim();
    if t.is_empty() { "새 에이전트".to_string() } else { format!("{t} 에이전트") }
}

/// Whether 만들기 is enabled: not already creating, and a name typed.
pub fn can_make(busy: bool, name: &str) -> bool {
    !busy && !name.trim().is_empty()
}

/// The session a made agent starts: an 에이전트 conversation in its project, on its harness, in
/// the folder of the 지식 conversation, carrying the agent so the server adds the reference.
pub fn start_request(agent: &KnowledgeAgent, cwd: &str) -> CreateSession {
    CreateSession {
        project: agent.project.clone(),
        agent: agent.harness.clone(),
        cwd: cwd.to_string(),
        model: None,
        title: Some(agent.name.clone()),
        chat_mode: ChatMode::Agent,
        agent_profile: Some(agent.id.clone()),
        account: None,
        mode: None,
        effort: None,
    }
}

/// The strip, the list of agents made from this conversation, and the create sheet.
pub fn KnowledgeStrip(sid: &str, title: &str, cwd: &str) {
    let ui = shared_ui().clone();
    let p = ember_theme().palette;
    let key = sid.to_string();
    let agents = remember_with_key(key.clone(), || mutable_state_of(Vec::<KnowledgeAgent>::new()));
    let open = remember_with_key(key.clone(), || mutable_state_of(false));
    let name = remember_with_key(key.clone(), || mutable_state_of(String::new()));
    let instructions = remember_with_key(key.clone(), || mutable_state_of(String::new()));
    let busy = remember_with_key(key, || mutable_state_of(false));

    {
        let (agents, sid_load) = (agents.clone(), sid.to_string());
        launched_effect(sid.to_string(), move || async move {
            if services().demo.is_some() {
                return;
            }
            let (agents, sid) = (agents.clone(), sid_load.clone());
            run_shared(async move { services().conversation_agents(&sid).await }, move |r| {
                if let Ok(list) = r {
                    agents.set(list);
                }
            });
        });
    }

    let open_sheet = {
        let (open, name, instructions) = (open.clone(), name.clone(), instructions.clone());
        let initial = default_agent_name(title);
        move || {
            name.set(initial.clone());
            instructions.set(String::new());
            open.set(true);
        }
    };
    let close = {
        let (open, busy) = (open.clone(), busy.clone());
        move || {
            if !busy.get_untracked() {
                open.set(false);
            }
        }
    };
    let create = {
        let (open, name, instructions, busy, agents) =
            (open.clone(), name.clone(), instructions.clone(), busy.clone(), agents.clone());
        let sid = sid.to_string();
        move || {
            let n = name.get_untracked();
            if !can_make(busy.get_untracked(), &n) {
                return;
            }
            busy.set(true);
            let ins = instructions.get_untracked();
            let (sid, open, busy, agents) = (sid.clone(), open.clone(), busy.clone(), agents.clone());
            run_shared(async move { services().make_agent(&sid, &n, &ins).await }, move |r| {
                busy.set(false);
                match r {
                    Ok(a) => {
                        agents.update(|l| l.push(a));
                        open.set(false);
                    }
                    Err(e) => notice::post(format!("에이전트를 만들지 못했습니다: {e}")),
                }
            });
        }
    };

    { use ::compose_rust::ui::Column; Column!(space_role = SpaceRole::Sm, modifier = Modifier::new().fill_max_width(), {
        { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, space_role = SpaceRole::Sm, modifier = Modifier::new().fill_max_width().background(paint(p.surface_2)).padding(SP[2]), {
            { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().weight(1.0), {
                Label(ko::KNOWLEDGE_STRIP, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
            }) };
            AppButton("에이전트 만들기", None, ButtonKind::Default, true, true, false, open_sheet);
        }) };
        let made = agents.get();
        if !made.is_empty() {
            Label("이 지식으로 만든 에이전트", Fs::Xs, Weight::Medium, Some(paint(p.muted)), Some(1));
        }
        for a in made {
            let body = start_request(&a, cwd);
            let ui = ui.clone();
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, space_role = SpaceRole::Sm, modifier = Modifier::new().fill_max_width(), {
                { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().weight(1.0), {
                    Label(&a.name, Fs::Sm, Weight::Medium, Some(paint(p.text)), Some(1));
                }) };
                AppButton("시작", None, ButtonKind::Default, true, true, false, move || {
                    let (body, ui) = (body.clone(), ui.clone());
                    run_shared(async move { services().create_session(&body).await }, move |r| match r {
                        Ok(rec) => ui.open_conversation(&rec.id),
                        Err(e) => notice::post(format!("에이전트를 시작하지 못했습니다: {e}")),
                    });
                });
            }) };
        }
        EmberSheet("에이전트 만들기", open.get(), close.clone(), None, || {
            { use ::compose_rust::ui::Column; Column!(space_role = SpaceRole::Md, modifier = Modifier::new().fill_max_width().padding(SP[4]), {
                Label("이름", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                let v = name.clone();
                EmberField(FieldOptions {
                    fill_max_width: true,
                    text: Some(name.get_untracked()),
                    on_value_change: Some(Box::new(move |t| v.set(t))),
                    ..Default::default()
                });
                Label("지침", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                let v = instructions.clone();
                EmberField(FieldOptions {
                    fill_max_width: true,
                    multiline: true,
                    height: Some(140.0),
                    placeholder: "이 지식으로 무엇을 하는 에이전트인지 적어 주세요".to_string(),
                    on_value_change: Some(Box::new(move |t| v.set(t))),
                    ..Default::default()
                });
                Label(
                    "이 대화가 에이전트의 참고 자료로 붙습니다",
                    Fs::Xs,
                    Weight::Regular,
                    Some(paint(p.muted)),
                    Some(2),
                );
            }) };
            SheetFooter(|| {
                if busy.get() {
                    { use ::compose_rust::ui::IndeterminateProgressIndicator; IndeterminateProgressIndicator!(circular = true, modifier = Modifier::new().size(18.0, 18.0)) };
                }
                AppButton("취소", None, ButtonKind::Default, true, !busy.get(), false, close.clone());
                AppButton("만들기", None, ButtonKind::Primary, true, can_make(busy.get(), &name.get()), false, create);
            });
        });
    }) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent() -> KnowledgeAgent {
        KnowledgeAgent {
            id: "k1".into(),
            project: "ember".into(),
            source_session: "s1".into(),
            name: "Notes helper".into(),
            instructions: "Answer from the notes.".into(),
            harness: "codex".into(),
        }
    }

    /// FR-S19 (3): the sheet starts with a name from the conversation and cannot create without
    /// one or while a create is running.
    #[test]
    fn fr_s19_the_create_sheet_needs_a_name() {
        assert_eq!(default_agent_name("릴리스 노트"), "릴리스 노트 에이전트");
        assert_eq!(default_agent_name("  "), "새 에이전트");
        assert!(can_make(false, "x"));
        assert!(!can_make(false, "   "));
        assert!(!can_make(true, "x"));
    }

    /// FR-S19 (3): a made agent starts an 에이전트 session of its project and harness that names
    /// the agent, so the server gives it the conversation as reference.
    #[test]
    fn fr_s19_a_made_agent_starts_a_session_that_names_it() {
        let b = start_request(&agent(), "/work");
        assert_eq!((b.project.as_str(), b.agent.as_str(), b.cwd.as_str()), ("ember", "codex", "/work"));
        assert_eq!(b.chat_mode, ChatMode::Agent);
        assert_eq!(b.agent_profile.as_deref(), Some("k1"));
        assert_eq!(b.title.as_deref(), Some("Notes helper"));
    }

    /// FR-S19 (3), FR-L42: the strip has a working 에이전트 만들기 button (enabled, no 아직 없음
    /// mark), a create sheet with name and instructions, and the list of made agents with a start
    /// button each.
    #[test]
    fn fr_l42_the_strip_has_a_live_button_the_sheet_and_the_list() {
        let src = include_str!("knowledge.rs").split("#[cfg(test)]").next().unwrap();
        assert!(src.contains("AppButton(\"에이전트 만들기\", None, ButtonKind::Default, true, true, false, open_sheet);"));
        assert!(!src.contains("아직 없음"));
        assert!(src.contains("EmberSheet(\"에이전트 만들기\", open.get()"));
        assert!(src.contains("Label(\"이름\"") && src.contains("Label(\"지침\""));
        assert!(src.contains("services().make_agent(&sid, &n, &ins)"));
        assert!(src.contains("이 지식으로 만든 에이전트"));
        assert!(src.contains("AppButton(\"시작\""));
        assert_eq!(
            ko::KNOWLEDGE_STRIP,
            "지식 대화: 프로젝트의 지식으로 쌓이고, 프로젝트 검색이 RAG처럼 찾아 줍니다."
        );
    }
}
