//! compose-rust version of `ui::search` (#220 phase 3): search across sessions (FR-L9, FR-S4).
//!
//! The main server's full-text index finds messages in every session, including ones this
//! client never opened (`GET /search`); each hit shows the text around the match and opens its
//! session. Sessions whose title, project, agent, account or folder match are listed after the
//! message hits, from the client's own state.

#![allow(non_snake_case)]

use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use compose_rust::runtime::{mutable_state_of, remember};
use compose_rust::ui as cu;
use compose_rust::ui::Modifier;
use compose_rust::{Alignment, ColorRole, IconRole, Paint, SpaceRole, TextOverflow, TypeRole};

use crate::core::wire::SearchHit;

use super::components::{AppButton, ButtonKind, Label, SearchField, Txt};
use super::theme::*;
use super::launcher::{ConnectionBanner, SessionRowView};
use crate::app::model::{self, SearchResult};
use crate::app::services::{run_shared, services};
use crate::app::ui::coexist::shared_ui;

/// Typing pause before the server is asked.
const DEBOUNCE: Duration = Duration::from_millis(250);
/// Message hits asked for per query.
const HIT_LIMIT: usize = 100;

/// The line above the results.
pub fn search_note(query: &str, count: usize, searching: bool) -> String {
    if query.trim().is_empty() {
        "모든 대화의 메시지와 제목, 프로젝트, 에이전트, 계정, 폴더를 검색합니다.".to_string()
    } else if count == 0 && searching {
        "검색 중\u{2026}".to_string()
    } else if count == 0 {
        "일치하는 항목이 없습니다.".to_string()
    } else {
        format!("결과 {count}건")
    }
}

/// A stable list key: one per message hit, one per session.
pub fn result_key(r: &SearchResult) -> String {
    match r.seq {
        Some(seq) => format!("{}#{seq}", r.row.id),
        None => r.row.id.clone(),
    }
}

/// Whether a newer keystroke has replaced the query this answer is for.
pub fn superseded(current: u64, mine: u64) -> bool {
    current != mine
}

fn muted() -> Option<Paint> {
    Some(Paint::Role(ColorRole::OnSurfaceVariant))
}

pub fn SearchScreen() {
    let ui = shared_ui().clone();
    let query = remember(|| mutable_state_of(std::env::var("EMBER_CR_QUERY").unwrap_or_default()));
    // The hits for `hits_for`; stale answers (an older query) are dropped.
    let hits = remember(|| mutable_state_of(Vec::<SearchHit>::new()));
    let hits_for = remember(|| mutable_state_of(String::new()));
    let error = remember(|| mutable_state_of(None::<String>));
    let generation = remember(|| Arc::new(AtomicU64::new(0)));
    // The demo says once that search is unavailable, not on every keystroke (#202).
    let told = remember(|| mutable_state_of(false));

    let on_change = {
        let (query, hits, hits_for, error, told, generation) =
            (query.clone(), hits.clone(), hits_for.clone(), error.clone(), told.clone(), generation.clone());
        move |v: String| {
            query.set(v.clone());
            let my_gen = generation.fetch_add(1, Ordering::SeqCst) + 1;
            let current = generation.clone();
            let q = v.trim().to_string();
            if !q.is_empty() && services().demo.is_some() {
                if !told.get_untracked() {
                    told.set(true);
                    services().demo_blocked();
                }
                return;
            }
            if q.is_empty() {
                hits.set(Vec::new());
                hits_for.set(String::new());
                error.set(None);
                return;
            }
            let (query, hits, hits_for, error) = (query.clone(), hits.clone(), hits_for.clone(), error.clone());
            run_shared(
                async move {
                    tokio::time::sleep(DEBOUNCE).await;
                    if superseded(current.load(Ordering::SeqCst), my_gen) {
                        return None; // superseded while waiting
                    }
                    Some((q.clone(), services().client.search(&q, Some(HIT_LIMIT)).await))
                },
                move |r| {
                    let Some((q, r)) = r else { return };
                    if q != query.get_untracked().trim() {
                        return;
                    }
                    match r {
                        Ok(list) => {
                            hits.set(list);
                            error.set(None);
                        }
                        Err(e) => {
                            hits.set(Vec::new());
                            error.set(Some(e.to_string()));
                        }
                    }
                    hits_for.set(q);
                },
            );
        }
    };

    let q = query.get();
    let error_text = error.get();
    let searching = !q.trim().is_empty() && hits_for.get() != q.trim();
    let hit_list = hits.get();
    let results: Vec<SearchResult> = ui.with_rows(|s, cx| model::search_results(s, &q, &hit_list, cx));
    let count = results.len();
    let results = Rc::new(results);
    let keys = results.clone();

    { use ::compose_rust::ui::Column; Column!(space_role = SpaceRole::Md, modifier = Modifier::new().fill_max_width().fill_max_height().padding_role(SpaceRole::Md), {
            ConnectionBanner();
            { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                    let back_ui = ui.clone();
                    AppButton(
                        "프로젝트",
                        Some(IconRole::Back),
                        ButtonKind::Default,
                        true,
                        true,
                        false,
                        move || back_ui.go(crate::app::ui::Route::Projects),
                    );
                    Label("전체 검색", Fs::Lg, Weight::Semibold, None, Some(1));
                }) };
            // `.searchbox` (FR-L10.1, #878): the pill with the magnifier and the 16 px inset.
            SearchField("세션 검색", H_BTN, on_change);
            if let Some(e) = &error_text {
                Txt(
                    &format!("메시지 검색에 실패했습니다: {e}. 제목 일치만 보여줍니다."),
                    TypeRole::Caption,
                    Some(Paint::Role(ColorRole::Error)),
                    None,
                    None,
                    None,
                    None,
                );
            }
            let note = search_note(&q, count, searching);
            Label(&note, Fs::Sm, Weight::Regular, Some(paint(ember_theme().palette.muted)), None);
            { use ::compose_rust::ui::LazyColumn; LazyColumn!(modifier = Modifier::new().fill_max_width().weight(1.0), content = |scope| {
                    scope.items_keyed(
                        count,
                        move |i| result_key(&keys[i]),
                        move |i| {
                            let r = &results[i];
                            let snippet = r.snippet.clone().unwrap_or_default();
                            { use ::compose_rust::ui::Column; Column!(space_role = SpaceRole::Xs, modifier = Modifier::new().fill_max_width(), {
                                Txt(&r.row.project, TypeRole::Caption, muted(), None, None, None, None);
                                SessionRowView(&r.row);
                                if !snippet.is_empty() {
                                    Txt(&snippet, TypeRole::Body, None, Some(3), Some(TextOverflow::Ellipsis), None, None);
                                }
                            }) };
                        },
                    );
                }) };
        }) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use compose_rust::protocol::{decode_batch, Mutation, PropertyValue};
    use compose_rust::{Host, Recomposer};

    fn row(id: &str) -> crate::app::model::SessionRow {
        crate::app::model::SessionRow {
            id: id.into(),
            project: "p".into(),
            title: "t".into(),
            agent: "a".into(),
            model: None,
            account: None,
            cwd: String::new(),
            updated_at: 0,
            preview: None,
            status: crate::core::LauncherStatus::Running,
            pinned: false,
            archived: false,
            chat_mode: crate::core::wire::ChatMode::Agent,
        }
    }

    #[test]
    fn fr_l9_search_note_says_what_the_list_is_doing() {
        assert!(search_note("", 0, false).starts_with("모든 대화"));
        assert_eq!(search_note("  ", 3, false).chars().next(), Some('모'));
        assert_eq!(search_note("a", 0, true), "검색 중\u{2026}");
        assert_eq!(search_note("a", 0, false), "일치하는 항목이 없습니다.");
        assert_eq!(search_note("a", 1, false), "결과 1건");
        assert_eq!(search_note("a", 2, false), "결과 2건");
    }

    #[test]
    fn fr_s4_message_hits_and_session_matches_get_distinct_keys() {
        let hit = SearchResult { row: row("s1"), seq: Some(7), snippet: None };
        let session = SearchResult { row: row("s1"), seq: None, snippet: None };
        assert_eq!(result_key(&hit), "s1#7");
        assert_eq!(result_key(&session), "s1");
    }

    #[test]
    fn fr_l9_an_answer_for_an_older_keystroke_is_superseded() {
        assert!(superseded(3, 2));
        assert!(!superseded(3, 3));
    }

    #[test]
    fn fr_l10_1_search_screen_uses_the_search_pill() {
        let src = include_str!("search.rs");
        let production = &src[..src.find("#[cfg(test)]").unwrap()];
        assert!(production.contains("SearchField(\"세션 검색\", H_BTN, on_change);"));
        assert!(!production.contains("EmberField("), "no plain field on the search screen");
    }

    #[test]
    fn fr_l9_search_screen_shows_the_field_and_the_hint() {
        let _guard = crate::app::services::test_guard();
        let mut host = Host::new(|| Box::new(Recomposer::new(SearchScreen)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let has = |want: &str| {
            batch.iter().any(|m| {
                matches!(m, Mutation::SetProp { value: PropertyValue::String(t), .. } if t.starts_with(want))
            })
        };
        assert!(has("세션 검색"));
        assert!(has("모든 대화"));
        assert!(has("프로젝트"));
    }
}
