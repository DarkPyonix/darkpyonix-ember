//! 'VS Code 확장 가져오기' in the settings sheet's 에디터 서버 section (SPEC FR-L31.14b (3)
//! *Screen*, #1484): the extensions of the user's VS Code as the main server resolved them, the
//! computer they are read from, and the owner's actions (다시 읽기, 사용 확인, 제외 해제).
//! The pure parts (each row's pill and action, the read line, the demo list) are here and tested
//! without a server.

#![allow(non_snake_case)]

use crate::core::api::{VscodeEntry, VscodeExcluded, VscodeExtensions, VscodeSource};

use super::components::PillTone;

// ---- text ----------------------------------------------------------------------------------

pub const TITLE: &str = "VS Code 확장 가져오기";
pub const HINT: &str = "고른 컴퓨터의 VS Code에 설치된 확장 목록(아이디와 버전만)을 읽어, 쓸 수 있는 것을 미리 설치할 확장에 더합니다. 여기서 버튼을 누르면 위 설정을 서버에서 다시 불러오므로, 저장하지 않은 변경은 사라집니다.";
pub const SOURCE_LABEL: &str = "읽어 올 컴퓨터";
pub const REFRESH: &str = "다시 읽기";
pub const CONFIRM: &str = "사용 확인";
pub const UNEXCLUDE: &str = "제외 해제";
pub const EMPTY: &str = "읽어 온 확장이 없습니다.";
pub const NEVER_READ: &str = "아직 읽지 않았습니다";
pub const EXCLUDED_TITLE: &str = "제외한 확장";
pub const OPEN_VSX: &str = "Open VSX";
pub const GITHUB: &str = "GitHub 릴리스";
pub const VSCODE_ONLY: &str = "VS Code 전용";

/// What the owner can do on a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowAction {
    Confirm(String),
    Unexclude(String),
}

/// One row: the id and versions, a pill, and the owner's action if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    pub detail: String,
    pub pill: String,
    pub tone: PillTone,
    pub action: Option<RowAction>,
}

/// The row of a resolved entry. A GitHub release waits for the owner's 사용 확인; once
/// confirmed it shows the repository and the pinned version.
pub fn entry_row(e: &VscodeEntry) -> Row {
    let pinned = e.version.as_deref().filter(|v| *v != e.installed);
    let mut detail = format!("VS Code {}", e.installed);
    if let Some(v) = pinned {
        detail.push_str(&format!(" · 설치 {v}"));
    }
    let (pill, tone, action) = match e.source {
        VscodeSource::OpenVsx => (OPEN_VSX.to_string(), PillTone::Green, None),
        VscodeSource::Github => {
            if let Some(repo) = &e.repo {
                detail.push_str(&format!(" · {repo}"));
            }
            if e.confirmed_by.is_some() {
                (GITHUB.to_string(), PillTone::Green, None)
            } else {
                (format!("{GITHUB} · 확인 필요"), PillTone::Orange, Some(RowAction::Confirm(e.id.clone())))
            }
        }
        VscodeSource::Alternative => {
            (format!("대체: {}", e.alternative.as_deref().unwrap_or("?")), PillTone::Sky, None)
        }
        VscodeSource::VscodeOnly => (VSCODE_ONLY.to_string(), PillTone::Grey, None),
    };
    Row { id: e.id.clone(), detail, pill, tone, action }
}

/// The row of an excluded extension, with 제외 해제.
pub fn excluded_row(x: &VscodeExcluded) -> Row {
    Row {
        id: x.id.clone(),
        detail: format!("{}님이 {}에 뺐습니다", x.removed_by, crate::app::demo::day_string(x.removed_at)),
        pill: "제외".into(),
        tone: PillTone::Grey,
        action: Some(RowAction::Unexclude(x.id.clone())),
    }
}

/// "마지막으로 읽음: <day>", the read error, or [`NEVER_READ`].
pub fn read_line(st: &VscodeExtensions) -> String {
    match (&st.read_error, st.read_at) {
        (Some(err), _) => format!("읽지 못했습니다: {err}"),
        (None, Some(at)) => format!("마지막으로 읽음: {}", crate::app::demo::day_string(at)),
        (None, None) => NEVER_READ.into(),
    }
}

/// Rows without the owner's actions, for someone who cannot edit.
pub fn without_actions(rows: Vec<Row>) -> Vec<Row> {
    rows.into_iter().map(|r| Row { action: None, ..r }).collect()
}

/// The demo's list: one of each kind and one excluded extension.
pub fn demo_state() -> VscodeExtensions {
    let entry = |id: &str, installed: &str, source, version: Option<&str>| VscodeEntry {
        id: id.into(),
        installed: installed.into(),
        source,
        version: version.map(String::from),
        repo: None,
        alternative: None,
        confirmed_by: None,
        confirmed_at: None,
    };
    let mut gh = entry("acme.release-only", "2.0.0", VscodeSource::Github, Some("2.1.0"));
    gh.repo = Some("acme/release-only".into());
    let mut alt = entry("ms-python.vscode-pylance", "2025.1.1", VscodeSource::Alternative, None);
    alt.alternative = Some("detachhead.basedpyright".into());
    VscodeExtensions {
        source_computer: "local".into(),
        read_at: Some(crate::app::demo::now_ms()),
        read_error: None,
        entries: vec![
            entry("rust-lang.rust-analyzer", "0.3.2400", VscodeSource::OpenVsx, Some("0.3.2500")),
            gh,
            alt,
            entry("ms-vscode.cpptools", "1.22.0", VscodeSource::VscodeOnly, None),
        ],
        excluded: vec![VscodeExcluded { id: "eamodio.gitlens".into(), removed_by: "owner".into(), removed_at: crate::app::demo::now_ms() }],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<Row> {
        demo_state().entries.iter().map(entry_row).collect()
    }

    #[test]
    fn fr_l31_14b_each_source_has_its_pill() {
        let r = rows();
        assert_eq!((r[0].pill.as_str(), r[0].tone), (OPEN_VSX, PillTone::Green));
        assert!(r[0].detail.contains("설치 0.3.2500"), "{}", r[0].detail);
        assert_eq!(r[1].tone, PillTone::Orange);
        assert!(r[1].pill.starts_with(GITHUB) && r[1].detail.contains("acme/release-only"));
        assert_eq!(r[2].pill, "대체: detachhead.basedpyright");
        assert_eq!((r[3].pill.as_str(), r[3].tone), (VSCODE_ONLY, PillTone::Grey));
    }

    #[test]
    fn fr_l31_14b_only_an_unconfirmed_github_release_asks_for_confirmation() {
        let r = rows();
        let actions: Vec<_> = r.iter().filter_map(|r| r.action.clone()).collect();
        assert_eq!(actions, vec![RowAction::Confirm("acme.release-only".into())]);
        let mut st = demo_state();
        st.entries[1].confirmed_by = Some("owner".into());
        let confirmed = entry_row(&st.entries[1]);
        assert_eq!((confirmed.pill.as_str(), confirmed.action), (GITHUB, None));
    }

    #[test]
    fn fr_l31_14b_an_excluded_extension_offers_unexclude() {
        let x = excluded_row(&demo_state().excluded[0]);
        assert_eq!(x.action, Some(RowAction::Unexclude("eamodio.gitlens".into())));
        assert!(x.detail.starts_with("owner님이"), "{}", x.detail);
    }

    #[test]
    fn fr_l31_14b_someone_who_cannot_edit_sees_no_buttons() {
        assert!(without_actions(rows()).iter().all(|r| r.action.is_none()));
    }

    #[test]
    fn fr_l31_14b_the_read_line_shows_the_error_first() {
        let mut st = demo_state();
        assert!(read_line(&st).starts_with("마지막으로 읽음: "));
        st.read_error = Some("laptop is unreachable".into());
        assert_eq!(read_line(&st), "읽지 못했습니다: laptop is unreachable");
        assert_eq!(read_line(&VscodeExtensions::default()), NEVER_READ);
    }
}

// ---- the composable -------------------------------------------------------------------------

use compose_rust::runtime::{launched_effect, mutable_state_of, remember, MutableState};
use compose_rust::ui::Modifier;
use compose_rust::{Alignment, TypeRole};

use super::components::{AppButton, ButtonKind, Choice, ChoiceButton, ChoiceRow, Label, Pill, Txt};
use super::theme::*;
use crate::app::services::run_shared;
use crate::core::api::{editor_error_text, ApiResult};

fn is_demo() -> bool {
    super::editor_settings::is_demo()
}

/// The computers to read from: (id, name); the demo has this server only.
fn load_computers(list: MutableState<Vec<(String, String)>>) {
    if is_demo() {
        list.set(vec![("local".into(), "이 서버".into())]);
        return;
    }
    run_shared(async move { crate::app::services::services().client.api().computers(false).await }, move |r| {
        if let Ok(cs) = r {
            list.set(cs.into_iter().map(|c| (c.id, c.name)).collect());
        }
    });
}

fn load(state: MutableState<Option<VscodeExtensions>>, error: MutableState<Option<String>>) {
    if is_demo() {
        state.set(Some(demo_state()));
        return;
    }
    run_shared(async move { crate::app::services::services().client.api().vscode_extensions().await }, move |r| match r {
        Ok(v) => state.set(Some(v)),
        Err(e) => error.set(Some(editor_error_text(&e))),
    });
}

/// Runs one owner action; the answer replaces the list and `changed` runs (the server record's
/// extensions may have changed with it).
fn act<F>(state: MutableState<Option<VscodeExtensions>>, error: MutableState<Option<String>>, changed: impl Fn() + Send + 'static, call: F)
where
    F: std::future::Future<Output = ApiResult<VscodeExtensions>> + Send + 'static,
{
    error.set(None);
    run_shared(call, move |r| match r {
        Ok(v) => {
            state.set(Some(v));
            changed();
        }
        Err(e) => error.set(Some(editor_error_text(&e))),
    });
}

/// The subsection. `owner` decides whether the buttons show; `changed` reloads the section's
/// record after an action.
pub fn VscodeImport(owner: bool, changed: impl Fn() + Clone + Send + 'static) {
    let p = ember_theme().palette;
    let state = remember(|| mutable_state_of(None::<VscodeExtensions>));
    let computers = remember(|| mutable_state_of(Vec::<(String, String)>::new()));
    let error = remember(|| mutable_state_of(None::<String>));
    launched_effect(("vscode-import",), move || async move {
        load(state, error);
        load_computers(computers);
    });

    Label(TITLE, Fs::Xs, Weight::Medium, Some(paint(p.text_2)), Some(1));
    Label(HINT, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(3));
    let Some(st) = state.get() else {
        if let Some(t) = error.get() {
            Label(&t, Fs::Xs, Weight::Regular, Some(paint(p.red.strong)), Some(3));
        }
        return;
    };
    let demo = is_demo();

    Label(SOURCE_LABEL, Fs::Xs, Weight::Medium, Some(paint(p.text_2)), Some(1));
    ChoiceRow(|| {
        for (id, name) in computers.get() {
            let on = st.source_computer == id;
            let changed = changed.clone();
            ChoiceButton(&name, Choice::Radio, on, true, owner && !on, move || {
                if demo {
                    return;
                }
                let id = id.clone();
                act(state, error, changed.clone(), async move {
                    crate::app::services::services().client.api().set_vscode_source(&id).await
                });
            });
        }
    });
    { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
            let tone = if st.read_error.is_some() { p.red.strong } else { p.muted };
            Label(&read_line(&st), Fs::Xs, Weight::Regular, Some(paint(tone)), Some(2));
        }) };
        if owner {
            let changed = changed.clone();
            AppButton(REFRESH, None, ButtonKind::Default, true, !demo, false, move || {
                act(state, error, changed.clone(), async move {
                    crate::app::services::services().client.api().refresh_vscode_extensions().await
                });
            });
        }
    }) };

    let mut rows: Vec<Row> = st.entries.iter().map(entry_row).collect();
    let mut excluded: Vec<Row> = st.excluded.iter().map(excluded_row).collect();
    if !owner {
        rows = without_actions(rows);
        excluded = without_actions(excluded);
    }
    if rows.is_empty() {
        Label(EMPTY, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
    }
    for r in rows {
        RowView(r, state, error, changed.clone(), demo);
    }
    if !excluded.is_empty() {
        Label(EXCLUDED_TITLE, Fs::Xs, Weight::Medium, Some(paint(p.text_2)), Some(1));
        for r in excluded {
            RowView(r, state, error, changed.clone(), demo);
        }
    }
    if let Some(t) = error.get() {
        Label(&t, Fs::Xs, Weight::Regular, Some(paint(p.red.strong)), Some(4));
    }
}

fn RowView(
    r: Row,
    state: MutableState<Option<VscodeExtensions>>,
    error: MutableState<Option<String>>,
    changed: impl Fn() + Clone + Send + 'static,
    demo: bool,
) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
            Txt(&r.id, TypeRole::Mono, Some(paint(p.text)), Some(1), None, None, None);
            Label(&r.detail, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
        }) };
        Pill(&r.pill, r.tone, true);
        match r.action.clone() {
            Some(RowAction::Confirm(id)) => {
                AppButton(CONFIRM, None, ButtonKind::Default, true, !demo, false, move || {
                    let id = id.clone();
                    act(state, error, changed.clone(), async move {
                        crate::app::services::services().client.api().confirm_vscode_extension(&id).await
                    });
                });
            }
            Some(RowAction::Unexclude(id)) => {
                AppButton(UNEXCLUDE, None, ButtonKind::Default, true, !demo, false, move || {
                    let id = id.clone();
                    act(state, error, changed.clone(), async move {
                        crate::app::services::services().client.api().unexclude_vscode_extension(&id).await
                    });
                });
            }
            None => {}
        }
    }) };
}
