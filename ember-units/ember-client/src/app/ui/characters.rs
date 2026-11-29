//! Team character styles (FR-L22, FR-L24; `docs/DESIGN.md` section 7, INTENT D29).
//!
//! A member is drawn as a small character in one of six styles chosen per project. The drawing is
//! an SVG string generated from (style, name, harness, state, leader, scheme) and registered as an
//! SVG image once per distinct string (`register_owned` compares content, so the cache key is the
//! string itself). Everything here except [`Character`] and [`StylePicker`] is a pure function,
//! tested without a renderer. The port follows the mockup's `chars.js`.
//!
//! The drawing shows a state as a pose (eyes, mouth and a small mark). Motion is the component's:
//! `ui::cr::characters` moves a running or waiting character with the toolkit's graphics layer
//! (`char_anim_for`) and keeps it still under reduced motion.
//!
//! TODO(server): the project's style is kept per device in prefs until the server stores it.

use std::fmt::Write as _;

use crate::core::LauncherStatus;
use serde::{Deserialize, Serialize};

use crate::app::ui::project::is_default_project;

// ---------------------------------------------------------------------------------------------
// Vocabulary
// ---------------------------------------------------------------------------------------------

/// The six team character styles. Names are [provisional] (D29).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CharStyle {
    #[default]
    Mongle,
    Malang,
    Crew,
    Pocket,
    Cream,
    Keyring,
}

impl CharStyle {
    pub const ALL: [CharStyle; 6] = [
        CharStyle::Mongle,
        CharStyle::Malang,
        CharStyle::Crew,
        CharStyle::Pocket,
        CharStyle::Cream,
        CharStyle::Keyring,
    ];

    /// The id the server stores as `character_style` (FR-L26).
    pub fn id(self) -> &'static str {
        match self {
            CharStyle::Mongle => "mongle",
            CharStyle::Malang => "malang",
            CharStyle::Crew => "crew",
            CharStyle::Pocket => "pocket",
            CharStyle::Cream => "cream",
            CharStyle::Keyring => "keyring",
        }
    }

    /// The style of a server id; `None` for an id this client does not know.
    pub fn from_id(id: &str) -> Option<CharStyle> {
        CharStyle::ALL.into_iter().find(|s| s.id() == id)
    }

    pub fn label(self) -> &'static str {
        match self {
            CharStyle::Mongle => "몽글",
            CharStyle::Malang => "말랑",
            CharStyle::Crew => "크루",
            CharStyle::Pocket => "포켓",
            CharStyle::Cream => "크림",
            CharStyle::Keyring => "키링",
        }
    }

    pub fn blurb(self) -> &'static str {
        match self {
            // The mockup's copy (`chars.js` `STYLES[].desc`), FR-L26.1.
            CharStyle::Mongle => "눈, 입, 볼이 있는 기본 캐릭터입니다. 이름에 따라 몸 모양과 색이 조금씩 달라집니다.",
            CharStyle::Malang => "이름으로 정해지는 말랑한 블롭입니다. 얼굴은 눈만 있고 상태는 몸의 움직임으로 보입니다.",
            CharStyle::Crew => "짧은 팔다리가 달린 둥근 사각 몸에 역할 소품(왕관, 넥타이, 헤드폰, 모자)을 답니다.",
            CharStyle::Pocket => "삼각형, 구름, 토끼, 물방울 같은 단순한 몸에 소품 하나를 단 마스코트입니다. 둥둥 떠 있습니다.",
            CharStyle::Cream => "크림색 둥근 몸에 하네스 색 옷을 입습니다. 점 눈과 작은 입만 있습니다.",
            CharStyle::Keyring => "고리에 매달려 흔들리는 작은 참입니다. 좁은 자리에 맞습니다.",
        }
    }
}

/// What a character is doing; sets the pose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CharState {
    Run,
    Wait,
    Fail,
    Done,
    #[default]
    Idle,
}

impl CharState {
    pub const ALL: [CharState; 5] = [
        CharState::Run,
        CharState::Wait,
        CharState::Fail,
        CharState::Done,
        CharState::Idle,
    ];

    pub fn from_status(s: LauncherStatus) -> CharState {
        match s {
            LauncherStatus::Running => CharState::Run,
            LauncherStatus::WaitingForApproval => CharState::Wait,
            LauncherStatus::Failed => CharState::Fail,
            LauncherStatus::Finished | LauncherStatus::FinishedUnread => CharState::Done,
            LauncherStatus::Idle | LauncherStatus::Unknown => CharState::Idle,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            CharState::Run => "run",
            CharState::Wait => "wait",
            CharState::Fail => "fail",
            CharState::Done => "done",
            CharState::Idle => "idle",
        }
    }

    pub fn from_id(id: &str) -> Option<CharState> {
        CharState::ALL.into_iter().find(|s| s.id() == id)
    }
}

/// The harness colour family (DESIGN section 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Claude,
    Codex,
    Gemini,
}

pub fn family_of(agent: &str) -> Family {
    let a = agent.to_lowercase();
    if a.contains("codex") || a.contains("gpt") || a.contains("openai") {
        Family::Codex
    } else if a.contains("gemini") || a.contains("agy") || a.contains("antigravity") {
        Family::Gemini
    } else {
        Family::Claude
    }
}

fn family_key(f: Family) -> &'static str {
    match f {
        Family::Claude => "claude",
        Family::Codex => "codex",
        Family::Gemini => "gemini",
    }
}

/// Hue range in degrees: Claude orange, Codex blue, Gemini sky.
pub fn hue_range(f: Family) -> (f32, f32) {
    match f {
        Family::Claude => (20.0, 34.0),
        Family::Codex => (218.0, 238.0),
        Family::Gemini => (196.0, 212.0),
    }
}

/// Saturation and lightness bands (percent); Codex is deeper and Gemini paler so they stay apart.
fn sat_range(f: Family) -> (f32, f32) {
    match f {
        Family::Claude => (48.0, 62.0),
        Family::Codex => (30.0, 42.0),
        Family::Gemini => (40.0, 54.0),
    }
}

fn light_range(f: Family) -> (f32, f32) {
    match f {
        Family::Claude => (60.0, 72.0),
        Family::Codex => (54.0, 66.0),
        Family::Gemini => (72.0, 82.0),
    }
}

/// Everything the drawing depends on.
#[derive(Debug, Clone, PartialEq)]
pub struct CharSpec {
    pub style: CharStyle,
    /// The seed: the member's name.
    pub name: String,
    pub agent: String,
    pub state: CharState,
    pub lead: bool,
    /// The member's role name (크루 props).
    pub role: Option<String>,
    pub dark: bool,
    /// A fixed silhouette (index into [`SILHOUETTES`]); `None` lets the name choose (FR-L22).
    pub pin: Option<usize>,
}

/// The leader badge rule (FR-L24): a leader outside 기본 프로젝트 only.
pub fn crown_shown(project_id: &str, leader: bool) -> bool {
    leader && !is_default_project(project_id)
}

/// The crown group's marker in the SVG.
pub const CROWN_ID: &str = "id=\"crown\"";

// ---------------------------------------------------------------------------------------------
// Seed
// ---------------------------------------------------------------------------------------------

/// FNV-1a over the UTF-16 code units, as the mockup's `hash` (`chars.js`, `charCodeAt`): a
/// Korean name then seeds the same drawing as in the mockup (review row CR2). ASCII names hash
/// as they did over UTF-8 bytes.
pub fn seed_hash(s: &str) -> u32 {
    let mut h: u32 = 2166136261;
    for b in s.encode_utf16() {
        h ^= u32::from(b);
        h = h.wrapping_mul(16777619);
    }
    h
}

/// mulberry32.
struct Rng(u32);

impl Rng {
    fn next(&mut self) -> f32 {
        self.0 = self.0.wrapping_add(0x6D2B79F5);
        let mut t = self.0;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        let v = f64::from(t ^ (t >> 14)) / 4294967296.0;
        (v as f32).min(0.9999)
    }
}

const SHAPES: usize = 8;

#[derive(Clone)]
struct Traits {
    shape: usize,
    w: f32,
    h: f32,
    wob: f32,
    rot: f32,
    r2: [f32; 3],
    eye_w: f32,
    eye_h: f32,
    eye_gap: f32,
    eye_y: f32,
    gaze: f32,
    eye_round: bool,
    j: [f32; 12],
    k: f32,
    k2: f32,
}

fn traits(name: &str, fam: Family) -> Traits {
    let mut r = Rng(seed_hash(&format!("{name}|{}", family_key(fam))));
    let shape = (r.next() * SHAPES as f32) as usize;
    let w = 0.86 + r.next() * 0.24;
    let h = 0.84 + r.next() * 0.22;
    let wob = 0.04 + r.next() * 0.07;
    let rot = r.next() * 6.28;
    let r2 = [r.next(), r.next(), r.next()];
    let eye_w = 4.2 + r.next() * 2.6;
    let eye_h = 8.5 + r.next() * 6.0;
    let eye_gap = 8.5 + r.next() * 5.0;
    let eye_y = -2.0 + r.next() * 6.0;
    let gaze = (r.next() - 0.5) * 3.0;
    let eye_round = r.next() > 0.35;
    let mut j = [0.0; 12];
    for v in j.iter_mut() {
        *v = r.next();
    }
    let k = r.next();
    let k2 = r.next();
    Traits {
        shape,
        w,
        h,
        wob,
        rot,
        r2,
        eye_w,
        eye_h,
        eye_gap,
        eye_y,
        gaze,
        eye_round,
        j,
        k,
        k2,
    }
}

/// The seeded body hue, inside the harness family's range.
pub fn body_hue(name: &str, agent: &str) -> f32 {
    let fam = family_of(agent);
    let t = traits(name, fam);
    let (lo, hi) = hue_range(fam);
    lo + t.r2[0] * (hi - lo)
}

// ---------------------------------------------------------------------------------------------
// Colour
// ---------------------------------------------------------------------------------------------

fn hsl_hex(h: f32, s: f32, l: f32) -> String {
    let (s, l) = (s / 100.0, l / 100.0);
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let hp = (h.rem_euclid(360.0)) / 60.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let q = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    format!("#{:02x}{:02x}{:02x}", q(r), q(g), q(b))
}

struct Pal {
    fill: String,
    dk: String,
    acc: String,
    ink: &'static str,
}

fn palette(t: &Traits, fam: Family, dark: bool) -> Pal {
    let (h0, h1) = hue_range(fam);
    let (s0, s1) = sat_range(fam);
    let (l0, l1) = light_range(fam);
    let hue = h0 + t.r2[0] * (h1 - h0);
    let sat = s0 + t.r2[1] * (s1 - s0) - if dark { 4.0 } else { 0.0 };
    let lig = l0 + t.r2[2] * (l1 - l0) - if dark { 8.0 } else { 0.0 };
    let hs = |dl: f32, ds: f32| hsl_hex(hue, (sat + ds).max(0.0), (lig + dl).clamp(8.0, 96.0));
    Pal {
        fill: hs(0.0, 0.0),
        dk: hs(-16.0, 4.0),
        acc: hs(-24.0, 6.0),
        ink: if lig < 58.0 { "#fbfaf7" } else { "#26221f" },
    }
}

// ---------------------------------------------------------------------------------------------
// Parts
// ---------------------------------------------------------------------------------------------

fn f(v: f32) -> String {
    format!("{v:.2}")
}

fn radius(t: &Traits, a: f32) -> f32 {
    let (c, s) = (a.cos(), a.sin());
    match t.shape {
        2 => 1.0 / (c.abs().powi(4) + s.abs().powi(4)).powf(0.25) * 0.92,
        3 => 1.0 / ((c.abs() / 1.25).powi(4) + (s.abs() / 0.82).powf(2.2)).powf(1.0 / 3.2),
        4 => 0.9 + 0.1 * (5.0 * a + t.rot).cos(),
        5 => 1.0 + 0.32 * (-s).max(0.0).powi(4),
        6 => 0.94 + 0.14 * (a + 1.57 - 0.6 * (t.j[0] - 0.5)).cos().max(0.0).powi(24),
        7 => 1.0 / ((c.abs() / 1.1).powf(2.6) + (s.abs() / 0.9).powf(2.6)).powf(1.0 / 2.6),
        1 => 1.0 + 0.09 * (3.0 * a + t.rot).sin(),
        _ => 1.0,
    }
}

fn blob_path(t: &Traits, cx: f32, cy: f32, rad: f32) -> String {
    let n = if t.shape == 4 { 20 } else { 16 };
    let boxy = if t.shape == 2 { 0.4 } else { 1.0 };
    let pts: Vec<(f32, f32)> = (0..n)
        .map(|i| {
            let a = i as f32 / n as f32 * 6.2832 - 1.5708;
            let k = radius(t, a) * (1.0 + (t.j[i % 12] - 0.5) * t.wob * boxy);
            (cx + a.cos() * rad * t.w * k, cy + a.sin() * rad * t.h * k)
        })
        .collect();
    let mut d = format!("M{} {}", f(pts[0].0), f(pts[0].1));
    for i in 0..n {
        let p0 = pts[(i + n - 1) % n];
        let p1 = pts[i];
        let p2 = pts[(i + 1) % n];
        let p3 = pts[(i + 2) % n];
        let _ = write!(
            d,
            " C{} {} {} {} {} {}",
            f(p1.0 + (p2.0 - p0.0) / 6.0),
            f(p1.1 + (p2.1 - p0.1) / 6.0),
            f(p2.0 - (p3.0 - p1.0) / 6.0),
            f(p2.1 - (p3.1 - p1.1) / 6.0),
            f(p2.0),
            f(p2.1)
        );
    }
    d.push('Z');
    d
}

fn crown(cx: f32, top: f32) -> String {
    format!(
        "<g {CROWN_ID} transform=\"translate({} {})\"><path d=\"M-9 0 L-10 -10 L-4.5 -5 L0 -12 L4.5 -5 L10 -10 L9 0Z\" fill=\"#f2b84b\" stroke=\"#c98a1d\" stroke-width=\"1\" stroke-linejoin=\"round\"/></g>",
        f(cx),
        f(top - 1.0)
    )
}

/// A 크루 role prop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prop {
    Cap,
    Phones,
    Tie,
    Bow,
    Beret,
}

const ROLE_PROPS: [(&str, Prop); 11] = [
    ("리뷰어", Prop::Tie),
    ("검토", Prop::Tie),
    ("테스터", Prop::Phones),
    ("테스트", Prop::Phones),
    ("디자인", Prop::Cap),
    ("문서", Prop::Bow),
    ("카피", Prop::Bow),
    ("조사", Prop::Beret),
    ("빌드", Prop::Phones),
    ("배포", Prop::Cap),
    ("인프라", Prop::Cap),
];

/// The prop a role name wears, if it names one.
pub fn role_prop(role: &str) -> Option<Prop> {
    ROLE_PROPS
        .iter()
        .find(|(k, _)| role.contains(k))
        .map(|(_, p)| *p)
}

fn prop_svg(kind: Prop, cx: f32, top: f32, rad: f32, ink: &str, acc: &str) -> String {
    match kind {
        Prop::Cap => format!(
            "<g transform=\"translate({} {})\"><path d=\"M-13 0a13 10 0 0 1 26 0z\" fill=\"{acc}\"/><path d=\"M8 0h12\" stroke=\"{acc}\" stroke-width=\"3.2\" stroke-linecap=\"round\"/></g>",
            f(cx),
            f(top + 3.0)
        ),
        Prop::Phones => format!(
            "<path d=\"M{} {}a{} {} 0 0 1 {} 0\" fill=\"none\" stroke=\"{ink}\" stroke-width=\"2.6\" stroke-linecap=\"round\"/><rect x=\"{}\" y=\"{}\" width=\"7\" height=\"12\" rx=\"3.5\" fill=\"{acc}\"/><rect x=\"{}\" y=\"{}\" width=\"7\" height=\"12\" rx=\"3.5\" fill=\"{acc}\"/>",
            f(cx - rad * 0.78),
            f(top + rad * 0.55),
            f(rad * 0.78),
            f(rad * 0.62),
            f(rad * 1.56),
            f(cx - rad * 0.92),
            f(top + rad * 0.48),
            f(cx + rad * 0.92 - 7.0),
            f(top + rad * 0.48)
        ),
        Prop::Tie => format!(
            "<path d=\"M{} {}l-3.4 4 3.4 11 3.4-11z\" fill=\"{acc}\"/>",
            f(cx),
            f(top + rad * 1.32)
        ),
        Prop::Bow => format!(
            "<path d=\"M{x} {y}l-8-4.4v8.8zM{x} {y}l8-4.4v8.8z\" fill=\"{acc}\"/><circle cx=\"{x}\" cy=\"{y}\" r=\"2\" fill=\"{acc}\"/>",
            x = f(cx),
            y = f(top + rad * 1.36)
        ),
        Prop::Beret => format!(
            "<ellipse cx=\"{}\" cy=\"{}\" rx=\"13\" ry=\"5\" fill=\"{acc}\"/><circle cx=\"{}\" cy=\"{}\" r=\"1.8\" fill=\"{acc}\"/>",
            f(cx + 2.0),
            f(top + 2.0),
            f(cx + 2.0),
            f(top - 3.0)
        ),
    }
}

fn seeded_prop(t: &Traits) -> Prop {
    [Prop::Tie, Prop::Phones, Prop::Cap, Prop::Bow, Prop::Beret][(t.k * 5.0) as usize % 5]
}

fn eyes(t: &Traits, cx: f32, cy: f32, ink: &str, st: CharState, dot: bool) -> String {
    let mut g = t.eye_gap;
    let mut w = t.eye_w;
    let mut h = t.eye_h;
    let y = cy + t.eye_y;
    if dot {
        w = (t.eye_w).max(3.6);
        h = w;
        g = g.min(9.0);
    }
    match st {
        CharState::Fail => format!(
            "<path d=\"M{} {}h{}M{} {}h{}\" stroke=\"{ink}\" stroke-width=\"2.2\" stroke-linecap=\"round\"/>",
            f(cx - g - w / 2.0),
            f(y + 1.0),
            f(w + 2.0),
            f(cx + g - w / 2.0 - 2.0),
            f(y + 1.0),
            f(w + 2.0)
        ),
        CharState::Done => format!(
            "<path d=\"M{} {}q3.5-4.5 7 0M{} {}q3.5-4.5 7 0\" stroke=\"{ink}\" stroke-width=\"2.2\" fill=\"none\" stroke-linecap=\"round\"/>",
            f(cx - g - 3.5),
            f(y + 1.0),
            f(cx + g - 3.5),
            f(y + 1.0)
        ),
        _ => {
            let rr = if dot || t.eye_round { w / 2.0 } else { 1.4 };
            let mut s = String::new();
            for ex in [cx - g - w / 2.0 + t.gaze, cx + g - w / 2.0 + t.gaze] {
                let _ = write!(
                    s,
                    "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"{}\" fill=\"{ink}\"/>",
                    f(ex),
                    f(y - h / 2.0),
                    f(w),
                    f(h),
                    f(rr)
                );
            }
            s
        }
    }
}

/// The small mark each state adds at the upper right: a static stand-in for motion.
fn state_mark(st: CharState, dark: bool) -> String {
    let blue = if dark { "#6d9be8" } else { "#3f74d4" };
    let sky = if dark { "#7f9fc9" } else { "#9dbde9" };
    let gold = "#f2b84b";
    match st {
        CharState::Run => format!(
            "<circle cx=\"78\" cy=\"22\" r=\"2.4\" fill=\"{blue}\"/><circle cx=\"85\" cy=\"16\" r=\"1.8\" fill=\"{blue}\"/>"
        ),
        CharState::Wait => {
            "<circle cx=\"83\" cy=\"34\" r=\"5\" fill=\"#b4b2ac\"/><path d=\"M77 46 L80 40\" stroke=\"#b4b2ac\" stroke-width=\"3\" stroke-linecap=\"round\"/>"
                .to_string()
        }
        CharState::Fail => format!(
            "<path d=\"M80 24c2 3 3 4.6 3 6a3 3 0 0 1-6 0c0-1.4 1-3 3-6z\" fill=\"{sky}\"/>"
        ),
        CharState::Done => format!(
            "<path d=\"M82 14 L83.6 18.4 L88 20 L83.6 21.6 L82 26 L80.4 21.6 L76 20 L80.4 18.4Z\" fill=\"{gold}\"/>"
        ),
        CharState::Idle => String::new(),
    }
}

fn mongle_body(kind: &str, c: &str) -> String {
    let d = match kind {
        "round" => "M50 24c16 0 27 11 27 28S66 80 50 80 23 69 23 52s11-28 27-28z",
        "bean" => {
            "M38 26c12-4 20 2 26 0 10-3 16 8 14 24-2 18-12 30-28 30S22 68 22 52c0-12 6-23 16-26z"
        }
        "egg" => "M50 20c14 0 25 16 25 34 0 16-11 26-25 26S25 70 25 54c0-18 11-34 25-34z",
        "squircle" => {
            "M34 26h32c8 0 12 4 12 12v28c0 8-4 12-12 12H34c-8 0-12-4-12-12V38c0-8 4-12 12-12z"
        }
        "pill" => "M26 46a24 24 0 0 1 48 0v12a24 24 0 0 1-48 0z",
        "drop" => "M50 20c9 13 26 25 26 40 0 13-11 20-26 20S24 73 24 60c0-15 17-27 26-40z",
        _ => "M50 20c4 13 12 21 27 27-15 5-23 14-27 31-4-17-12-26-27-31 15-6 23-14 27-27z",
    };
    format!("<path d=\"{d}\" fill=\"{c}\"/>")
}

fn mouth(st: CharState) -> &'static str {
    match st {
        CharState::Done => "M44 60q6 5 12 0",
        CharState::Run => "M45 61h10",
        CharState::Wait => "M47 60a3 3 0 0 0 6 0",
        CharState::Fail => "M44 63q6-5 12 0",
        CharState::Idle => "M45 60q5 3.5 10 0",
    }
}

// ---------------------------------------------------------------------------------------------
// The drawing
// ---------------------------------------------------------------------------------------------

/// The SVG of one character. Pure: the same spec gives the same string.
pub fn svg(spec: &CharSpec) -> String {
    let fam = family_of(&spec.agent);
    let mut t = traits(&spec.name, fam);
    if let Some(pin) = spec.pin {
        t.shape = pin % SHAPES;
    }
    let c = palette(&t, fam, spec.dark);
    let st = spec.state;
    let (cx, cy, rad) = (50.0_f32, 58.0_f32, 30.0_f32);
    let mut body = String::new();
    let face;
    let mut extra = String::new();
    let top;
    // Where a failed body is squashed from: the bottom of the body (the ring's top for 키링).
    let pivot_y: f32;
    match spec.style {
        CharStyle::Malang => {
            let bp = blob_path(&t, cx, cy, rad);
            body.push_str(&format!("<path d=\"{bp}\" fill=\"{}\"/>", c.fill));
            body.push_str(&format!(
                "<ellipse cx=\"{}\" cy=\"{}\" rx=\"{}\" ry=\"{}\" fill=\"#ffffff\" opacity=\"0.18\"/>",
                f(cx - 6.0),
                f(cy - rad * t.h * 0.55),
                f(rad * t.w * 0.45),
                f(rad * t.h * 0.2)
            ));
            face = eyes(&t, cx, cy - 2.0, c.ink, st, false);
            top = cy - rad * t.h;
            pivot_y = cy + rad * t.h;
        }
        CharStyle::Mongle => {
            let kinds: [&str; 3] = match fam {
                Family::Claude => ["round", "bean", "egg"],
                Family::Codex => ["squircle", "pill", "squircle"],
                Family::Gemini => ["star", "drop", "star"],
            };
            let kind = kinds[(t.k * 3.0) as usize % 3];
            body.push_str(&mongle_body(kind, &c.fill));
            body.push_str("<path d=\"M33 60h4M63 60h4\" stroke=\"#ffffff\" stroke-opacity=\"0.4\" stroke-width=\"2.6\" stroke-linecap=\"round\"/>");
            let ey = match st {
                CharState::Done => "<path d=\"M37 49q4-4 8 0M55 49q4-4 8 0\" stroke=\"#26221f\" stroke-width=\"2.4\" fill=\"none\" stroke-linecap=\"round\"/>",
                CharState::Fail => "<path d=\"M37 50h7M56 50h7\" stroke=\"#26221f\" stroke-width=\"2.4\" stroke-linecap=\"round\"/>",
                _ => "<ellipse cx=\"41\" cy=\"49\" rx=\"3\" ry=\"4\" fill=\"#26221f\"/><ellipse cx=\"59\" cy=\"49\" rx=\"3\" ry=\"4\" fill=\"#26221f\"/>",
            };
            face = format!(
                "{ey}<path d=\"{}\" fill=\"none\" stroke=\"#26221f\" stroke-width=\"2.2\" stroke-linecap=\"round\"/>",
                mouth(st)
            );
            top = if kind == "star" { 22.0 } else { 24.0 };
            pivot_y = 80.0;
        }
        CharStyle::Crew => {
            let bw = 40.0 + t.k * 10.0;
            let bh = 42.0 + t.k2 * 8.0;
            let bx = 50.0 - bw / 2.0;
            let by = 22.0;
            let br = 11.0 + t.k * 6.0;
            let leg_y = by + bh;
            let arm_y = by + bh * 0.55;
            let _ = write!(
                body,
                "<rect x=\"{}\" y=\"{}\" width=\"8\" height=\"14\" rx=\"4\" fill=\"{dk}\"/><rect x=\"{}\" y=\"{}\" width=\"8\" height=\"14\" rx=\"4\" fill=\"{dk}\"/>",
                f(50.0 - bw * 0.28 - 4.0),
                f(leg_y - 4.0),
                f(50.0 + bw * 0.28 - 4.0),
                f(leg_y - 4.0),
                dk = c.dk
            );
            // Arms: raised on wait and done, down otherwise.
            let up = matches!(st, CharState::Wait | CharState::Done);
            let ay = if up { by + bh * 0.2 } else { arm_y };
            let _ = write!(
                body,
                "<rect x=\"{}\" y=\"{}\" width=\"8\" height=\"16\" rx=\"4\" fill=\"{dk}\"/><rect x=\"{}\" y=\"{}\" width=\"8\" height=\"16\" rx=\"4\" fill=\"{dk}\"/>",
                f(bx - 7.0),
                f(arm_y),
                f(bx + bw - 1.0),
                f(ay),
                dk = c.dk
            );
            let _ = write!(
                body,
                "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"{}\" fill=\"{}\"/><rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"{}\" fill=\"#ffffff\" opacity=\"0.16\"/>",
                f(bx),
                f(by),
                f(bw),
                f(bh),
                f(br),
                c.fill,
                f(bx + 4.0),
                f(by + 3.0),
                f(bw - 8.0),
                f(bh * 0.32),
                f(br - 3.0)
            );
            t.eye_gap = 8.0;
            t.eye_w = 4.2;
            t.eye_h = 6.4;
            t.eye_y = 0.0;
            t.gaze = 0.0;
            t.eye_round = true;
            face = eyes(&t, 50.0, by + bh * 0.42, c.ink, st, false);
            let pk = spec
                .role
                .as_deref()
                .and_then(role_prop)
                .unwrap_or_else(|| seeded_prop(&t));
            if !(spec.lead && pk == Prop::Cap) {
                extra.push_str(&prop_svg(pk, 50.0, by, bw / 2.0 * 0.95, c.ink, &c.acc));
            }
            top = by;
            pivot_y = leg_y + 10.0;
        }
        CharStyle::Pocket => {
            let kd = (t.k * 4.0) as usize % 4;
            let d = match kd {
                0 => "M50 26 C54 26 82 76 80 80 C78 84 22 84 20 80 C18 76 46 26 50 26Z",
                1 => "M30 80 C14 80 14 58 28 56 C26 40 46 34 54 44 C64 34 82 44 76 58 C90 62 86 80 72 80Z",
                2 => "M38 46 C34 30 36 18 41 18 C46 18 46 34 46 44 L54 44 C54 34 54 18 59 18 C64 18 66 30 62 46 C76 52 78 82 50 82 C22 82 24 52 38 46Z",
                _ => "M50 24 C62 42 76 54 76 66 C76 80 64 86 50 86 C36 86 24 80 24 66 C24 54 38 42 50 24Z",
            };
            body.push_str(&format!("<path d=\"{d}\" fill=\"{}\"/>", c.fill));
            t.eye_gap = 8.0;
            t.eye_w = 4.2;
            t.gaze = 0.0;
            t.eye_y = 0.0;
            face = eyes(&t, 50.0, if kd == 0 { 66.0 } else { 62.0 }, c.ink, st, true);
            let dp = [Prop::Bow, Prop::Beret, Prop::Phones, Prop::Tie][kd];
            pivot_y = match kd {
                0 => 83.0,
                1 => 80.0,
                2 => 82.0,
                _ => 86.0,
            };
            let pt = match kd {
                2 => 34.0,
                0 => 30.0,
                _ => 40.0,
            };
            extra.push_str(&prop_svg(dp, 50.0, pt, 24.0, c.ink, &c.acc));
            top = match kd {
                2 => 18.0,
                0 => 28.0,
                _ => 36.0,
            };
        }
        CharStyle::Cream => {
            let cream = if spec.dark { "#e6dcc8" } else { "#f4ecdc" };
            body.push_str(&format!(
                "<ellipse cx=\"50\" cy=\"58\" rx=\"29\" ry=\"27\" fill=\"{cream}\"/><path d=\"M24 70 C30 86 70 86 76 70 C70 76 30 76 24 70Z\" fill=\"{}\"/><path d=\"M42 72 L50 79 L58 72\" fill=\"none\" stroke=\"{}\" stroke-width=\"2\"/>",
                c.fill, c.dk
            ));
            t.eye_gap = 8.5;
            t.eye_w = 4.0;
            t.gaze = 0.0;
            t.eye_y = 0.0;
            let mut fc = eyes(&t, 50.0, 54.0, "#2a2522", st, true);
            if !matches!(st, CharState::Fail | CharState::Done) {
                fc.push_str("<path d=\"M46.5 63 q3.5 2.4 7 0\" stroke=\"#2a2522\" stroke-width=\"1.7\" fill=\"none\" stroke-linecap=\"round\"/>");
            }
            face = fc;
            top = 32.0;
            pivot_y = 85.0;
        }
        CharStyle::Keyring => {
            let bp = blob_path(&t, cx, cy + 4.0, rad * 0.86);
            body.push_str(&format!("<path d=\"{bp}\" fill=\"{}\"/>", c.fill));
            face = eyes(&t, cx, cy + 2.0, c.ink, st, true);
            let btop = cy + 4.0 - rad * 0.86 * t.h;
            extra.push_str(&format!(
                "<circle cx=\"50\" cy=\"12\" r=\"5\" fill=\"none\" stroke=\"#b4b2ac\" stroke-width=\"2\"/><path d=\"M50 17 V{}\" stroke=\"#b4b2ac\" stroke-width=\"2\"/>",
                f(btop + 1.0)
            ));
            top = btop;
            pivot_y = 7.0;
        }
    }
    extra.push_str(&state_mark(st, spec.dark));
    if spec.lead {
        if spec.style == CharStyle::Keyring {
            extra.push_str(&crown(62.0, top + 6.0));
        } else {
            extra.push_str(&crown(50.0, top));
        }
    }
    // `.ec-bd`: the body group. A failed member is drawn as `chars.css:18` (review row CR1).
    let group = if st == CharState::Fail {
        let inner = fail_tint(&format!("{body}<g transform=\"translate(0 3)\">{face}</g>{extra}"));
        let pose = if spec.style == CharStyle::Keyring { FAIL_SWING } else { FAIL_SQUASH };
        let y = f(pivot_y);
        format!("<g transform=\"translate(50 {y}) {pose} translate(-50 -{y})\">{inner}</g>")
    } else {
        format!("{body}{face}{extra}")
    };
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 100 100\" width=\"100\" height=\"100\"><ellipse cx=\"50\" cy=\"93\" rx=\"20\" ry=\"3\" fill=\"#000000\" opacity=\"0.08\"/>{group}</svg>"
    )
}

/// `.ec-s-fail .ec-bd{transform:scale(1.12,.8)}` (`chars.css:18`), from the body's bottom centre.
const FAIL_SQUASH: &str = "scale(1.12 0.8)";
/// `.ec-swing.ec-s-fail .ec-bd{transform:rotate(8deg) scale(1,.9)}` (`chars.css:24`), from the
/// ring's top.
const FAIL_SWING: &str = "rotate(8) scale(1 0.9)";

/// `filter:saturate(.35) brightness(.97)` (`chars.css:18`) on one sRGB colour: the CSS saturate
/// matrix keeps the luminance (0.213, 0.715, 0.072) and scales the distance from it.
fn fail_tone(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let (r, g, b) = (f32::from(r), f32::from(g), f32::from(b));
    let lum = 0.213 * r + 0.715 * g + 0.072 * b;
    let q = |v: f32| ((lum + (v - lum) * 0.35) * 0.97).round().clamp(0.0, 255.0) as u8;
    (q(r), q(g), q(b))
}

/// Every `#rrggbb` of `doc` through [`fail_tone`]: the filter covers the whole body group, so
/// the face, the props and the highlights dim with the fill.
fn fail_tint(doc: &str) -> String {
    let mut out = String::with_capacity(doc.len());
    let mut rest = doc;
    while let Some(i) = rest.find('#') {
        out.push_str(&rest[..i]);
        let hex = rest.get(i + 1..i + 7).filter(|h| h.bytes().all(|c| c.is_ascii_hexdigit()));
        match hex.and_then(|h| u32::from_str_radix(h, 16).ok()) {
            Some(v) => {
                let (r, g, b) = fail_tone((v >> 16) as u8, (v >> 8) as u8, v as u8);
                let _ = write!(out, "#{r:02x}{g:02x}{b:02x}");
                rest = &rest[i + 7..];
            }
            None => {
                out.push('#');
                rest = &rest[i + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

// ---------------------------------------------------------------------------------------------
// Team character screen model (FR-L22, INTENT D29; mockup `characters.html`)
// ---------------------------------------------------------------------------------------------

/// The eight fixed silhouettes, in the order the drawing indexes them (mockup `SHAPES`/`SHN`).
pub const SILHOUETTES: [&str; 8] = ["둥근", "유기", "네모", "캡슐", "구름", "물방울", "돌기", "조약돌"];

/// Only 말랑 and 키링 draw the seeded blob, so only they can pin a silhouette (mockup text).
pub fn supports_pin(style: CharStyle) -> bool {
    matches!(style, CharStyle::Malang | CharStyle::Keyring)
}

/// The roles the editor offers (mockup `edRole`).
pub const EDITOR_ROLES: [&str; 6] = ["리더", "구현", "리뷰어", "테스터", "디자인", "문서"];

/// The harnesses the editor offers: the drawing agent id and its label.
pub const EDITOR_HARNESSES: [(&str, &str); 3] = [("claude", "Claude Code"), ("codex", "Codex"), ("gemini", "Gemini CLI")];

/// One sample member of the preview team. These are the mockup's demo members, not the
/// project's real members: the screen labels them 미리보기.
#[derive(Debug, Clone, PartialEq)]
pub struct PreviewMember {
    /// The project short name that prefixes the name; `None` is 기본 프로젝트.
    pub project: &'static str,
    pub role: &'static str,
    pub agent: &'static str,
    pub state: CharState,
    pub leader: bool,
}

impl PreviewMember {
    /// The seed and the caption: `<project>-<role>`, `기본-<role>` in 기본 프로젝트.
    pub fn name(&self) -> String {
        format!("{}-{}", self.project, self.role)
    }

    /// The crown only outside 기본 프로젝트 (FR-L24).
    pub fn crown(&self) -> bool {
        self.leader && self.project != "기본"
    }
}

/// The 18 sample members of the team preview (mockup `D.sessions.slice(0, 18)`).
pub fn preview_team() -> Vec<PreviewMember> {
    use CharState::*;
    let m = |project, role, agent, state, leader| PreviewMember { project, role, agent, state, leader };
    vec![
        m("ember", "리더", "claude", Wait, true),
        m("ember", "디자인", "codex", Run, false),
        m("core", "리더", "claude", Run, true),
        m("ember", "구현", "claude", Done, false),
        m("ember", "인프라", "claude", Done, false),
        m("ember", "빌드", "codex", Fail, false),
        m("core", "보안", "claude", Done, false),
        m("pyx", "벤치", "gemini", Done, true),
        m("기본", "비서", "claude", Done, false),
        m("ember", "구현2", "codex", Run, false),
        m("ember", "스케줄러", "claude", Wait, false),
        m("ember", "조사", "gemini", Done, false),
        m("ember", "검색", "claude", Done, false),
        m("ember", "문서", "codex", Done, false),
        m("core", "구현", "codex", Wait, false),
        m("site", "카피", "claude", Done, true),
        m("site", "배포", "gemini", Run, false),
        m("pyx", "테스터", "claude", Fail, false),
    ]
}

/// The label of a harness colour family.
pub fn harness_label(agent: &str) -> &'static str {
    match family_of(agent) {
        Family::Claude => "Claude",
        Family::Codex => "Codex",
        Family::Gemini => "Gemini",
    }
}

/// The label of a state (mockup `ST`).
pub fn state_label(s: CharState) -> &'static str {
    match s {
        CharState::Run => "실행 중",
        CharState::Wait => "승인 대기",
        CharState::Fail => "실패",
        CharState::Done => "완료",
        CharState::Idle => "유휴",
    }
}

/// The page content's greatest width: `.wrapx{max-width:1180px}` less its 16 px sides.
pub const PAGE_MAX_W: f32 = 1148.0;
/// The lead paragraph's greatest width (`.lead{max-width:820px}`).
pub const LEAD_MAX_W: f32 = 820.0;

/// The page content's width in `room_dp` of room: all of it, up to [`PAGE_MAX_W`] (review row
/// CR3: the cells stretched with the window).
pub fn page_width(room_dp: f32) -> f32 {
    room_dp.min(PAGE_MAX_W)
}

/// Columns of the team preview: 9, 5 up to 1000 dp, 3 up to 560 dp (mockup media queries).
pub fn team_cols(width_dp: f32) -> usize {
    if width_dp <= 560.0 {
        3
    } else if width_dp <= 1000.0 {
        5
    } else {
        9
    }
}

/// The project the screen is about: the one asked for, else the selected one, else the first
/// listed that is not 기본 프로젝트, else none (the screen then shows the default style).
pub fn characters_project(asked: &str, selected: Option<&str>, names: &[String]) -> Option<String> {
    if !asked.is_empty() {
        return Some(asked.to_string());
    }
    if let Some(s) = selected.filter(|s| !s.is_empty()) {
        return Some(s.to_string());
    }
    names.iter().find(|n| !is_default_project(n)).or_else(|| names.first()).cloned()
}

/// How many members the team preview draws (mockup `D.sessions.slice(0, 18)`).
pub const TEAM_PREVIEW_CAP: usize = 18;

/// One drawn member of the team preview.
#[derive(Debug, Clone, PartialEq)]
pub struct TeamCell {
    /// The seed and the caption.
    pub name: String,
    pub agent: String,
    pub role: Option<String>,
    pub state: CharState,
    pub crown: bool,
}

/// What the team preview draws: the project's real members, or the sample team when the
/// project has none (`sample`, labelled 미리보기 on screen). `more` counts real members past
/// the cap.
#[derive(Debug, Clone, PartialEq)]
pub struct TeamPreview {
    pub cells: Vec<TeamCell>,
    pub more: usize,
    pub sample: bool,
}

/// The team preview of a project from its members (FR-L22): the real members in their own
/// order, up to [`TEAM_PREVIEW_CAP`]; without any, the 18 sample members.
pub fn team_preview(project_id: &str, members: &[crate::app::ui::project::Member]) -> TeamPreview {
    if members.is_empty() {
        let cells = preview_team()
            .into_iter()
            .map(|m| TeamCell {
                name: m.name(),
                agent: m.agent.to_string(),
                role: Some(m.role.to_string()),
                state: m.state,
                crown: m.crown(),
            })
            .collect();
        return TeamPreview { cells, more: 0, sample: true };
    }
    let cells = members
        .iter()
        .take(TEAM_PREVIEW_CAP)
        .map(|m| TeamCell {
            name: m.name.clone(),
            agent: m.agent.clone(),
            role: None,
            state: CharState::from_status(m.status),
            crown: crown_shown(project_id, m.leader),
        })
        .collect();
    TeamPreview { cells, more: members.len().saturating_sub(TEAM_PREVIEW_CAP), sample: false }
}

/// A word with its topic particle: 은 after a final consonant, 는 after a vowel or a non-Hangul
/// letter ("크루는", "몽글은").
pub fn with_topic(word: &str) -> String {
    let batchim = word
        .chars()
        .last()
        .filter(|c| ('\u{AC00}'..='\u{D7A3}').contains(c))
        .is_some_and(|c| (c as u32 - 0xAC00) % 28 != 0);
    format!("{word}{}", if batchim { "은" } else { "는" })
}

/// What the apply button does: nothing to save when the chosen style is already the project's.
pub fn style_apply_needed(current: CharStyle, chosen: CharStyle) -> bool {
    current != chosen
}

/// Effective per-member character overrides for a project: the server's map when non-empty, else
/// this device's saved map, else empty (FR-L22, #489).
pub fn effective_character_overrides(
    server: Option<&std::collections::BTreeMap<String, crate::core::wire::CharacterOverride>>,
    device: Option<&std::collections::BTreeMap<String, crate::core::wire::CharacterOverride>>,
) -> std::collections::BTreeMap<String, crate::core::wire::CharacterOverride> {
    if let Some(m) = server.filter(|m| !m.is_empty()) {
        return m.clone();
    }
    device.cloned().unwrap_or_default()
}

/// Apply a saved [`crate::core::wire::CharacterOverride`] to a base [`CharSpec`] (FR-L22, #489).
pub fn apply_character_override(
    base: CharSpec,
    project_id: &str,
    ov: Option<&crate::core::wire::CharacterOverride>,
) -> CharSpec {
    let Some(ov) = ov else { return base };
    let style = ov.style.as_deref().and_then(CharStyle::from_id).unwrap_or(base.style);
    let agent = ov.harness.as_deref().filter(|s| !s.is_empty()).unwrap_or(&base.agent).to_string();
    let role = ov.role.clone().or(base.role);
    let state = ov.state.as_deref().and_then(CharState::from_id).unwrap_or(base.state);
    let lead = if let Some(r) = ov.role.as_deref() {
        crown_shown(project_id, r == "리더")
    } else {
        base.lead
    };
    let pin = if supports_pin(style) {
        ov.silhouette.filter(|&i| i < SILHOUETTES.len()).or(base.pin)
    } else {
        None
    };
    CharSpec { style, name: base.name, agent, state, lead, role, dark: base.dark, pin }
}

/// The editor's editable fields for one member (FR-L22, #489).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditorFields {
    pub harness_idx: usize,
    pub role_idx: usize,
    pub style: Option<CharStyle>,
    pub state: CharState,
    pub pin: Option<usize>,
}

impl Default for EditorFields {
    fn default() -> Self {
        Self {
            harness_idx: 0,
            role_idx: 0,
            style: None,
            state: CharState::Idle,
            pin: None,
        }
    }
}

/// Derive the editor's initial fields for a member from its saved override (if any) and live
/// member record (if any), resetting unset fields to the member's defaults (FR-L22, #489).
pub fn editor_fields_from_override(
    ov: Option<&crate::core::wire::CharacterOverride>,
    member: Option<&crate::app::ui::project::Member>,
    team_style: CharStyle,
) -> EditorFields {
    let default_harness = member
        .map(|m| match family_of(&m.agent) {
            Family::Claude => 0,
            Family::Codex => 1,
            Family::Gemini => 2,
        })
        .unwrap_or(0);
    let default_role = match member {
        Some(m) if m.leader => 0,
        Some(_) => 1,
        None => 0,
    };
    let default_state = member
        .map(|m| CharState::from_status(m.status))
        .unwrap_or(CharState::Idle);
    let Some(ov) = ov else {
        return EditorFields {
            harness_idx: default_harness,
            role_idx: default_role,
            style: None,
            state: default_state,
            pin: None,
        };
    };
    let harness_idx = ov
        .harness
        .as_deref()
        .and_then(|h| EDITOR_HARNESSES.iter().position(|(id, _)| *id == h))
        .unwrap_or(default_harness);
    let role_idx = ov
        .role
        .as_deref()
        .and_then(|r| EDITOR_ROLES.iter().position(|&x| x == r))
        .unwrap_or(default_role);
    let style = ov.style.as_deref().and_then(CharStyle::from_id);
    let state = ov
        .state
        .as_deref()
        .and_then(CharState::from_id)
        .unwrap_or(default_state);
    let effective_style = style.unwrap_or(team_style);
    let pin = if supports_pin(effective_style) {
        ov.silhouette.filter(|&i| i < SILHOUETTES.len())
    } else {
        None
    };
    EditorFields {
        harness_idx,
        role_idx,
        style,
        state,
        pin,
    }
}

/// Build the [`crate::core::wire::CharacterOverride`] for the editor's current selection
/// (FR-L22, #489).
pub fn build_character_override(
    harness_idx: usize,
    role_idx: usize,
    style: Option<CharStyle>,
    state: CharState,
    silhouette: Option<usize>,
    team_style: CharStyle,
) -> crate::core::wire::CharacterOverride {
    let (agent_id, _) = EDITOR_HARNESSES[harness_idx.min(EDITOR_HARNESSES.len() - 1)];
    let role = EDITOR_ROLES[role_idx.min(EDITOR_ROLES.len() - 1)];
    let effective_style = style.unwrap_or(team_style);
    let pin = if supports_pin(effective_style) {
        silhouette.filter(|&i| i < SILHOUETTES.len())
    } else {
        None
    };
    crate::core::wire::CharacterOverride {
        harness: Some(agent_id.to_string()),
        role: Some(role.to_string()),
        style: style.map(|s| s.id().to_string()),
        state: Some(state.id().to_string()),
        silhouette: pin,
    }
}

/// Whether the editor's current values for `member` differ from what is already stored in
/// `overrides` (FR-L22, #489).
pub fn editor_save_needed(
    member_name: &str,
    candidate: &crate::core::wire::CharacterOverride,
    overrides: &std::collections::BTreeMap<String, crate::core::wire::CharacterOverride>,
) -> bool {
    let trimmed = member_name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > crate::app::ui::project::NAME_MAX_CHARS || trimmed.chars().any(char::is_control) {
        return false;
    }
    overrides.get(trimmed) != Some(candidate)
}

/// Build the `character_overrides` patch map after saving or resetting `member_name` (FR-L22, #489).
pub fn updated_character_overrides(
    current: &std::collections::BTreeMap<String, crate::core::wire::CharacterOverride>,
    member_name: &str,
    next: Option<crate::core::wire::CharacterOverride>,
) -> std::collections::BTreeMap<String, Option<crate::core::wire::CharacterOverride>> {
    let trimmed = member_name.trim();
    let mut map: std::collections::BTreeMap<String, Option<crate::core::wire::CharacterOverride>> =
        current.iter().map(|(k, v)| (k.clone(), Some(v.clone()))).collect();
    match next {
        Some(ov) if !ov.is_empty() => {
            map.insert(trimmed.to_string(), Some(ov));
        }
        _ => {
            map.remove(trimmed);
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::ui::project::DEFAULT_PROJECT_ID;

    fn spec(style: CharStyle, name: &str, agent: &str) -> CharSpec {
        CharSpec {
            style,
            name: name.into(),
            agent: agent.into(),
            state: CharState::Idle,
            lead: false,
            role: None,
            dark: false,
            pin: None,
        }
    }

    #[test]
    fn fr_l22_seed_hash_reads_utf16_code_units_as_the_mockup() {
        // Values of `chars.js` `hash(name + "|" + harness)`.
        assert_eq!(seed_hash("ember-리더|claude"), 0x8261_266f);
        assert_eq!(seed_hash("core-구현|claude"), 0x410b_adc5);
        assert_eq!(seed_hash("core-구현|codex"), 0x6223_b5ba);
        assert_eq!(seed_hash("core-구현|gemini"), 0x45a5_ed90);
        // ASCII is the same under both readings.
        assert_eq!(seed_hash("ember|claude"), 0xb55a_4042);
    }

    #[test]
    fn fr_l22_seed_draws_the_mockup_catalog_shapes() {
        // Review row CR2, mockup `characters-default-1440-light.png`: the 포켓 row is a rabbit
        // for "ember-리더", a cloud with a beret for Claude "core-구현", a rabbit for Codex and
        // a cloud for Gemini; the Gemini 몽글 is a droplet and the Claude 몽글 is round.
        const BUNNY: &str = "M38 46 C34 30";
        const CLOUD: &str = "M30 80 C14 80";
        const DROP: &str = "M50 20c9 13";
        const ROUND: &str = "M50 24c16 0";
        const EGG: &str = "M50 20c14 0";
        const PILL: &str = "M26 46a24 24";
        assert!(svg(&spec(CharStyle::Pocket, "ember-리더", "claude")).contains(BUNNY));
        assert!(svg(&spec(CharStyle::Pocket, "core-구현", "claude")).contains(CLOUD));
        assert!(svg(&spec(CharStyle::Pocket, "core-구현", "codex")).contains(BUNNY));
        assert!(svg(&spec(CharStyle::Pocket, "core-구현", "gemini")).contains(CLOUD));
        assert!(svg(&spec(CharStyle::Mongle, "ember-리더", "claude")).contains(EGG));
        assert!(svg(&spec(CharStyle::Mongle, "core-구현", "claude")).contains(ROUND));
        assert!(svg(&spec(CharStyle::Mongle, "core-구현", "codex")).contains(PILL));
        assert!(svg(&spec(CharStyle::Mongle, "core-구현", "gemini")).contains(DROP));
        // The Claude "core-구현" is the ochre end of the family (hue 33.5 of 20..34), not pink.
        let hue = body_hue("core-구현", "claude");
        assert!((hue - 33.5).abs() < 0.2, "{hue}");
        let hue = body_hue("ember-리더", "claude");
        assert!((hue - 23.2).abs() < 0.2, "{hue}");
    }

    #[test]
    fn fr_l22_fail_tone_is_the_mockup_filter() {
        // saturate(.35) then brightness(.97): white dims, a grey stays grey, an orange greys.
        assert_eq!(fail_tone(255, 255, 255), (247, 247, 247));
        assert_eq!(fail_tone(100, 100, 100), (97, 97, 97));
        assert_eq!(fail_tone(200, 100, 50), (142, 108, 91));
        assert_eq!(fail_tint("fill=\"#c86432\" x=\"#\" y=\"#12\""), "fill=\"#8e6c5b\" x=\"#\" y=\"#12\"");
    }

    #[test]
    fn fr_l22_fail_body_is_desaturated_and_squashed() {
        // Review row CR1: the app kept the full colour and the standing pose.
        for style in CharStyle::ALL {
            let mut s = spec(style, "ember-리더", "claude");
            let idle = svg(&s);
            s.state = CharState::Fail;
            let fail = svg(&s);
            let c = palette(&traits("ember-리더", Family::Claude), Family::Claude, false);
            assert!(idle.contains(&c.fill), "{style:?}: the idle body has the seeded fill");
            assert!(!fail.contains(&c.fill), "{style:?}: the failed body keeps the full colour");
            assert!(fail.contains(&fail_tint(&c.fill)), "{style:?}: the failed fill is the filtered one");
            // The face sits 3 px lower inside the squashed group.
            assert!(fail.contains("<g transform=\"translate(0 3)\">"), "{style:?}");
            if style == CharStyle::Keyring {
                assert!(fail.contains("<g transform=\"translate(50 7.00) rotate(8) scale(1 0.9) translate(-50 -7.00)\">"), "{fail}");
            } else {
                assert!(fail.contains(") scale(1.12 0.8) translate(-50 -"), "{style:?}: {fail}");
            }
            assert!(!idle.contains("scale("), "{style:?}: only a failed body is squashed");
            // The ground shadow is outside the body group: not tinted.
            assert!(fail.contains("fill=\"#000000\" opacity=\"0.08\"/><g transform="), "{style:?}");
        }
        // 몽글 is squashed from y 80, the bottom of its body.
        let mut s = spec(CharStyle::Mongle, "ember-리더", "claude");
        s.state = CharState::Fail;
        assert!(svg(&s).contains("<g transform=\"translate(50 80.00) scale(1.12 0.8) translate(-50 -80.00)\">"));
    }

    // FR-L22: the same name always gives the same character.
    #[test]
    fn same_name_gives_the_same_svg() {
        for style in CharStyle::ALL {
            let a = svg(&spec(style, "ember-리더", "claude"));
            let b = svg(&spec(style, "ember-리더", "claude"));
            assert_eq!(a, b, "{style:?}");
        }
        assert_eq!(seed_hash("ember"), seed_hash("ember"));
        assert_ne!(seed_hash("ember"), seed_hash("embers"));
    }

    // FR-L22: well-formed output, for every style, state and scheme.
    #[test]
    fn svg_is_well_formed_for_every_style_and_state() {
        for style in CharStyle::ALL {
            for state in CharState::ALL {
                for dark in [false, true] {
                    for lead in [false, true] {
                        let mut s = spec(style, "리뷰어", "codex");
                        s.state = state;
                        s.dark = dark;
                        s.lead = lead;
                        s.role = Some("리뷰어".into());
                        let out = svg(&s);
                        assert!(out.starts_with("<svg"), "{style:?} {state:?}");
                        assert!(out.ends_with("</svg>"), "{style:?} {state:?}");
                        assert!(is_balanced(&out), "{style:?} {state:?}: {out}");
                        assert!(!out.contains('\u{2014}'));
                        assert!(!out.contains("NaN") && !out.contains("inf"));
                    }
                }
            }
        }
    }

    // Open tags are closed or self-closing, and `<` and `>` pair up.
    fn is_balanced(s: &str) -> bool {
        let mut stack: Vec<String> = Vec::new();
        let mut rest = s;
        while let Some(i) = rest.find('<') {
            let Some(j) = rest[i..].find('>') else {
                return false;
            };
            let tag = &rest[i + 1..i + j];
            rest = &rest[i + j + 1..];
            if let Some(name) = tag.strip_prefix('/') {
                if stack.pop().as_deref() != Some(name.trim()) {
                    return false;
                }
            } else if !tag.ends_with('/') {
                let name = tag.split_whitespace().next().unwrap_or("");
                stack.push(name.to_string());
            }
        }
        stack.is_empty() && !rest.contains('>')
    }

    // FR-L22: different seeds give different shapes in every style.
    #[test]
    fn different_names_give_different_drawings() {
        for style in CharStyle::ALL {
            let outs: std::collections::BTreeSet<String> =
                ["가", "나", "다", "ember-a", "ember-b", "qa", "docs"]
                    .iter()
                    .map(|n| svg(&spec(style, n, "claude")))
                    .collect();
            assert!(outs.len() >= 5, "{style:?} drew only {} looks", outs.len());
        }
    }

    // DESIGN section 7: the harness sets the colour family.
    #[test]
    fn harness_sets_the_hue_family() {
        assert_eq!(family_of("claude-code"), Family::Claude);
        assert_eq!(family_of("codex"), Family::Codex);
        assert_eq!(family_of("gemini"), Family::Gemini);
        assert_eq!(family_of("unknown"), Family::Claude);
        assert_eq!(hue_range(Family::Claude), (20.0, 34.0));
        assert_eq!(hue_range(Family::Codex), (218.0, 238.0));
        assert_eq!(hue_range(Family::Gemini), (196.0, 212.0));
        for name in ["a", "b", "c", "d", "e", "f", "g", "h"] {
            for (agent, fam) in [
                ("claude", Family::Claude),
                ("codex", Family::Codex),
                ("gemini", Family::Gemini),
            ] {
                let (lo, hi) = hue_range(fam);
                let h = body_hue(name, agent);
                assert!(h >= lo && h <= hi, "{name} {agent} {h}");
            }
        }
    }

    // Dark mode is slightly darker than light.
    #[test]
    fn dark_scheme_changes_the_colours() {
        let light = svg(&spec(CharStyle::Mongle, "x", "claude"));
        let mut d = spec(CharStyle::Mongle, "x", "claude");
        d.dark = true;
        assert_ne!(light, svg(&d));
    }

    // FR-L24: the crown only when lead, and never in 기본 프로젝트.
    #[test]
    fn crown_only_for_a_leader_outside_the_default_project() {
        assert!(crown_shown("ember", true));
        assert!(!crown_shown("ember", false));
        assert!(!crown_shown(DEFAULT_PROJECT_ID, true));
        for style in CharStyle::ALL {
            let plain = svg(&spec(style, "m", "claude"));
            let mut l = spec(style, "m", "claude");
            l.lead = true;
            assert!(!plain.contains(CROWN_ID), "{style:?}");
            assert!(svg(&l).contains(CROWN_ID), "{style:?}");
        }
    }

    // 크루 role props.
    #[test]
    fn crew_role_props_follow_the_role() {
        assert_eq!(role_prop("리뷰어"), Some(Prop::Tie));
        assert_eq!(role_prop("테스터"), Some(Prop::Phones));
        assert_eq!(role_prop("디자인"), Some(Prop::Cap));
        assert_eq!(role_prop("문서"), Some(Prop::Bow));
        assert_eq!(role_prop("조사"), Some(Prop::Beret));
        assert_eq!(role_prop("없는 역할"), None);
        let mut a = spec(CharStyle::Crew, "m", "claude");
        let mut b = a.clone();
        a.role = Some("리뷰어".into());
        b.role = Some("테스터".into());
        assert_ne!(svg(&a), svg(&b));
    }

    // States are poses: each state draws differently.
    #[test]
    fn each_state_has_its_own_pose() {
        for style in CharStyle::ALL {
            let outs: std::collections::BTreeSet<String> = CharState::ALL
                .iter()
                .map(|st| {
                    let mut s = spec(style, "m", "gemini");
                    s.state = *st;
                    svg(&s)
                })
                .collect();
            assert_eq!(outs.len(), CharState::ALL.len(), "{style:?}");
        }
    }

    #[test]
    fn launcher_status_maps_to_a_state() {
        use crate::core::LauncherStatus as S;
        assert_eq!(CharState::from_status(S::Running), CharState::Run);
        assert_eq!(
            CharState::from_status(S::WaitingForApproval),
            CharState::Wait
        );
        assert_eq!(CharState::from_status(S::Failed), CharState::Fail);
        assert_eq!(CharState::from_status(S::Finished), CharState::Done);
        assert_eq!(CharState::from_status(S::FinishedUnread), CharState::Done);
        assert_eq!(CharState::from_status(S::Idle), CharState::Idle);
    }

    #[test]
    fn six_styles_with_ids_and_korean_names() {
        let names: Vec<&str> = CharStyle::ALL.iter().map(|s| s.label()).collect();
        assert_eq!(names, ["몽글", "말랑", "크루", "포켓", "크림", "키링"]);
        assert_eq!(CharStyle::default(), CharStyle::Mongle);
        for s in CharStyle::ALL {
            assert!(!s.blurb().is_empty());
            assert!(!s.blurb().contains('\u{2014}'));
        }
    }

    #[test]
    fn style_serializes_as_a_lowercase_id() {
        assert_eq!(
            serde_json::to_string(&CharStyle::Keyring).unwrap(),
            "\"keyring\""
        );
        assert_eq!(
            serde_json::from_str::<CharStyle>("\"crew\"").unwrap(),
            CharStyle::Crew
        );
    }

    // FR-L22: the team screen's sample team and editor vocabulary.
    #[test]
    fn fr_l22_the_preview_team_has_eighteen_members() {
        let t = preview_team();
        assert_eq!(t.len(), 18);
        let names: std::collections::HashSet<String> = t.iter().map(|m| m.name()).collect();
        assert!(names.len() >= 17, "names seed the shapes, so they should differ");
        for h in ["claude", "codex", "gemini"] {
            assert!(t.iter().any(|m| m.agent == h), "no {h} member");
        }
        for s in CharState::ALL {
            assert!(t.iter().any(|m| m.state == s) || s == CharState::Idle);
        }
    }

    #[test]
    fn fr_l22_the_preview_has_no_crown_in_the_default_project() {
        let t = preview_team();
        let default_leader = PreviewMember { project: "기본", role: "리더", agent: "claude", state: CharState::Idle, leader: true };
        assert!(!default_leader.crown());
        assert!(t.iter().filter(|m| m.crown()).count() >= 3);
        assert!(t.iter().filter(|m| m.project == "기본").all(|m| !m.crown()));
        assert_eq!(t[8].name(), "기본-비서");
    }

    #[test]
    fn fr_l22_only_the_blob_styles_pin_a_silhouette() {
        for s in CharStyle::ALL {
            assert_eq!(supports_pin(s), matches!(s, CharStyle::Malang | CharStyle::Keyring), "{s:?}");
        }
        assert_eq!(SILHOUETTES.len(), 8);
    }

    #[test]
    fn fr_l22_a_pinned_silhouette_changes_the_drawing_and_is_stable() {
        let mut a = spec(CharStyle::Malang, "ember-리더", "claude");
        let auto = svg(&a);
        let mut seen = std::collections::HashSet::new();
        for i in 0..SILHOUETTES.len() {
            a.pin = Some(i);
            let one = svg(&a);
            assert_eq!(one, svg(&a));
            seen.insert(one);
        }
        assert!(seen.len() >= 4, "pins should give mostly different shapes, got {}", seen.len());
        a.pin = None;
        assert_eq!(auto, svg(&a));
    }

    #[test]
    fn fr_l22_page_width_is_capped_at_the_mockup_wrap() {
        assert_eq!(PAGE_MAX_W, 1180.0 - 2.0 * 16.0);
        assert_eq!(LEAD_MAX_W, 820.0);
        // A 1440 window with the sidebar leaves about 1166: capped. A narrow room is used whole.
        assert_eq!(page_width(1166.0), 1148.0);
        assert_eq!(page_width(1148.0), 1148.0);
        assert_eq!(page_width(700.0), 700.0);
    }

    #[test]
    fn fr_l22_team_columns_follow_the_mockup_breakpoints() {
        assert_eq!(team_cols(1440.0), 9);
        assert_eq!(team_cols(1001.0), 9);
        assert_eq!(team_cols(1000.0), 5);
        assert_eq!(team_cols(768.0), 5);
        assert_eq!(team_cols(561.0), 5);
        assert_eq!(team_cols(390.0), 3);
    }

    #[test]
    fn fr_l22_the_screen_project_prefers_the_asked_then_the_selected() {
        let names = vec!["unsorted".to_string(), "ember".to_string(), "core".to_string()];
        assert_eq!(characters_project("core", Some("ember"), &names).as_deref(), Some("core"));
        assert_eq!(characters_project("", Some("ember"), &names).as_deref(), Some("ember"));
        assert_eq!(characters_project("", None, &names).as_deref(), Some("ember"));
        assert_eq!(characters_project("", None, &["unsorted".to_string()]).as_deref(), Some("unsorted"));
        assert_eq!(characters_project("", None, &[]), None);
    }

    #[test]
    fn fr_l22_applying_a_style_is_needed_only_when_it_differs() {
        assert!(!style_apply_needed(CharStyle::Crew, CharStyle::Crew));
        assert!(style_apply_needed(CharStyle::Crew, CharStyle::Cream));
    }

    #[test]
    fn fr_l22_editor_vocabulary_is_complete() {
        assert_eq!(EDITOR_ROLES[0], "리더");
        assert_eq!(EDITOR_HARNESSES.len(), 3);
        for (id, _) in EDITOR_HARNESSES {
            assert!(!harness_label(id).is_empty());
        }
        for s in CharState::ALL {
            assert!(!state_label(s).is_empty());
        }
    }
    fn real_member(name: &str, leader: bool, status: LauncherStatus) -> crate::app::ui::project::Member {
        crate::app::ui::project::Member {
            session_id: format!("s-{name}"),
            name: name.into(),
            task: String::new(),
            agent: "codex".into(),
            status,
            leader,
            updated_at: 0,
        }
    }

    #[test]
    fn fr_l22_team_cells_use_the_real_members_of_the_project() {
        let members = vec![real_member("ember-리더", true, LauncherStatus::Running), real_member("ember-구현", false, LauncherStatus::Failed)];
        let t = team_preview("ember", &members);
        assert!(!t.sample);
        assert_eq!(t.more, 0);
        let names: Vec<&str> = t.cells.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["ember-리더", "ember-구현"]);
        assert!(t.cells[0].crown);
        assert_eq!(t.cells[0].state, CharState::Run);
        assert_eq!(t.cells[1].state, CharState::Fail);
        assert_eq!(t.cells[1].agent, "codex");
        // No crown in 기본 프로젝트 (FR-L24).
        let d = team_preview(DEFAULT_PROJECT_ID, &members);
        assert!(!d.cells[0].crown);
    }

    #[test]
    fn fr_l22_team_cells_cap_at_eighteen_and_count_the_rest() {
        let members: Vec<_> = (0..21).map(|i| real_member(&format!("m{i}"), false, LauncherStatus::Idle)).collect();
        let t = team_preview("ember", &members);
        assert_eq!(t.cells.len(), TEAM_PREVIEW_CAP);
        assert_eq!(t.more, 3);
        assert!(!t.sample);
    }

    #[test]
    fn fr_l22_team_cells_fall_back_to_the_sample_team_when_the_project_has_none() {
        let t = team_preview("ember", &[]);
        assert!(t.sample);
        assert_eq!(t.cells.len(), 18);
        assert_eq!(t.cells[8].name, "기본-비서");
    }

    #[test]
    fn fr_l22_style_names_take_the_right_topic_particle() {
        let got: Vec<String> = CharStyle::ALL.iter().map(|s| with_topic(s.label())).collect();
        assert_eq!(got, ["몽글은", "말랑은", "크루는", "포켓은", "크림은", "키링은"]);
    }

    #[test]
    fn fr_l22_character_override_round_trips_and_validates_silhouette_for_blob_styles_only() {
        let fields = EditorFields {
            harness_idx: 1,
            role_idx: 2,
            style: Some(CharStyle::Malang),
            state: CharState::Run,
            pin: Some(3),
        };
        let ov = build_character_override(
            fields.harness_idx,
            fields.role_idx,
            fields.style,
            fields.state,
            fields.pin,
            CharStyle::Mongle,
        );
        assert_eq!(ov.harness.as_deref(), Some("codex"));
        assert_eq!(ov.role.as_deref(), Some("리뷰어"));
        assert_eq!(ov.style.as_deref(), Some("malang"));
        assert_eq!(ov.state.as_deref(), Some("run"));
        assert_eq!(ov.silhouette, Some(3));
        assert_eq!(editor_fields_from_override(Some(&ov), None, CharStyle::Mongle), fields);

        // Keyring also keeps a valid silhouette, while out-of-range pins are stripped.
        let keyring_ok = build_character_override(2, 0, Some(CharStyle::Keyring), CharState::Done, Some(7), CharStyle::Mongle);
        assert_eq!(keyring_ok.silhouette, Some(7));
        let keyring_oob = build_character_override(2, 0, Some(CharStyle::Keyring), CharState::Done, Some(SILHOUETTES.len()), CharStyle::Mongle);
        assert_eq!(keyring_oob.silhouette, None);

        // Non-blob styles (mongle, crew, pocket, cream) always strip silhouette on build and load.
        for s in [CharStyle::Mongle, CharStyle::Crew, CharStyle::Pocket, CharStyle::Cream] {
            let built = build_character_override(0, 1, Some(s), CharState::Idle, Some(2), CharStyle::Malang);
            assert_eq!(built.silhouette, None, "{s:?} must not emit a silhouette pin");
            let raw = crate::core::wire::CharacterOverride {
                style: Some(s.id().to_string()),
                silhouette: Some(2),
                ..Default::default()
            };
            assert_eq!(editor_fields_from_override(Some(&raw), None, CharStyle::Malang).pin, None);
            let applied = apply_character_override(spec(CharStyle::Malang, "ember-리더", "claude"), "ember", Some(&raw));
            assert_eq!(applied.pin, None);
        }

        // Switching to a member without an override resets to that member's defaults.
        let member = real_member("ember-구현", false, LauncherStatus::Running);
        let reset = editor_fields_from_override(None, Some(&member), CharStyle::Crew);
        assert_eq!(reset, EditorFields { harness_idx: 1, role_idx: 1, style: None, state: CharState::Run, pin: None });
    }

    #[test]
    fn fr_l22_override_maps_prefer_server_and_track_save_or_reset() {
        let mut device = std::collections::BTreeMap::new();
        let dev_ov = build_character_override(0, 0, Some(CharStyle::Crew), CharState::Idle, None, CharStyle::Mongle);
        device.insert("ember-리더".to_string(), dev_ov.clone());
        let empty = std::collections::BTreeMap::new();
        assert_eq!(effective_character_overrides(None, Some(&device)), device);
        assert_eq!(effective_character_overrides(Some(&empty), Some(&device)), device);

        let mut server = std::collections::BTreeMap::new();
        let srv_ov = build_character_override(2, 3, Some(CharStyle::Malang), CharState::Wait, Some(4), CharStyle::Mongle);
        server.insert("ember-리더".to_string(), srv_ov.clone());
        assert_eq!(effective_character_overrides(Some(&server), Some(&device)), server);

        assert!(!editor_save_needed("ember-리더", &srv_ov, &server));
        assert!(editor_save_needed("ember-리더", &dev_ov, &server));
        assert!(!editor_save_needed("   ", &dev_ov, &server));
        assert!(!editor_save_needed("bad\nname", &dev_ov, &server));

        let saved = updated_character_overrides(&server, "ember-구현", Some(dev_ov.clone()));
        assert_eq!(saved.get("ember-리더"), Some(&Some(srv_ov.clone())));
        assert_eq!(saved.get("ember-구현"), Some(&Some(dev_ov)));
        let cleared = updated_character_overrides(&server, "ember-리더", None);
        assert!(!cleared.contains_key("ember-리더"));
    }
}
