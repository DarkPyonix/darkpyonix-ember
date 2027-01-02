//! The native app of a web screen (SPEC `FR-L41.5`, #1243), as the client sees it: what the page
//! would lose, why the server cannot build it, and waiting for the program the server builds.

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::Duration;

use hyper::body::Bytes;

use crate::app::installed_apps::{AppError, NATIVE_NEEDS_SERVER};
use crate::core::api::{Api, ApiError, CapturedPage, Lost, LostKind, NativeBuild, NativeContents, NativeReason, NativeStatus, NativeVerdict};

pub const CHECKING: &str = "페이지를 살펴보는 중입니다";
pub const BUILD: &str = "빌드하고 설치";
pub const BUILDING: &str = "Ember 서버가 앱을 빌드하는 중입니다. 처음에는 오래 걸립니다. 끝나면 설치됩니다.";
/// Above what a window captured (SPEC `FR-L41.1` (4)).
pub const CAPTURED: &str = "지금 창에 보이는 페이지를 담습니다. 입력란에 친 값과 비밀번호, 쿠키, 저장소는 담지 않습니다.";
/// For a page with scripts, where no window has drawn it.
pub const FROM_WINDOW: &str = "스크립트가 그린 내용까지 담으려면 이 페이지를 창으로 열고, 그 창에서 앱으로 설치하세요.";
const PAGE_GONE: &str = "담은 페이지가 Ember 서버에 없습니다. 창에서 다시 설치하세요.";
const RUNNING: &str = "이 앱은 이미 빌드하는 중입니다. 끝나면 앱 목록에 나타납니다.";
const CHANGED: &str = "빌드하는 동안 페이지가 바뀌었습니다. 다시 빌드하세요.";

/// How often a running build is asked about.
pub const POLL: Duration = Duration::from_secs(5);
/// How many times in a row the server may not answer before waiting ends. The build goes on there.
const MISSES: u32 = 12;
/// How many instances of a loss a line names.
const NAMED: usize = 3;

/// The report's first line.
pub fn verdict_line(verdict: NativeVerdict) -> &'static str {
    match verdict {
        NativeVerdict::Full => "페이지의 내용이 모두 앱에 들어갑니다.",
        NativeVerdict::Static => "페이지의 모양은 그대로 들어가고 스크립트는 동작하지 않습니다.",
        NativeVerdict::Partial => "페이지의 일부가 앱에 들어가지 않습니다.",
    }
}

/// How much of the page goes into the app.
pub fn contents_line(contents: &NativeContents) -> String {
    let shown = contents.text.chars().count();
    let cut = if shown < contents.chars { format!(" 아래는 앞의 {shown}자입니다.") } else { String::new() };
    format!("앱에 담기는 내용: 글자 {}자, 그림 {}개.{cut}", contents.chars, contents.images)
}

/// Whether the report says the page has scripts.
pub fn has_scripts(status: &NativeStatus) -> bool {
    status.report.items.iter().any(|l| l.kind == LostKind::ScriptLost)
}

/// One kind of loss with its count and first instances.
pub fn lost_line(lost: &Lost) -> String {
    let kind = match lost.kind {
        LostKind::DroppedElement => "요소",
        LostKind::DroppedAttribute => "속성",
        LostKind::UnsupportedCss => "스타일",
        LostKind::UnsupportedImage => "그림",
        LostKind::ScriptLost => "스크립트",
        LostKind::MissingUrl => "페이지 밖의 주소",
        LostKind::Unknown => "그 밖",
    };
    let named = lost.first.iter().take(NAMED).map(String::as_str).collect::<Vec<_>>().join(", ");
    let more = if lost.count > NAMED { " ..." } else { "" };
    format!("{kind} {}개: {named}{more}", lost.count)
}

/// Why the server cannot build the app, and what to do about it.
pub fn reason_line(reason: &NativeReason) -> String {
    match reason.code.as_str() {
        "other_system" => "네이티브 앱은 Ember 서버와 시스템, 프로세서가 같은 기기에만 설치할 수 있습니다.".into(),
        "no_rust" => "Ember 서버가 있는 컴퓨터에 Rust가 없습니다. rustup.rs의 안내대로 설치하면 빌드할 수 있습니다.".into(),
        "old_rust" => "Ember 서버가 있는 컴퓨터의 Rust가 오래됐습니다. 그 컴퓨터에서 rustup update를 실행하세요.".into(),
        "no_compiler" => {
            "Ember 서버가 있는 컴퓨터에 C 컴파일러가 없습니다. macOS에서는 xcode-select --install을 실행하고, Linux에서는 gcc나 clang을 설치하세요.".into()
        }
        _ => format!("Ember 서버가 앱을 빌드할 수 없습니다: {}", reason.error),
    }
}

fn refused(e: ApiError) -> AppError {
    let ApiError::Status { message, code: Some(code), .. } = &e else { return AppError::Server(e.to_string()) };
    match code.as_str() {
        "needs_server" => AppError::Native(NATIVE_NEEDS_SERVER.into()),
        "no_page" => AppError::Native(PAGE_GONE.into()),
        "busy" => AppError::Native("Ember 서버가 다른 앱을 빌드하고 있습니다. 끝난 뒤에 다시 시도하세요.".into()),
        "not_translatable" => AppError::Native(format!("이 페이지는 네이티브 앱으로 바꿀 수 없습니다: {message}")),
        "other_system" | "no_rust" | "old_rust" | "no_compiler" => {
            AppError::Native(reason_line(&NativeReason { code: code.clone(), error: message.clone() }))
        }
        _ => AppError::Server(e.to_string()),
    }
}

/// What the install shows before a build from the screen's file.
pub async fn check(screen: String) -> Result<NativeStatus, AppError> {
    crate::app::services::services().client.api().native_status(&screen, None).await.map_err(|e| {
        let drawn_by_script = matches!(&e, ApiError::Status { code: Some(c), .. } if c == "not_translatable");
        match refused(e) {
            AppError::Native(t) if drawn_by_script => AppError::Native(format!("{t}\n{FROM_WINDOW}")),
            e => e,
        }
    })
}

/// The same for the page a window captured, with the name the server knows it by.
pub async fn check_captured(api: &Api, screen: &str, page: &CapturedPage) -> Result<(NativeStatus, String), AppError> {
    let name = api.native_page(screen, page).await.map_err(refused)?;
    let status = api.native_status(screen, Some(&name)).await.map_err(refused)?;
    Ok((status, name))
}

/// The screens whose app this client is building, so a second click does not install it twice.
static NOW: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Held while this client builds and installs a screen's app.
#[derive(Debug)]
pub struct Building(String);

impl Building {
    pub fn of(screen: &str) -> Result<Building, AppError> {
        let fresh = NOW.lock().unwrap_or_else(|e| e.into_inner()).insert(screen.to_string());
        if fresh { Ok(Building(screen.to_string())) } else { Err(AppError::Native(RUNNING.into())) }
    }
}

impl Drop for Building {
    fn drop(&mut self) {
        NOW.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
    }
}

/// Has the server build the screen's app, from the captured `page` when there is one, asks every `poll` until it ends, and returns the program.
pub async fn program(api: &Api, screen: &str, page: Option<&str>, poll: Duration) -> Result<Bytes, AppError> {
    let mut build = api.native_build(screen, page).await.map_err(refused)?.build;
    let mut missed = 0;
    loop {
        match build {
            NativeBuild::Done => return api.native_app(screen, page).await.map_err(refused),
            NativeBuild::Failed { error } => return Err(AppError::Native(format!("앱을 빌드하지 못했습니다.\n{error}"))),
            NativeBuild::None => return Err(AppError::Native(CHANGED.into())),
            NativeBuild::Building => {}
        }
        tokio::time::sleep(poll).await;
        build = match api.native_status(screen, page).await {
            Ok(s) => {
                missed = 0;
                s.build
            }
            // The server answered, and it is not a build: the screen is gone, for example.
            Err(e) if e.status().is_some() || missed == MISSES => return Err(refused(e)),
            Err(_) => {
                missed += 1;
                NativeBuild::Building
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SPEC FR-L41.5 (5): each loss is one line with its count and its first three instances.
    #[test]
    fn fr_l41_5_the_report_names_what_is_lost() {
        let lost = |kind, first: &[&str], count| Lost { kind, count, first: first.iter().map(|s| s.to_string()).collect() };
        assert_eq!(lost_line(&lost(LostKind::ScriptLost, &["<script>"], 1)), "스크립트 1개: <script>");
        assert_eq!(lost_line(&lost(LostKind::DroppedElement, &["canvas", "video", "iframe", "x"], 7)), "요소 7개: canvas, video, iframe ...");
    }

    /// SPEC FR-L41.1 (5): the line counts everything and says when the words below it are cut.
    #[test]
    fn fr_l41_1_the_contents_line_says_when_it_is_cut() {
        let contents = |chars| NativeContents { title: "T".into(), text: "서울 42".into(), chars, images: 2 };
        assert_eq!(contents_line(&contents(5)), "앱에 담기는 내용: 글자 5자, 그림 2개.");
        assert_eq!(contents_line(&contents(9000)), "앱에 담기는 내용: 글자 9000자, 그림 2개. 아래는 앞의 5자입니다.");
    }

    /// SPEC FR-L41.5 (2): every reason of the server has its own sentence, and a newer one shows
    /// the server's words.
    #[test]
    fn fr_l41_5_every_reason_has_a_sentence() {
        let line = |code: &str| reason_line(&NativeReason { code: code.into(), error: "server words".into() });
        let known = ["other_system", "no_rust", "old_rust", "no_compiler"].map(line);
        assert!(known.iter().all(|l| !l.contains("server words")), "{known:?}");
        assert_eq!(known.iter().collect::<BTreeSet<_>>().len(), 4);
        assert!(line("new").contains("server words"));
    }

    #[test]
    fn fr_l41_5_one_install_of_a_screen_at_a_time() {
        let first = Building::of("one-at-a-time").unwrap();
        assert!(matches!(Building::of("one-at-a-time"), Err(AppError::Native(t)) if t == RUNNING));
        drop(first);
        assert!(Building::of("one-at-a-time").is_ok());
    }
}
