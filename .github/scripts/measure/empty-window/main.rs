//! One compose-rust window of Ember's size that holds as much as `EMPTY_WINDOW_STAGE` says: what
//! the toolkit costs without Ember, and which kind of content the memory comes with (SPEC NFR-L1).
//! test-nfr-release.yml builds it against the compose-rust revision Ember pins, beside a copy of
//! Ember's `assets`. Each stage holds what the one before it holds:
//!
//! 0 nothing, 1 Ember's prose fonts registered and not drawn, 2 text in all of them, 3 icons,
//! 4 cards, buttons and fields in a list that scrolls.
#![windows_subsystem = "windows"]

use std::sync::OnceLock;

use compose_rust::runtime::*;
use compose_rust::schema::Window;
use compose_rust::ui::*;
use compose_rust::{AssetKind, DesignSystem, FontStack, Theme, asset};

macro_rules! fonts {
    ($($file:literal),*) => { [$(include_bytes!(concat!("../assets/fonts/", $file)) as &'static [u8]),*] };
}

macro_rules! icons {
    ($($name:literal),*) => { [$(include_str!(concat!("../assets/nav/", $name, ".svg"))),*] };
}

static INTER: [&[u8]; 3] = fonts!(
    "Inter-Regular.otf",
    "Inter-Medium.otf",
    "Inter-SemiBold.otf"
);
static PRETENDARD: [&[u8]; 3] = fonts!(
    "Pretendard-Regular.otf",
    "Pretendard-Medium.otf",
    "Pretendard-SemiBold.otf"
);
static ICONS: [&str; 24] = icons!(
    "home", "chat", "folder", "code", "git", "globe", "gear", "users", "user", "terminal", "clock",
    "chart", "cpu", "memory", "disk", "network", "plus", "close", "more", "refresh", "send",
    "shield", "sun", "moon"
);

fn stage() -> u32 {
    static STAGE: OnceLock<u32> = OnceLock::new();
    *STAGE.get_or_init(|| {
        std::env::var("EMPTY_WINDOW_STAGE").map_or(0, |stage| stage.parse().expect("a stage"))
    })
}

/// The icons in one colour, made once as Ember makes its own.
fn icons() -> &'static [Vec<u8>] {
    static TINTED: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    TINTED.get_or_init(|| {
        ICONS
            .iter()
            .map(|svg| svg.replace("currentColor", "#1c1b19").into_bytes())
            .collect()
    })
}

fn family(faces: &[&'static [u8]]) -> Vec<u32> {
    faces
        .iter()
        .map(|face| asset(AssetKind::Font, *face))
        .collect()
}

fn main() {
    let mut launch = compose_rust::LaunchBuilder::new().with_window(
        Window::new()
            .with_title("Empty window")
            .with_size(1440, 900),
    );
    if stage() >= 1 {
        let font = FontStack::new()
            .family(family(&INTER))
            .family(family(&PRETENDARD))
            .register();
        launch = launch.with_theme(Theme::unified(DesignSystem::Cupertino).with_default_font(font));
    }
    launch.launch(app);
}

#[Composable]
fn app() {
    Column!(modifier = Modifier.fill_max_size(), {
        if stage() >= 2 {
            for weight in [400_u16, 500, 600] {
                Text!(
                    "Sessions and projects 세션과 프로젝트 0123456789",
                    font_size = 15.0,
                    font_weight = weight
                );
            }
        }
        if stage() >= 3 {
            Row!({
                for icon in icons() {
                    Image!(
                        asset(AssetKind::Svg, icon),
                        modifier = Modifier.size(20.0, 20.0)
                    );
                }
            });
        }
        if stage() >= 4 {
            ScrollColumn!(modifier = Modifier.fill_max_width().weight(1.0), {
                for card in 0..8 {
                    Column!(
                        modifier = Modifier
                            .fill_max_width()
                            .background(Paint::Role(ColorRole::Surface))
                            .corner_radius(14.0)
                            .elevation(4.0)
                            .padding(16.0),
                        {
                            Text!(format!("카드 {card}"), font_size = 17.0, font_weight = 600);
                            Text!("최근에 쓴 세션과 컴퓨터의 상태", font_size = 13.0);
                            TextField!("", |_: String| {}, placeholder = "무엇을 할까요?");
                            Row!({
                                Button!("열기", || {});
                                Button!("더 보기", || {});
                            });
                        }
                    );
                }
            });
        }
    });
}
