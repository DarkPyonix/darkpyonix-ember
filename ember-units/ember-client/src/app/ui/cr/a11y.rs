//! Accessible names of the icon-only controls of the rail, the channel header and the project
//! boxes (FR-L28, FR-L10, #501). The names are Korean and match the mockup's titles.
//!
//! compose-rust v0.0.7 names an icon-only `on_click` container with `Modifier::label`
//! (compose-rust#460, #429): `components::NamedClickable` passes these constants to it. The
//! toolkit keeps every distinct label for the life of the program, so only this fixed set goes
//! through `label`; a name built from data (a routine name) takes a `Button`'s
//! `accessible_name`, which is owned.

pub const THEME: &str = "테마 전환";
pub const SEARCH: &str = "검색";
pub const SETTINGS: &str = "설정";
pub const PLATFORM: &str = "플랫폼 미리보기 전환";
pub const DEMO_RESET: &str = "데모 초기화";
pub const SIDEBAR_TOGGLE: &str = "사이드바 접기/펼치기";
/// The app bar's DarkPyonix mark and the 오늘의 팀 pill (FR-L39, #1179; mockup `aria-label`).
pub const DASH_OPEN: &str = crate::app::ui::dash_pull::OPEN_NAME;
/// The Home dashboard's close button and the pill at its foot (FR-L39, #1179).
pub const DASH_CLOSE: &str = crate::app::ui::dash_pull::CLOSE_NAME;
pub const MENU: &str = "메뉴";
pub const NEW_CHANNEL: &str = "새 채널";
pub const MEMBERS: &str = "멤버";
pub const MORE: &str = "더 보기";
pub const ATTACH: &str = "첨부";
pub const EMOJI: &str = "이모지";
pub const VERSION_CONTROL: &str = "버전 관리";
pub const PROJECT_SETTINGS: &str = "프로젝트 설정";
pub const OPEN_SESSION: &str = "세션 열기";
pub const CLOSE: &str = "닫기";
pub const SEND: &str = "보내기";
pub const SHARE: &str = "공유 시트 열기";
pub const OTHER_IDE: &str = "다른 IDE 선택";
pub const SESSION_MENU: &str = "세션 메뉴";
pub const OPEN_SCREEN: &str = "화면 열기";
/// The back button of a phone detail view (`.icon-btn.sm.backbtn`, #885).
pub const BACK: &str = "뒤로";
/// The three buttons of the session view switcher (`.seg.viewseg`). The phone drops their
/// visible text, so these are their only names there.
pub const VIEW_MULTI: &str = "멀티";
pub const VIEW_SINGLE: &str = "싱글";
/// The pane header button that opens its session in the single view (FR-L18.7).
pub const PANE_ENLARGE: &str = "싱글 뷰로 크게";
pub const VIEW_STATUS: &str = "상태";
/// The scroll arrows of the project screen's computer strip (FR-L26, #671).
pub const SCROLL_LEFT: &str = "왼쪽으로 스크롤";
pub const SCROLL_RIGHT: &str = "오른쪽으로 스크롤";
/// The project list's search button at 900 dp and below: it opens the 팀원 검색 row (FR-L26).
pub const OPEN_MEMBER_SEARCH: &str = "팀원 검색 열기";

/// The names of the option popovers, the mockup's `aria-label`s where it has one (FR-L10.4,
/// #888). `components::PopoverMenu` gives the box this name.
pub const MODE_PICKER: &str = "권한 모드 선택";
pub const IDE_PICKER: &str = "IDE 고르기";
pub const WEB_MENU: &str = "웹 페이지 열기";
pub const PROJECT_PICKER: &str = "프로젝트 선택";
pub const COMPUTER_PICKER: &str = "컴퓨터 선택";
pub const MODEL_PICKER: &str = "하네스와 모델 선택";
/// The model picker's list of models (mockup `#mplist`, `role="listbox" aria-label="모델"`).
pub const MODEL_LIST: &str = "모델";
pub const ACCOUNT_PICKER: &str = "계정 선택";
/// The 버전 관리 branch popover (mockup `aria-label="브랜치 전환"`).
pub const BRANCH_PICKER: &str = "브랜치 전환";
/// The 버전 관리 저장소 menu (mockup `aria-label="프로젝트 저장소"`).
pub const REPO_PICKER: &str = "프로젝트 저장소";
/// The 새 브랜치 기준 menu.
pub const BASE_PICKER: &str = "기준 브랜치 선택";

/// The reviewed Korean names of the icon-only controls outside the nav menus (those take
/// `NavMenu::label`).
pub fn rail_labels() -> [&'static str; 26] {
    [
        THEME, SEARCH, SETTINGS, PLATFORM, DEMO_RESET, SIDEBAR_TOGGLE, MENU, NEW_CHANNEL, MEMBERS,
        MORE, ATTACH, EMOJI, VERSION_CONTROL, PROJECT_SETTINGS, OPEN_SESSION, CLOSE, SEND, SHARE,
        OTHER_IDE, SESSION_MENU, OPEN_SCREEN, BACK, SCROLL_LEFT, SCROLL_RIGHT, DASH_OPEN, DASH_CLOSE,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_l28_icon_only_labels_are_korean_non_empty_and_unique() {
        let labels = rail_labels();
        for l in labels {
            assert!(!l.is_empty());
            assert!(l.chars().any(|c| ('\u{AC00}'..='\u{D7A3}').contains(&c)), "{l} is not Korean");
        }
        let mut sorted = labels.to_vec();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), labels.len(), "labels repeat: {labels:?}");
    }

    #[test]
    fn fr_l28_project_box_icons_are_not_the_english_toolkit_roles() {
        let source = include_str!("project.rs");
        let prod = source.split("#[cfg(test)]").next().unwrap();
        for role in ["IconRole::History, true", "IconRole::Settings, true", "icon(IconRole::Forward)"] {
            assert!(!prod.contains(role), "project box still uses the toolkit glyph {role}");
        }
    }
}
