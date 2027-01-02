//! The Home screen (FR-L11, FR-L15, FR-L16, FR-L23, `docs/DESIGN.md` section 6.1): a chat-first
//! top (greeting, the large composer, project, model, mode and computer chips, suggestion
//! chips) and the dashboard, which a pull from the top or the app bar's mark opens over the page
//! (FR-L39, `ui::dash_pull`).
//!
//! The decisions are plain functions and types in the first half of this file, unit-tested
//! without a renderer. The components in the second half only hand them to dioxus-compose.
//!
//! Only numbers the client or the server holds are shown: tokens, per-member turns and the
//! approval wait come from the server's usage answers (FR-U7, FR-U7a, FR-L23.2), and a tile
//! whose answer is loading, failed or empty says so, never an estimate.

use crate::app::ui::usage::Load;
use crate::core::api::{MemberUsageRow, MembersUsage, UsageSummary};
use crate::core::wire::DailyUsage;
use crate::core::state::{LauncherStatus, Reachability, State};

use crate::app::model;

/// What a row says while what it stands for is not offered yet (a harness or an integration
/// the server does not serve).
pub const UNAVAILABLE: &str = "준비 중입니다";

/// The built-in project that holds Home chats by default (FR-L13).
pub const DEFAULT_PROJECT: &str = "기본 프로젝트";


/// A local file reference staged for the next Home message. No file data is uploaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComposerAttachment {
    pub path: String,
    pub name: String,
}

pub const ATTACH_EMPTY: &str = "파일 경로를 입력해 주세요";
pub const ATTACH_INVALID: &str = "파일 경로를 읽을 수 없습니다";
/// The title of the file dialog 첨부 opens.
pub const ATTACH_DIALOG_TITLE: &str = "첨부할 파일 선택";
pub const ATTACH_HINT: &str = "파일 경로가 메시지에 포함됩니다. 파일 내용은 전송되지 않습니다";

pub fn stage_attachment(items: &mut Vec<ComposerAttachment>, input: &str) -> Result<(), &'static str> {
    let path = input.trim();
    if path.is_empty() { return Err(ATTACH_EMPTY); }
    let p = std::path::Path::new(path);
    if !p.is_absolute() || !p.is_file() || std::fs::File::open(p).is_err() {
        return Err(ATTACH_INVALID);
    }
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or(ATTACH_INVALID)?;
    if !items.iter().any(|item| item.path == path) {
        items.push(ComposerAttachment { path: path.to_string(), name });
    }
    Ok(())
}

/// Stages every file a file dialog answered with. The first one that cannot be read is the error;
/// the others are staged all the same.
pub fn stage_attachments(items: &mut Vec<ComposerAttachment>, paths: &[String]) -> Result<(), &'static str> {
    paths.iter().fold(Ok(()), |all, path| all.and(stage_attachment(items, path)))
}

pub fn attachment_message(message: &str, items: &[ComposerAttachment]) -> String {
    if items.is_empty() { return message.to_string(); }
    let paths = items.iter().map(|item| format!("- {}", item.path)).collect::<Vec<_>>().join("\n");
    format!("{}\n\n첨부 파일 경로:\n{}", message.trim(), paths).trim().to_string()
}

pub const GREETING: &str = "무엇을 도와줄까요?";
pub const COMPOSER_PLACEHOLDER: &str =
    "무엇이든 물어보세요. 새 대화는 고른 프로젝트의 팀원이 됩니다.";

// ---------------------------------------------------------------------------------------------
// Harnesses, models and modes (FR-L15, FR-L16)
// ---------------------------------------------------------------------------------------------

/// The harnesses the pickers offer. The server's agent kind is [`Harness::kind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Harness {
    ClaudeCode,
    Codex,
    Gemini,
}

impl Harness {
    pub const ALL: [Harness; 3] = [Harness::ClaudeCode, Harness::Codex, Harness::Gemini];

    /// The agent kind `POST /sessions` takes.
    /// Gemini CLI is not Antigravity (`agy`). The server has no Gemini kind yet (a Gemini CLI
    /// agent would be a configured ACP agent), so `gemini` is never sent: [`harness_block`]
    /// disables the Gemini row with "준비 중입니다".
    pub fn kind(self) -> &'static str {
        match self {
            Harness::ClaudeCode => "claude-code",
            Harness::Codex => "codex",
            Harness::Gemini => "gemini",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Harness::ClaudeCode => "Claude Code",
            Harness::Codex => "Codex",
            Harness::Gemini => "Gemini",
        }
    }

    pub fn from_kind(kind: &str) -> Option<Harness> {
        Harness::ALL.into_iter().find(|h| h.kind() == kind)
    }

    /// Whether the harness has an effort setting (Gemini has none: one row per model).
    pub fn has_effort(self) -> bool {
        !matches!(self, Harness::Gemini)
    }
}

/// The permission modes (`docs/DESIGN.md` 4.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PermMode {
    /// Every tool call asks.
    Ask,
    /// File edits are approved, commands still ask.
    Edits,
    /// Everything is approved (FR-A5 approve-all).
    Bypass,
    /// Plan only, no changes.
    Plan,
}

impl PermMode {
    pub fn key(self) -> &'static str {
        match self {
            PermMode::Ask => "ask",
            PermMode::Edits => "edits",
            PermMode::Bypass => "bypass",
            PermMode::Plan => "plan",
        }
    }

    pub fn from_key(key: &str) -> Option<PermMode> {
        match key {
            "ask" => Some(PermMode::Ask),
            "edits" => Some(PermMode::Edits),
            "bypass" => Some(PermMode::Bypass),
            "plan" => Some(PermMode::Plan),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            PermMode::Ask => "명령마다 확인",
            PermMode::Edits => "자동 승인(편집만)",
            PermMode::Bypass => "바이패스(모두 허용)",
            PermMode::Plan => "계획 모드",
        }
    }

    /// The one-line description under the row title (copied from mockup v8, `data.js` modes).
    pub fn description(self) -> &'static str {
        match self {
            PermMode::Ask => "파일을 고치거나 명령을 실행하기 전에 매번 묻습니다",
            PermMode::Edits => "파일 편집은 바로 하고, 명령은 실행 전에 묻습니다",
            PermMode::Bypass => "묻지 않고 모두 실행합니다. 믿을 수 있는 환경에서만 쓰세요",
            PermMode::Plan => "읽기만 하고 계획을 세운 뒤 승인을 기다립니다",
        }
    }

    /// Bypass is drawn in the warning colour so it is never chosen by accident.
    pub fn is_bypass(self) -> bool {
        self == PermMode::Bypass
    }
}

/// The modes a harness supports, in menu order (mockup v8: ask, edits, bypass, plan).
/// [provisional] until each CLI is verified (FR-L16): Claude Code has the four, Codex and
/// Gemini three.
pub fn modes_for(h: Harness) -> &'static [PermMode] {
    match h {
        Harness::ClaudeCode => &[
            PermMode::Ask,
            PermMode::Edits,
            PermMode::Bypass,
            PermMode::Plan,
        ],
        Harness::Codex | Harness::Gemini => &[PermMode::Ask, PermMode::Edits, PermMode::Bypass],
    }
}

/// One row of the permission picker (FR-L16).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModeRow {
    pub mode: PermMode,
    pub title: &'static str,
    pub description: &'static str,
    /// Drawn with the red shield (bypass).
    pub danger: bool,
    /// The row of the current mode, drawn with a check mark.
    pub chosen: bool,
}

/// The header of the permission picker: "권한 모드 · Claude Code".
pub fn mode_header(h: Harness) -> String {
    format!("권한 모드 \u{b7} {}", h.label())
}

/// The title of the bypass row while it waits for the second tap.
pub const BYPASS_CONFIRM_TITLE: &str = "다시 눌러 바이패스 적용";
/// The description of the bypass row while it waits for the second tap.
pub const BYPASS_CONFIRM_TEXT: &str = "한 번 더 누르면 모든 작업을 묻지 않고 실행합니다";

/// The rows of the permission picker for a harness, in menu order, with `current` marked.
pub fn mode_picker_rows(h: Harness, current: PermMode) -> Vec<ModeRow> {
    mode_picker_rows_pending(h, current, None)
}

/// [`mode_picker_rows`] with the mode that waits for its confirming tap: that row (only bypass
/// ever waits) says so in its title and description.
pub fn mode_picker_rows_pending(h: Harness, current: PermMode, pending: Option<PermMode>) -> Vec<ModeRow> {
    modes_for(h)
        .iter()
        .map(|m| {
            let confirming = pending == Some(*m) && m.is_bypass();
            ModeRow {
                mode: *m,
                title: if confirming { BYPASS_CONFIRM_TITLE } else { m.label() },
                description: if confirming { BYPASS_CONFIRM_TEXT } else { m.description() },
                danger: m.is_bypass(),
                chosen: *m == current,
            }
        })
        .collect()
}

/// A mode waiting for its confirming tap: the mode and the time (ms) of the first tap.
pub type ModePending = Option<(PermMode, i64)>;

/// A tap on a mode row at `now` ms (FR-L16): `(pending, applied)`. Bypass is applied only by a
/// second tap on the row that is already waiting and only `AMEND_CONFIRM_DELAY_MS` after the
/// first, so a fast double tap cannot skip the question (the rule of #424); an earlier second
/// tap keeps waiting. Any other row applies at once and clears the wait. Tapping the mode that
/// is already current applies nothing new and needs no confirmation.
pub fn mode_tap(current: PermMode, pending: ModePending, tapped: PermMode, now: i64) -> (ModePending, Option<PermMode>) {
    if !tapped.is_bypass() || tapped == current {
        return (None, Some(tapped));
    }
    match pending {
        Some((m, at)) if m == tapped => {
            if now - at >= crate::app::ui::vcs::AMEND_CONFIRM_DELAY_MS {
                (None, Some(tapped))
            } else {
                (pending, None)
            }
        }
        _ => (Some((tapped, now)), None),
    }
}

/// Pointing at another row withdraws the confirmation.
pub fn mode_hover(pending: ModePending, hovered: PermMode) -> ModePending {
    pending.filter(|(p, _)| *p == hovered)
}

/// Width of the shell's navigation at a window width, by the layout that width asks for.
pub fn nav_width_for(window_dp: f32) -> f32 {
    use crate::app::ui::shell::{nav_mode, ShellMode};
    match nav_mode(window_dp, false) {
        ShellMode::BottomTabs => 0.0,
        ShellMode::Rail => crate::app::ui::theme::RAIL_W,
        ShellMode::Sidebar => crate::app::ui::theme::SIDE_W,
    }
}

/// The width a popover gets: what it wants, but never more than the window leaves beside the
/// navigation, less a 24 dp margin (and not below 280). The toolkit keeps a popup's start
/// edge inside the window, so a popover that fits never crosses the window's edge.
pub fn popover_width(want: f32, window_dp: f32) -> f32 {
    want.min(window_dp - nav_width_for(window_dp) - 24.0).max(280.0)
}

/// The model popover's height (#849, mockup `.mp-pop{max-height:calc(100vh - 16px)}`): 480 dp,
/// about seven 56 dp rows under the search as the mockup shows, never more than the window less
/// 16, and not below 240 so the search and a few rows always show. The height is fixed because
/// the toolkit cannot size the popover to a scrolling list's content (see `cr/home.rs`
/// `model_body`).
///
/// It is also no taller than the room under the composer card, so the toolkit does not move it
/// up over the chips: with an empty prompt the card ends a tenth of the window plus 306 dp down
/// (397 at 900 high, 386 at 800, captures of 2026-11-15), and the popover starts 8 below and
/// stops 8 above the window's edge. At 800 high the full 480 covered the chip line.
pub fn model_popover_height(window_h_dp: f32) -> f32 {
    let below = window_h_dp * 0.9 - MODEL_POPOVER_TOP_REST;
    MODEL_POPOVER_HEIGHT.min(window_h_dp - 16.0).min(below).max(240.0)
}

/// What is above and below the model popover besides the hero's tenth of the window: the 306 dp
/// to the composer card's bottom, the 8 dp gap and 8 dp to the window's edge.
const MODEL_POPOVER_TOP_REST: f32 = 322.0;

pub const MODEL_POPOVER_HEIGHT: f32 = 480.0;

/// The composer's chips in order: project, computer, model, mode (FR-L42, mockup).
pub const CHIP_COUNT: usize = 4;
/// The most text (composer pixels, [`composer_text_px`]) each chip shows: project 170, computer
/// 150, model 160 ("Opus 5.5 · 높음", the harness name is not in the chip), mode 140.
pub const CHIP_TEXT_CAPS: [f32; CHIP_COUNT] = [170.0, 150.0, 160.0, 140.0];
/// The least text each chip keeps when a line is very narrow: project and computer four Korean
/// glyphs and an ellipsis, model and mode enough for "Claud...".
pub const CHIP_TEXT_MINS: [f32; CHIP_COUNT] = [54.0, 54.0, 40.0, 40.0];
/// What each chip is wide besides its text (mockup `.pickchip`: padding 12, a 16 glyph and the
/// 8 gap, padding 12; the model and mode pickers add an 8 gap and the 14 chevron). The project
/// and computer chips are the mockup's `select.pickchip`, which has no chevron (#573). The
/// earlier single estimate of 50 was 20 short for a chevron chip, so a line that "fitted" ran
/// under the send button.
pub const CHIP_FRAMES: [f32; CHIP_COUNT] = [48.0, 48.0, 70.0, 70.0];
const CHIP_GAP: f32 = 6.0;
/// How much wider than the estimate a line of chips may really be (#573): the chips keep their
/// own widths only when the estimate fits with this to spare. Past it the toolkit shares the
/// line and cuts the labels by their measured widths ([`ChipLine::Shared`]), so an estimate that
/// is a little off costs a few dp of slack inside a chip, never a clipped chip.
pub const CHIP_ESTIMATE_SLACK: f32 = 1.04;

/// A label's width at the composer's chip font (13 dp, weight 500), measured on the 1440
/// captures of 2026-11-14 (`.scratch/ui-audit-r8/app/home-default-1440-light.png`: "기본 프로…"
/// 59 dp, "명령마다 …" 59, "Claude Code · Opus 5.5…" 157, "이 컴…" 37): a Korean glyph 12, a space
/// 3.5, a capital 9, a small letter 7.3, a digit 8, the middle dot 5, other ASCII punctuation
/// 4.5 and the ellipsis 9. The estimate before #573 counted 13.5 for a Korean glyph and for the
/// ellipsis and 6.8 for a space, about 25 % over for a Korean label, which cut labels that had
/// room. The send sheet's estimate (`files::chip_text_px`, 16 and 9) is deliberately more
/// pessimistic and stays as it is.
pub fn composer_text_px(text: &str) -> f32 {
    text.chars()
        .map(|c| match c {
            ' ' => 3.5,
            '\u{b7}' => 5.0,
            '\u{2026}' => 9.0,
            c if c.is_ascii_digit() => 8.0,
            c if c.is_ascii_uppercase() => 9.0,
            c if c.is_ascii_lowercase() => 7.3,
            c if c.is_ascii() => 4.5,
            _ => 12.0,
        })
        .sum()
}

/// `text` cut with an ellipsis so [`composer_text_px`] stays within `max_px`.
pub fn composer_fit_text(text: &str, max_px: f32) -> String {
    if composer_text_px(text) <= max_px {
        return text.to_string();
    }
    let mut out = String::new();
    for c in text.chars() {
        let next = format!("{out}{c}\u{2026}");
        if composer_text_px(&next) > max_px {
            break;
        }
        out.push(c);
    }
    out.push('\u{2026}');
    out
}

/// The width the chips may use in a composer card `composer_w` wide: less its 16 padding either
/// side, the 36 dp add and send buttons and the gaps between them.
pub fn composer_chips_avail(composer_w: f32) -> f32 {
    composer_w - 32.0 - 72.0 - 2.0 * CHIP_GAP
}

/// The text width each chip may use (project, model, mode, computer): its cap, or what a whole
/// line leaves beside the chip's own frame if that is less, never below the minimum.
pub fn composer_chip_budget(composer_w: f32) -> [f32; CHIP_COUNT] {
    let avail = composer_chips_avail(composer_w);
    std::array::from_fn(|i| CHIP_TEXT_CAPS[i].min(avail - CHIP_FRAMES[i]).max(CHIP_TEXT_MINS[i]))
}

/// The chip labels as handed to the toolkit on a composer card `composer_w` wide: each label up
/// to its cap ([`composer_chip_budget`], the mockup's `max-width` on a chip), cut by the
/// estimate. Nothing else is cut here: when the four chips do not fit one line the toolkit
/// shares the line and cuts by the measured widths ([`composer_chip_line`], #573).
pub fn composer_chip_fit(texts: &[String; CHIP_COUNT], composer_w: f32) -> [String; CHIP_COUNT] {
    let budget = composer_chip_budget(composer_w);
    std::array::from_fn(|i| composer_fit_text(&texts[i], budget[i]))
}

/// How the four composer chips share a card wider than 560 dp (#573).
#[derive(Debug, Clone, PartialEq)]
pub enum ChipLine {
    /// The labels fit with room to spare: one line, every chip as wide as its content.
    Natural,
    /// One line that the chips share in proportion to these weights (each chip's frame plus
    /// its label's part of the room the frames leave), each label cut with an ellipsis by the
    /// toolkit's own measure. This is the
    /// mockup's row (`.hm-sel`, `.hm-pick`: `flex:0 1 auto;min-width:0`), where every chip
    /// shrinks in proportion to its width.
    Shared([f32; CHIP_COUNT]),
    /// Not even the minimums fit one line: the chips by index per line.
    Wrapped(Vec<Vec<usize>>),
}

/// The line the chips with these (already capped) labels take on a card `composer_w` wide.
///
/// The estimate only chooses between the three shapes. It no longer cuts a label that the line
/// has room for, which is what #573 reported: at 1440 the card is 718 dp, the chips have 604,
/// and the whole demo labels need about 639, so the line is shared and each label loses a glyph
/// or two to the ellipsis, as the mockup's own render does.
pub fn composer_chip_line(texts: &[String; CHIP_COUNT], composer_w: f32) -> ChipLine {
    let avail = composer_chips_avail(composer_w);
    let gaps = (CHIP_COUNT as f32 - 1.0) * CHIP_GAP;
    let full: [f32; CHIP_COUNT] = std::array::from_fn(|i| composer_chip_width(i, &texts[i]));
    if (full.iter().sum::<f32>() + gaps) * CHIP_ESTIMATE_SLACK <= avail {
        return ChipLine::Natural;
    }
    let least: f32 = (0..CHIP_COUNT).map(|i| CHIP_FRAMES[i] + composer_text_px(&texts[i]).min(CHIP_TEXT_MINS[i])).sum();
    if least + gaps <= avail {
        // Only the labels shrink: each chip keeps its frame (glyph, chevron, padding) and its
        // label takes its part of what the frames leave. Sharing the whole width instead left
        // the short computer label 14 dp at a 700 dp window, too little for one glyph and the
        // ellipsis, so the chip was drawn empty (capture home-default-700, 2026-11-15).
        let frames: f32 = CHIP_FRAMES.iter().sum();
        let labels: f32 = (0..CHIP_COUNT).map(|i| full[i] - CHIP_FRAMES[i]).sum();
        let k = ((avail - gaps - frames) / labels.max(1.0)).clamp(0.0, 1.0);
        return ChipLine::Shared(std::array::from_fn(|i| CHIP_FRAMES[i] + (full[i] - CHIP_FRAMES[i]) * k));
    }
    ChipLine::Wrapped(composer_chip_rows(&full, composer_w))
}

/// The chips (by index) per line, `widths` being each chip's full width: a line breaks when the
/// next chip would not fit, so a narrow card shows two lines of chips instead of dropping any.
pub fn composer_chip_rows(widths: &[f32], composer_w: f32) -> Vec<Vec<usize>> {
    crate::app::ui::files::chip_rows(widths, CHIP_GAP, composer_chips_avail(composer_w))
}

/// Chip `i`'s full width for `text` (its frame and the text).
pub fn composer_chip_width(i: usize, text: &str) -> f32 {
    CHIP_FRAMES[i] + composer_text_px(text)
}

pub fn default_mode(_h: Harness) -> PermMode {
    PermMode::Ask
}

/// The mode after the harness changed: kept when the new harness supports it, else the new
/// harness's default (FR-L16).
pub fn mode_after_harness_change(h: Harness, current: PermMode) -> PermMode {
    if modes_for(h).contains(&current) {
        current
    } else {
        default_mode(h)
    }
}

/// One selectable row of the model picker: a model and one effort.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelOption {
    pub harness: Harness,
    /// The id handed to the agent (`NewSession.model`).
    pub model: &'static str,
    pub name: &'static str,
    pub effort: Option<&'static str>,
}

impl ModelOption {
    /// The model `POST /sessions` gets: `None` for the agent's own default row.
    pub fn model_id(&self) -> Option<String> {
        Some(self.model.to_string()).filter(|m| !m.is_empty())
    }

    /// "Opus 5.5 (높음)", the row title; a harness without effort shows the name alone.
    pub fn row_title(&self) -> String {
        match self.effort {
            Some(e) => format!("{} ({})", self.name, effort_name(e)),
            None => self.name.to_string(),
        }
    }

    /// "Opus 5.5 · 높음", the composer's chip text: the model and its effort, without the
    /// harness name (FR-L42). The settings pickers keep the harness name ([`Self::full_label`]).
    pub fn chip_label(&self) -> String {
        match self.effort {
            Some(e) => format!("{} · {}", self.name, effort_name(e)),
            None => self.name.to_string(),
        }
    }

    /// "Claude Code · Opus 5.5 · 높음", with the harness name, for the settings pickers.
    pub fn full_label(&self) -> String {
        match self.effort {
            Some(e) => format!("{} · {} · {}", self.harness.label(), self.name, effort_name(e)),
            None => format!("{} · {}", self.harness.label(), self.name),
        }
    }
}

// The model list comes from the server (`GET /api/agents/models`, FR-L20e). Rows stay `Copy`
// (`&'static str`), so the strings of a list are interned once: the set is bounded by the
// models the server ever named.

/// One model of the server's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogModel {
    pub model: &'static str,
    pub name: &'static str,
    /// The Ember efforts it takes, highest first; empty when the harness has none.
    pub efforts: &'static [&'static str],
    pub default_effort: Option<&'static str>,
}

/// The models of every harness the pickers offer, from the server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Catalog {
    pub models: Vec<(Harness, Vec<CatalogModel>)>,
}

fn intern(s: &str) -> &'static str {
    static SEEN: std::sync::Mutex<Option<std::collections::HashSet<&'static str>>> = std::sync::Mutex::new(None);
    let mut g = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let set = g.get_or_insert_with(Default::default);
    if let Some(x) = set.get(s) {
        return x;
    }
    let leaked: &'static str = Box::leak(s.to_string().into_boxed_str());
    set.insert(leaked);
    leaked
}

fn intern_efforts(list: &[String]) -> &'static [&'static str] {
    static SEEN: std::sync::Mutex<Vec<&'static [&'static str]>> = std::sync::Mutex::new(Vec::new());
    let wanted: Vec<&'static str> = list
        .iter()
        .filter_map(|e| EFFORTS.iter().copied().find(|x| *x == e.as_str()))
        .collect();
    let mut g = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(x) = g.iter().find(|x| **x == wanted.as_slice()) {
        return x;
    }
    let leaked: &'static [&'static str] = Box::leak(wanted.into_boxed_slice());
    g.push(leaked);
    leaked
}

/// The catalog of `GET /api/agents/models` (FR-L20e): each picker harness with the models its
/// server agent reported, in the server's order. A harness the server does not offer has none.
pub fn catalog_from_server(agents: &[crate::core::api::AgentModels]) -> Catalog {
    let models = Harness::ALL
        .into_iter()
        .map(|h| {
            let list = agents
                .iter()
                .find(|a| a.agent == h.kind())
                .map(|a| {
                    a.models
                        .iter()
                        .filter(|m| !m.id.trim().is_empty())
                        .map(|m| {
                            let efforts = intern_efforts(&m.efforts);
                            CatalogModel {
                                model: intern(&m.id),
                                name: intern(if m.name.trim().is_empty() { &m.id } else { &m.name }),
                                efforts,
                                default_effort: m
                                    .default_effort
                                    .as_deref()
                                    .and_then(|d| efforts.iter().copied().find(|e| *e == d))
                                    .or(efforts.first().copied()),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            (h, list)
        })
        .collect();
    Catalog { models }
}

fn catalog_cell() -> &'static std::sync::RwLock<Catalog> {
    static CELL: std::sync::OnceLock<std::sync::RwLock<Catalog>> = std::sync::OnceLock::new();
    CELL.get_or_init(|| std::sync::RwLock::new(initial_catalog()))
}

/// Nothing until the server answers.
#[cfg(not(test))]
fn initial_catalog() -> Catalog {
    Catalog::default()
}

/// Unit tests read one fixed catalog, the demo's.
#[cfg(test)]
fn initial_catalog() -> Catalog {
    test_catalog()
}

/// The demo's list (`crate::app::demo::agent_models`), so tests and the demo read the same rows.
#[cfg(test)]
pub fn test_catalog() -> Catalog {
    catalog_from_server(&crate::app::demo::agent_models())
}

/// Replace the catalog with the server's answer (on refresh).
pub fn install_catalog(c: Catalog) {
    *catalog_cell().write().unwrap_or_else(|e| e.into_inner()) = c;
}

/// The models of `h` the server reported; empty until it answered or when it lists none.
pub fn models_of(h: Harness) -> Vec<CatalogModel> {
    catalog_cell()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .models
        .iter()
        .find(|(x, _)| *x == h)
        .map(|(_, m)| m.clone())
        .unwrap_or_default()
}

/// The row of a harness whose server lists no model: the agent's own default model, sent as no
/// model at all ([`ModelOption::model_id`]).
pub const OWN_DEFAULT_MODEL: &str = "기본 모델";

/// The efforts of a harness that has them, highest first, as the mockup lists them (높음, 보통,
/// 낮음; review 2026-11-14 K2, #849), so the default 높음 row is the first row.
pub const EFFORTS: [&str; 3] = ["High", "Medium", "Low"];

/// The Korean name of an effort, as in mockup v8 (낮음, 보통, 높음). The English key stays the
/// id handed to the agent and kept in settings; only what the user reads is Korean (FR-L15).
/// An unknown key is shown as it is.
pub fn effort_name(key: &str) -> &str {
    match key {
        "Low" => "낮음",
        "Medium" => "보통",
        "High" => "높음",
        other => other,
    }
}

/// Every row of the picker: harness by harness, model by model, one row per effort. A harness
/// without models has the one row of its own default model.
pub fn model_catalog() -> Vec<ModelOption> {
    let mut out = Vec::new();
    for h in Harness::ALL {
        let models = models_of(h);
        if models.is_empty() {
            out.push(own_default(h));
        }
        for m in models {
            if m.efforts.is_empty() {
                out.push(ModelOption { harness: h, model: m.model, name: m.name, effort: None });
            }
            for e in m.efforts.iter().copied() {
                out.push(ModelOption { harness: h, model: m.model, name: m.name, effort: Some(e) });
            }
        }
    }
    out
}

fn own_default(h: Harness) -> ModelOption {
    ModelOption { harness: h, model: "", name: OWN_DEFAULT_MODEL, effort: None }
}

/// The harness's default row: its first model (the server lists the default first) at that
/// model's default effort; the own-default row when the server lists none.
pub fn default_option(h: Harness) -> ModelOption {
    match models_of(h).first() {
        Some(m) => ModelOption { harness: h, model: m.model, name: m.name, effort: m.default_effort },
        None => own_default(h),
    }
}

/// The rows to list: one harness when the rail picked one, else every harness; a non-empty
/// query searches across every harness regardless of the rail (FR-L15). Matching ignores case
/// and looks at model name, harness name and effort.
pub fn filter_models(
    all: &[ModelOption],
    harness: Option<Harness>,
    query: &str,
) -> Vec<ModelOption> {
    let q = query.trim().to_lowercase();
    all.iter()
        .filter(|o| {
            if q.is_empty() {
                harness.is_none_or(|h| o.harness == h)
            } else {
                let hay = format!(
                    "{} {} {} {} {}",
                    o.name,
                    o.model,
                    o.harness.label(),
                    o.effort.unwrap_or(""),
                    o.effort.map(effort_name).unwrap_or("")
                )
                .to_lowercase();
                q.split_whitespace().all(|w| hay.contains(w))
            }
        })
        .copied()
        .collect()
}

/// "Ctrl+1" to "Ctrl+9" for the first nine visible rows, nothing after.
pub fn shortcut_label(row: usize) -> Option<String> {
    (row < 9).then(|| format!("Ctrl+{}", row + 1))
}

/// Why a harness cannot be used now: not installed on the main server, or its account hit a
/// limit. `None` when usable. `agents` is `(kind, installed)` from `GET /agents`; empty means
/// the server has not answered yet, which blocks nothing. `limited` lists the kinds whose
/// default account is limited (`GET /accounts`).
pub fn harness_block(
    h: Harness,
    agents: &[(String, bool)],
    limited: &[String],
) -> Option<&'static str> {
    if h == Harness::Gemini {
        return Some("준비 중입니다");
    }
    if !agents.is_empty() {
        let installed = agents.iter().any(|(k, i)| k == h.kind() && *i);
        if !installed {
            return Some("이 컴퓨터에 설치되어 있지 않습니다");
        }
    }
    if limited.iter().any(|k| k == h.kind()) {
        return Some("계정의 사용 한도에 도달했습니다");
    }
    None
}

/// The harness whose models the picker lists while nothing is typed (FR-L15, mockup v8
/// `.mp-rail`): the one the rail picked, else the chosen model's harness. The rail has one
/// entry per harness and no "all" entry; a search looks across every harness instead.
pub fn model_view(rail: Option<Harness>, current: Harness) -> Harness {
    rail.unwrap_or(current)
}

/// The row Enter in the search field takes (FR-L15, mockup `st.act`): with a query the first
/// match, else the chosen model's row, else the first row. `None` when nothing is listed.
pub fn model_active_row(rows: &[ModelOption], current: ModelOption, query: &str) -> Option<usize> {
    if rows.is_empty() {
        return None;
    }
    if !query.trim().is_empty() {
        return Some(0);
    }
    Some(rows.iter().position(|o| *o == current).unwrap_or(0))
}

/// What Enter in the model search field does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelEnter {
    /// Choose this row and close the picker.
    Choose(ModelOption),
    /// The active row cannot be chosen; say why and keep the picker open.
    Blocked(&'static str),
    /// Nothing is listed.
    Nothing,
}

/// Enter in the search field of the model picker (FR-L15 "Keyboard: Enter"): takes the active
/// row ([`model_active_row`]) unless its harness is blocked (`block`, as [`harness_block`]).
pub fn model_enter(
    rows: &[ModelOption],
    current: ModelOption,
    query: &str,
    block: impl Fn(Harness) -> Option<&'static str>,
) -> ModelEnter {
    let Some(i) = model_active_row(rows, current, query) else { return ModelEnter::Nothing };
    let o = rows[i];
    match block(o.harness) {
        Some(reason) => ModelEnter::Blocked(reason),
        None => ModelEnter::Choose(o),
    }
}

/// Choosing row `i` of the model picker by a tap, Enter or `Ctrl+number`: the row, or why its
/// harness cannot be used (`block`, as [`harness_block`]), or nothing when there is no such row.
pub fn model_pick(rows: &[ModelOption], i: usize, block: impl Fn(Harness) -> Option<&'static str>) -> ModelEnter {
    match rows.get(i) {
        None => ModelEnter::Nothing,
        Some(o) => match block(o.harness) {
            Some(reason) => ModelEnter::Blocked(reason),
            None => ModelEnter::Choose(*o),
        },
    }
}

/// What a key pressed in the model picker's search does (FR-L15, mockup `core.js` `onKey`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelKey {
    /// The active row (`.mp-row.act`) moves here.
    Move(usize),
    /// This row is chosen, as a tap on it.
    Pick(usize),
    /// The key is the field's own.
    Nothing,
}

/// A key in the model search (#574): the arrows move the active row and stop at the ends, Home
/// and End jump to them while nothing is typed (with a query they stay the text's), and
/// `Ctrl+1` to `Ctrl+9` choose the row whose key cap says so. `key` is the DOM key name and
/// `code` the USB HID usage, which names the digit when Ctrl changed the key's text.
pub fn model_key(key: &str, code: u32, ctrl: bool, rows: usize, active: Option<usize>, query_empty: bool) -> ModelKey {
    if rows == 0 {
        return ModelKey::Nothing;
    }
    if ctrl {
        let by_text = match key.as_bytes() {
            [d @ b'1'..=b'9'] => Some((d - b'1') as usize),
            _ => None,
        };
        // HID 0x1E is the 1 key and 0x26 the 9 key.
        let by_code = (0x1E..=0x26).contains(&code).then(|| (code - 0x1E) as usize);
        return match by_text.or(by_code) {
            Some(i) if i < rows => ModelKey::Pick(i),
            _ => ModelKey::Nothing,
        };
    }
    let last = rows - 1;
    let at = active.unwrap_or(0).min(last);
    match key {
        "ArrowDown" => ModelKey::Move((at + 1).min(last)),
        "ArrowUp" => ModelKey::Move(at.saturating_sub(1)),
        "Home" if query_empty => ModelKey::Move(0),
        "End" if query_empty => ModelKey::Move(last),
        _ => ModelKey::Nothing,
    }
}

/// The model sheet's height at 560 and below (mockup `.mp-pop{max-height:80vh}`): the popover's
/// 480, never more than four fifths of the window and not below 240.
pub fn model_sheet_height(window_h_dp: f32) -> f32 {
    MODEL_POPOVER_HEIGHT.min(window_h_dp * 0.8).max(240.0)
}

/// How far below its chip a composer picker opens so that it sits 8 dp below the composer card
/// (review r8, mockup `core.js` `place()`: `ar.bottom+8` of the enclosing `.bigcomposer`): the 8,
/// the card's bottom padding and the 2 dp a 32 dp chip ends above the bottom of its 36 dp row.
pub fn composer_pop_offset(card_pad: f32) -> f32 {
    8.0 + card_pad + (36.0 - crate::app::ui::theme::H_CTL) / 2.0
}

/// The second line of a model row (mockup `.mp-h`): the harness, then the reason the row cannot
/// be chosen. No profile name: profiles (FR-L17) are not built, so none is shown or invented.
pub fn model_row_detail(o: &ModelOption, block: Option<&str>) -> String {
    match block {
        Some(reason) => format!("{} \u{b7} {}", o.harness.label(), reason),
        None => o.harness.label().to_string(),
    }
}

// ---------------------------------------------------------------------------------------------
// The composer's choices (FR-L11)
// ---------------------------------------------------------------------------------------------

/// What the chips hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub project: String,
    pub option: ModelOption,
    pub mode: PermMode,
    /// Computer id; `None` is the main server.
    pub computer: Option<String>,
    /// 지식 or 에이전트 for a conversation started from here (FR-S19, FR-L42): 지식 at first,
    /// one press of the toggle switches it.
    pub chat_mode: crate::core::wire::ChatMode,
}

impl Selection {
    /// The first view: 기본 프로젝트, Claude Code's default, ask mode, the main server.
    pub fn initial() -> Selection {
        Selection {
            project: DEFAULT_PROJECT.to_string(),
            option: default_option(Harness::ClaudeCode),
            mode: default_mode(Harness::ClaudeCode),
            computer: None,
            chat_mode: crate::core::wire::ChatMode::Knowledge,
        }
    }

    /// Like [`Selection::initial`], applying any global new-member defaults (`새 팀원 기본값`, FR-L20, #481, #670).
    pub fn initial_with_defaults(defaults: &crate::core::api::AgentDefaults) -> Selection {
        let mut sel = Selection::initial();
        let harness = defaults
            .agent
            .as_deref()
            .and_then(Harness::from_kind)
            .unwrap_or(sel.option.harness);
        sel = sel.with_harness(harness);
        if let Some(model_id) = defaults.model.as_deref() {
            let want_effort = defaults.effort.as_deref().or(sel.option.effort);
            let cat = model_catalog();
            if let Some(found) = cat
                .iter()
                .find(|o| o.harness == harness && o.model == model_id && o.effort == want_effort)
                .or_else(|| cat.iter().find(|o| o.harness == harness && o.model == model_id))
            {
                sel = sel.with_option(*found);
            }
        } else if let Some(effort) = defaults.effort.as_deref() {
            let cat = model_catalog();
            if let Some(found) = cat.iter().find(|o| {
                o.harness == harness && o.model == sel.option.model && o.effort == Some(effort)
            }) {
                sel = sel.with_option(*found);
            }
        }
        if let Some(mode) = defaults.mode.as_deref().and_then(PermMode::from_key) {
            sel = sel.with_mode(mode);
        }
        sel
    }

    /// Choosing a row of the picker. A changed harness moves the mode chip to that harness
    /// (FR-L16); the same harness keeps the mode.
    pub fn with_option(&self, option: ModelOption) -> Selection {
        Selection {
            mode: mode_after_harness_change(option.harness, self.mode),
            option,
            ..self.clone()
        }
    }

    /// Choosing another harness resets model and effort to its defaults (FR-L15).
    pub fn with_harness(&self, h: Harness) -> Selection {
        if h == self.option.harness {
            return self.clone();
        }
        self.with_option(default_option(h))
    }

    /// Choosing 지식 or 에이전트 (FR-L42).
    pub fn with_chat_mode(&self, chat_mode: crate::core::wire::ChatMode) -> Selection {
        Selection { chat_mode, ..self.clone() }
    }

    pub fn with_mode(&self, mode: PermMode) -> Selection {
        if modes_for(self.option.harness).contains(&mode) {
            Selection {
                mode,
                ..self.clone()
            }
        } else {
            self.clone()
        }
    }
}

/// The project chip's options: 기본 프로젝트 first, then the existing projects (most recent
/// first as given), without duplicates.
pub fn project_options(existing: &[String]) -> Vec<String> {
    let mut out = vec![DEFAULT_PROJECT.to_string()];
    for p in existing {
        if !out.contains(p) {
            out.push(p.clone());
        }
    }
    out
}

/// The computer chip's text: the computer's name, or 이 서버 for the main server.
pub fn computer_chip_text(selected: Option<&str>, computers: &[(String, String)]) -> String {
    selected
        .and_then(|id| computers.iter().find(|(cid, _)| cid == id))
        .map(|(_, name)| name.clone())
        .unwrap_or_else(|| "이 서버".to_string())
}

/// A suggestion chip fills the composer with its text, replacing a draft.
pub const SUGGESTIONS: [&str; 3] = [
    "develop CI 실패 요약해줘",
    "열린 PR 리뷰해줘",
    "이번 주 사용량 정리해줘",
];

pub fn apply_suggestion(_draft: &str, suggestion: &str) -> String {
    suggestion.to_string()
}

/// Window width (dp) breakpoint for [`split_chip_rows`] and [`suggestion_lines`]. The Home
/// composer itself now wraps chips by measured width via [`composer_chip_line`].
pub const CHIP_WRAP_WIDTH: f32 = 1100.0;

pub fn split_chip_rows(width_dp: f32) -> bool {
    width_dp < CHIP_WRAP_WIDTH
}

/// The suggestion chips as lines: all on one line when wide, one chip per line when narrow, so
/// none scrolls out of view.
pub fn suggestion_lines<'a>(all: &[&'a str], width_dp: f32) -> Vec<Vec<&'a str>> {
    if split_chip_rows(width_dp) {
        all.iter().map(|t| vec![*t]).collect()
    } else {
        vec![all.to_vec()]
    }
}

/// Whether send does anything: some text, and no create already running.
pub fn can_send(message: &str, busy: bool) -> bool {
    !busy && !message.trim().is_empty()
}

/// The folder a new session starts in. The server needs one (`NewSession.cwd`) and Home has
/// no folder field, so the order is: what was last used in the project, the project's latest
/// session, then the latest session anywhere. `None` means Home cannot decide and the new-session
/// dialog takes over.
pub fn resolve_cwd(
    remembered: Option<&str>,
    latest_in_project: Option<&str>,
    latest_any: Option<&str>,
) -> Option<String> {
    [remembered, latest_in_project, latest_any]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(str::to_string)
}

/// The session title taken from the first message.
pub fn title_from_message(text: &str) -> String {
    model::one_line(text, 40)
}


// ---------------------------------------------------------------------------------------------
// Dashboard (FR-L23)
// ---------------------------------------------------------------------------------------------

/// Session counts by what the user cares about, archived sessions left out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatusCounts {
    pub running: usize,
    pub waiting: usize,
    pub unread: usize,
    pub done: usize,
    pub failed: usize,
    pub idle: usize,
}

impl StatusCounts {
    pub fn add(&mut self, s: LauncherStatus) {
        match s {
            LauncherStatus::Running => self.running += 1,
            LauncherStatus::WaitingForApproval => self.waiting += 1,
            LauncherStatus::FinishedUnread => self.unread += 1,
            LauncherStatus::Finished => self.done += 1,
            LauncherStatus::Failed => self.failed += 1,
            LauncherStatus::Idle | LauncherStatus::Unknown => self.idle += 1,
        }
    }

    pub fn total(&self) -> usize {
        self.running + self.waiting + self.unread + self.done + self.failed + self.idle
    }
}

pub fn status_counts(state: &State) -> StatusCounts {
    let mut c = StatusCounts::default();
    for p in state.projects() {
        if state.project(&p.name).is_some_and(|pr| pr.archived) {
            continue;
        }
        for id in &p.sessions {
            if let Some(v) = state.session(id).filter(|v| !v.record.archived) {
                c.add(v.status);
            }
        }
    }
    c
}

/// Success rate in percent: sessions that finished over sessions that finished or failed.
/// `None` while none has ended, so the tile says so instead of 0 or 100.
pub fn success_percent(finished: usize, failed: usize) -> Option<u32> {
    let ended = finished + failed;
    (ended > 0).then(|| ((finished as f64 / ended as f64) * 100.0).round() as u32)
}

/// (online, total) over the registered computers.
pub fn computers_online(state: &State) -> (usize, usize) {
    let all = state.computers();
    let online = all
        .iter()
        .filter(|c| c.reachability == Reachability::Online)
        .count();
    (online, all.len())
}

/// One big number of the KPI row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kpi {
    pub label: &'static str,
    pub value: String,
    pub unit: &'static str,
    /// A second line (waiting count, ...), when there is one.
    pub note: Option<String>,
    /// `false`: there is no number; `value` says why (loading, failed, nothing to count).
    pub available: bool,
}

/// A KPI's number and the small muted part after it (`home.css:63` `.hm-kv small`, half the
/// number's size, 500, `muted`): the unit ("4" and "명"), or for a ratio the denominator ("3" and
/// "/5", `home.js:52`). Design review 2026-11-13 B9: the denominator was drawn at the number's size.
pub fn kpi_value_parts(kpi: &Kpi) -> (String, String) {
    if kpi.unit.is_empty()
        && let Some((num, den)) = kpi.value.split_once('/') {
            return (num.to_string(), format!("/{den}"));
        }
    (kpi.value.clone(), kpi.unit.to_string())
}

/// The four KPIs: running members, online computers, success rate, approval wait.
/// The success rate is the 팀원별 효율 rule over every member of the window (FR-L23.2):
/// completed turns over completed plus failed turns of the last 7 days, interrupted turns in
/// neither ([`window_turns`]). The approval wait is the server's median over the usage window
/// (`approval_wait_median_ms` of `GET /api/usage/summary`, FR-U7a), with how many wait now
/// beside it.
pub fn kpis(
    counts: &StatusCounts,
    online: usize,
    computers: usize,
    eff: &Load<MembersUsage>,
    usage: &Load<UsageSummary>,
) -> [Kpi; 4] {
    let turns = window_turns(eff);
    let success = turns.and_then(|(ok, failed)| success_percent(ok as usize, failed as usize).map(|p| (p, failed)));
    [
        Kpi {
            label: "실행 중 팀원",
            value: counts.running.to_string(),
            unit: "명",
            note: Some(format!("대기 {}", counts.waiting)),
            available: true,
        },
        Kpi {
            label: "온라인 컴퓨터",
            value: format!("{}/{}", online, computers),
            unit: "",
            note: None,
            available: true,
        },
        match success {
            Some((p, failed)) => Kpi {
                label: "성공률",
                value: p.to_string(),
                unit: "%",
                note: Some(format!("{EFF_WINDOW} 실패 {failed}")),
                available: true,
            },
            None => Kpi {
                label: "성공률",
                value: "집계 전".to_string(),
                unit: "",
                note: Some(eff_status_text(eff).unwrap_or(EFF_NO_OUTCOME).to_string()),
                available: false,
            },
        },
        {
            let note = Some(format!("지금 {}건 대기", counts.waiting));
            let (value, unit, available) = match usage {
                Load::Ready(u) => match u.approval_wait_median_ms {
                    Some(ms) => {
                        let (v, unit) = approval_wait_parts(ms);
                        (v, unit, true)
                    }
                    None => (APPROVAL_WAIT_NONE.to_string(), "", false),
                },
                Load::Loading => (crate::app::ui::usage::LOADING.to_string(), "", false),
                Load::Failed(_) => (crate::app::ui::usage::FAILED.to_string(), "", false),
            };
            Kpi { label: "승인 대기 중앙값", value, unit, note, available }
        },
    ]
}

// ---------------------------------------------------------------------------------------------
// 팀원별 효율 (FR-L23.2)
// ---------------------------------------------------------------------------------------------

/// The 팀원별 효율 tile's title (`hmEff`).
pub const EFF_TITLE: &str = "팀원별 효율";
/// The window, as the tile and the 성공률 KPI name it: the last 7 days in the user's zone.
pub const EFF_WINDOW: &str = "최근 7일";
/// Days in the window the client asks for.
pub const EFF_DAYS: u32 = 7;
/// The slot beside each member's name: its tokens per completed turn (no cost while FR-U7
/// prices nothing).
pub const EFF_TOKENS_LABEL: &str = "토큰/작업";
/// Rows the tile shows at most.
pub const EFF_MAX_ROWS: usize = 6;
/// What the tile and the KPI say when no member ended a turn in the window.
pub const EFF_NONE: &str = "최근 7일 끝난 작업이 없습니다";
/// What the 성공률 KPI says when the window's turns were all interrupted: no success rate.
pub const EFF_NO_OUTCOME: &str = "최근 7일 완료나 실패한 작업이 없습니다";

/// One row of the 팀원별 효율 tile.
#[derive(Debug, Clone, PartialEq)]
pub struct EffRow {
    pub session_id: String,
    /// The member's name as the project screen names it (`project::member_name`: the team's
    /// name for it, else `<project>-<harness>`; mockup `mname`), never the task it works on.
    /// Its id when the client does not hold the session.
    pub name: String,
    pub project: String,
    /// The harness (`claude-code`, `codex`, ...): the character and the bar's colour.
    pub agent: String,
    /// Completed turns: the bar's number.
    pub completed: u64,
    /// The bar's length, completed turns over the most any shown row completed (0..=1).
    pub bar: f32,
    /// Tokens per completed turn in the FR-U7 compact format, or [`crate::app::ui::usage::UNKNOWN`]
    /// when the harness reported no usage in the window.
    pub tokens_per_task: String,
    /// Completed over completed plus failed, in percent; `None` (no ring value) without either.
    pub success: Option<u32>,
}

/// The tile's rows: the members of the window, most completed turns first, at most
/// [`EFF_MAX_ROWS`]. Names come from the client's sessions and teams; the counts only from the
/// server.
pub fn eff_rows(state: &State, m: &MembersUsage) -> Vec<EffRow> {
    let mut members: Vec<&MemberUsageRow> = m.members.iter().collect();
    members.sort_by(|a, b| b.completed.cmp(&a.completed).then_with(|| a.session_id.cmp(&b.session_id)));
    members.truncate(EFF_MAX_ROWS);
    let most = members.iter().map(|r| r.completed).max().unwrap_or(0);
    members
        .into_iter()
        .map(|r| {
            let session = state.session(&r.session_id);
            let (name, project) = match &session {
                Some(v) => {
                    let team_name =
                        state.team_for_session(&r.session_id).and_then(|t| t.member(&r.session_id)).map(|m| m.name.as_str());
                    let name = crate::app::ui::project::member_name(team_name, &v.record.project, &v.record.agent, &v.record.title);
                    (name, v.record.project.clone())
                }
                None => (r.session_id.clone(), String::new()),
            };
            EffRow {
                session_id: r.session_id.clone(),
                name,
                project,
                agent: r.agent.clone(),
                completed: r.completed,
                bar: if most == 0 { 0.0 } else { r.completed as f32 / most as f32 },
                tokens_per_task: tokens_per_task(r),
                success: success_percent(r.completed as usize, r.failed as usize),
            }
        })
        .collect()
}

/// A member's tokens per completed turn: [`crate::app::ui::usage::UNKNOWN`] when its harness
/// reported no usage in the window, "0" when it completed no turn.
pub fn tokens_per_task(r: &MemberUsageRow) -> String {
    use crate::app::ui::usage::{format_compact, UNKNOWN};
    if !r.reported {
        return UNKNOWN.to_string();
    }
    if r.completed == 0 {
        return "0".to_string();
    }
    format_compact((r.total_tokens as f64 / r.completed as f64).round() as u64)
}

/// Completed and failed turns of every member in the window; `None` until the server answered.
pub fn window_turns(eff: &Load<MembersUsage>) -> Option<(u64, u64)> {
    match eff {
        Load::Ready(m) => Some(m.members.iter().fold((0, 0), |(ok, failed), r| (ok + r.completed, failed + r.failed))),
        _ => None,
    }
}

/// The 작업 성공률 tile (`.hm-succ`): the window's completed and failed turns over every member,
/// the rule of the 성공률 KPI (FR-L23.2). Session statuses do not count.
#[derive(Debug, Clone, PartialEq)]
pub struct SuccessTile {
    pub ok: u64,
    pub failed: u64,
    /// `None` while nothing completed or failed, so the ring says so instead of 0 or 100.
    pub percent: Option<u32>,
    /// Why there is no rate: loading, failed, nothing ended, or only interrupted turns.
    pub note: Option<&'static str>,
}

/// The 작업 성공률 tile from the window's answer.
pub fn success_tile(eff: &Load<MembersUsage>) -> SuccessTile {
    let (ok, failed) = window_turns(eff).unwrap_or((0, 0));
    let percent = success_percent(ok as usize, failed as usize);
    let note = match eff_status_text(eff) {
        Some(t) => Some(t),
        None if percent.is_none() => Some(EFF_NO_OUTCOME),
        None => None,
    };
    SuccessTile { ok, failed, percent, note }
}

/// What the tile says instead of rows: loading, failed, or no member in the window. `None` when
/// there are rows.
pub fn eff_status_text(eff: &Load<MembersUsage>) -> Option<&'static str> {
    use crate::app::ui::usage::{FAILED, LOADING};
    match eff {
        Load::Loading => Some(LOADING),
        Load::Failed(_) => Some(FAILED),
        Load::Ready(m) if m.members.is_empty() => Some(EFF_NONE),
        Load::Ready(_) => None,
    }
}

/// The tile's caption: the window and what the bar counts, marked 예시 in the demo.
pub fn eff_caption(demo: bool) -> String {
    if demo {
        format!("{EFF_WINDOW} · 완료 작업 (예시)")
    } else {
        format!("{EFF_WINDOW} · 완료 작업")
    }
}

/// The 토큰/작업 slot: the label and the member's tokens per completed turn.
pub fn eff_tokens_text(tokens_per_task: &str) -> String {
    format!("{EFF_TOKENS_LABEL} {tokens_per_task}")
}

/// The member's ring as text, for its accessible name and the number inside the ring.
pub fn eff_ring_text(success: Option<u32>) -> String {
    match success {
        Some(p) => format!("성공률 {p}%"),
        None => "성공률 집계 전".to_string(),
    }
}

/// The device's IANA time zone, which the window is counted in. A device whose zone cannot be
/// read, or names one the time zone database does not know, counts in UTC.
pub fn local_time_zone() -> String {
    zone_or_utc(iana_time_zone::get_timezone().ok())
}

/// `zone` when it is a known IANA name, otherwise `UTC`.
pub fn zone_or_utc(zone: Option<String>) -> String {
    zone.map(|z| z.trim().to_string())
        .filter(|z| z.parse::<chrono_tz::Tz>().is_ok())
        .unwrap_or_else(|| "UTC".to_string())
}

/// The approval wait KPI with no answered approval in the window (FR-U7a): not 0.
pub const APPROVAL_WAIT_NONE: &str = "없음";
/// The approval wait tile with no answered approval in the window (FR-U7a).
pub const APPROVAL_WAIT_EMPTY: &str = "아직 답한 승인이 없습니다";

/// A wait in ms as a number and its unit: whole seconds below a minute, else minutes below an
/// hour, else hours, with at most one decimal ("1.5", "분").
pub fn approval_wait_parts(ms: u64) -> (String, &'static str) {
    let one = |v: f64| {
        let t = (v * 10.0).round() / 10.0;
        if t.fract() == 0.0 { format!("{t:.0}") } else { format!("{t:.1}") }
    };
    if ms < 60_000 {
        ((ms / 1000).to_string(), "초")
    } else if ms < 3_600_000 {
        (one(ms as f64 / 60_000.0), "분")
    } else {
        (one(ms as f64 / 3_600_000.0), "시간")
    }
}

/// Whether the 승인 대기 시간 tile has a median to show as its number. Without one the tile
/// says why in the card's ordinary empty-state text, not in the number's size.
pub fn approval_wait_has_value(usage: &Load<UsageSummary>) -> bool {
    matches!(usage, Load::Ready(u) if u.approval_wait_median_ms.is_some())
}

/// The 승인 대기 시간 tile (FR-U7a): the median with its unit as the headline and the count it
/// is taken over, or the empty, loading or failed sentence.
pub fn approval_wait_tile(usage: &Load<UsageSummary>) -> (String, String) {
    match usage {
        Load::Ready(u) => match u.approval_wait_median_ms {
            Some(ms) => {
                let (v, unit) = approval_wait_parts(ms);
                (format!("{v}{unit}"), format!("답한 승인 {}건의 중앙값", u.approvals_answered))
            }
            None => (APPROVAL_WAIT_EMPTY.to_string(), String::new()),
        },
        Load::Loading => (crate::app::ui::usage::LOADING.to_string(), String::new()),
        Load::Failed(_) => (crate::app::ui::usage::FAILED.to_string(), String::new()),
    }
}

/// One bar of the usage-by-harness tile: sessions per harness. This is a session count, not
/// token usage; tokens are not in the client yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessBar {
    pub label: String,
    pub sessions: usize,
}

pub fn harness_usage(state: &State) -> Vec<HarnessBar> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for p in state.projects() {
        if state.project(&p.name).is_some_and(|pr| pr.archived) {
            continue;
        }
        for id in &p.sessions {
            let Some(v) = state.session(id).filter(|v| !v.record.archived) else {
                continue;
            };
            let kind = v.record.agent.clone();
            match counts.iter_mut().find(|(k, _)| *k == kind) {
                Some((_, n)) => *n += 1,
                None => counts.push((kind, 1)),
            }
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    counts
        .into_iter()
        .map(|(kind, sessions)| HarnessBar {
            label: Harness::from_kind(&kind)
                .map(|h| h.label().to_string())
                .unwrap_or(kind),
            sessions,
        })
        .collect()
}

/// Days since 1970-01-01 of a `YYYY-MM-DD` date (proleptic Gregorian), `None` if malformed.
pub fn day_number(ymd: &str) -> Option<i64> {
    let mut it = ymd.split('-');
    let y: i64 = it.next()?.parse().ok()?;
    let m: i64 = it.next()?.parse().ok()?;
    let d: i64 = it.next()?.parse().ok()?;
    if it.next().is_some() || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// `YYYY-MM-DD` of a day number from [`day_number`].
fn day_string(n: i64) -> String {
    let z = n + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Today's UTC date as `YYYY-MM-DD`.
pub fn today_utc() -> String {
    let secs = crate::app::clock::now_ms().div_euclid(1000);
    day_string(secs.div_euclid(86_400))
}

/// ChatGPT plan tokens (input plus output) for each of the last `days` UTC days ending at
/// `today`, oldest first, as `(YYYY-MM-DD, tokens)`. Only rows of accounts in `chatgpt_ids`
/// count: the other harnesses report no tokens here yet (FR-U7). A day with no row is 0.
pub fn chatgpt_token_days(rows: &[DailyUsage], chatgpt_ids: &[String], today: &str, days: usize) -> Vec<(String, u64)> {
    let Some(end) = day_number(today) else {
        return Vec::new();
    };
    (0..days as i64)
        .map(|i| day_string(end - (days as i64 - 1) + i))
        .map(|day| {
            let total = rows
                .iter()
                .filter(|r| r.day == day && r.account_id.as_ref().is_some_and(|a| chatgpt_ids.contains(a)))
                .map(DailyUsage::total_tokens)
                .sum();
            (day, total)
        })
        .collect()
}

/// A bar's rectangle inside a chart `width` by `height` dp: `(x, y, w, h)`, bars side by side
/// with `gap` between, heights relative to the largest value, at least 2 dp for a non-zero
/// value so it stays visible. All zero gives zero-height bars.
pub fn bar_rects(values: &[usize], width: f32, height: f32, gap: f32) -> Vec<(f32, f32, f32, f32)> {
    let n = values.len();
    if n == 0 {
        return Vec::new();
    }
    let bar_w = ((width - gap * (n as f32 - 1.0)) / n as f32).max(1.0);
    let max = values.iter().copied().max().unwrap_or(0);
    values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let h = if max == 0 || *v == 0 {
                0.0
            } else {
                (height * (*v as f32 / max as f32)).max(2.0)
            };
            (i as f32 * (bar_w + gap), height - h, bar_w, h)
        })
        .collect()
}

/// Hatch lines for a bar `(x, y, w, h)`: 45 degree segments `(x1, y1, x2, y2)` rising to the right,
/// `step` dp apart along the vertical, each clipped to the rectangle. Empty for a degenerate rect
/// or a non-positive step.
pub fn hatch_lines(x: f32, y: f32, w: f32, h: f32, step: f32) -> Vec<(f32, f32, f32, f32)> {
    let mut out = Vec::new();
    if w <= 0.0 || h <= 0.0 || step <= 0.0 {
        return out;
    }
    // The line `d` passes (x, y + h - d) and runs (+1, -1); it is inside for t in [lo, hi].
    let mut d = -w + step;
    while d < h {
        let lo = (-d).max(0.0);
        let hi = w.min(h - d);
        if hi > lo {
            out.push((x + lo, y + h - d - lo, x + hi, y + h - d - hi));
        }
        d += step;
    }
    out
}

/// Ring segments as `(start_degrees, sweep_degrees)` from 12 o'clock clockwise, one per count;
/// a zero count has a zero sweep. All zero gives no segments.
pub fn ring_segments(counts: &[usize]) -> Vec<(f32, f32)> {
    let total: usize = counts.iter().sum();
    if total == 0 {
        return Vec::new();
    }
    let mut start = -90.0_f32;
    counts
        .iter()
        .map(|c| {
            let sweep = 360.0 * (*c as f32 / total as f32);
            let seg = (start, sweep);
            start += sweep;
            seg
        })
        .collect()
}

/// A working member for the crew row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrewMember {
    pub id: String,
    pub title: String,
    pub project: String,
    pub agent: String,
    pub waiting: bool,
}

/// Running and waiting sessions, waiting first, then most recently active; at most `max`.
pub fn crew(state: &State, max: usize) -> Vec<CrewMember> {
    let mut rows: Vec<(bool, i64, CrewMember)> = Vec::new();
    for p in state.projects() {
        if state.project(&p.name).is_some_and(|pr| pr.archived) {
            continue;
        }
        for id in &p.sessions {
            let Some(v) = state.session(id).filter(|v| !v.record.archived) else {
                continue;
            };
            let waiting = v.status == LauncherStatus::WaitingForApproval;
            if waiting || v.status == LauncherStatus::Running {
                rows.push((
                    waiting,
                    v.record.updated_at,
                    CrewMember {
                        id: v.record.id.clone(),
                        title: v.record.title.clone(),
                        project: v.record.project.clone(),
                        agent: v.record.agent.clone(),
                        waiting,
                    },
                ));
            }
        }
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    rows.into_iter().take(max).map(|r| r.2).collect()
}

/// The text under the crew row: "컴퓨터 2/3 온라인".
pub fn computers_line(online: usize, total: usize) -> String {
    format!("컴퓨터 {}/{} 온라인", online, total)
}

/// Empty states, in 합니다체.
pub const EMPTY_CREW: &str = "지금 일하는 팀원이 없습니다";
pub const EMPTY_PROJECTS: &str = "아직 프로젝트가 없습니다";
pub const EMPTY_HARNESS_USAGE: &str = "아직 세션이 없습니다";

/// A project tile: its name and how many members are in which state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectTile {
    pub name: String,
    pub total: usize,
    pub running: usize,
    pub waiting: usize,
}

pub fn project_tiles(state: &State, max: usize) -> Vec<ProjectTile> {
    model::project_cards(state)
        .into_iter()
        .take(max)
        .map(|c| ProjectTile {
            name: c.name,
            total: c.summary.total,
            running: c.summary.running,
            waiting: c.summary.waiting,
        })
        .collect()
}

/// "팀원 3명 · 실행 1 · 대기 1", the tile's second line.
pub fn project_tile_line(t: &ProjectTile) -> String {
    format!(
        "팀원 {}명 · 실행 {} · 대기 {}",
        t.total, t.running, t.waiting
    )
}

// ---------------------------------------------------------------------------------------------
// Dashboard
// ---------------------------------------------------------------------------------------------

/// Everything the dashboard reads from the client in one pass.
pub struct Dash {
    pub counts: StatusCounts,
    pub online: usize,
    pub computers: usize,
    pub harness: Vec<HarnessBar>,
    pub crew: Vec<CrewMember>,
    pub projects: Vec<ProjectTile>,
}

pub fn read_dash(state: &State) -> Dash {
    let (online, computers) = computers_online(state);
    Dash {
        counts: status_counts(state),
        online,
        computers,
        harness: harness_usage(state),
        crew: crew(state, 7),
        projects: project_tiles(state, 12),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FR-L42: Home's toggle starts at 지식 and one press switches it to 에이전트 and back.
    #[test]
    fn fr_l42_home_toggle_starts_at_knowledge_and_one_press_switches() {
        use crate::core::wire::ChatMode;
        let sel = Selection::initial();
        assert_eq!(sel.chat_mode, ChatMode::Knowledge, "지식 is the default");
        let a = sel.with_chat_mode(sel.chat_mode.toggled());
        assert_eq!(a.chat_mode, ChatMode::Agent);
        assert_eq!(a.with_chat_mode(a.chat_mode.toggled()).chat_mode, ChatMode::Knowledge);
        // The harness, model and mode choices keep the chosen conversation mode.
        assert_eq!(a.with_harness(Harness::Codex).chat_mode, ChatMode::Agent);
        assert_eq!(a.with_mode(PermMode::Ask).chat_mode, ChatMode::Agent);
    }

    #[test]
    fn fr_l11_attachments_validate_remove_and_form_message() {
        let mut items = Vec::new();
        assert_eq!(stage_attachment(&mut items, ""), Err(ATTACH_EMPTY));
        assert_eq!(stage_attachment(&mut items, "/no/such/ember-file"), Err(ATTACH_INVALID));
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let path = path.to_str().unwrap();
        stage_attachment(&mut items, path).unwrap();
        stage_attachment(&mut items, path).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "Cargo.toml");
        assert!(attachment_message("hello", &items).contains(path));
        // A dialog's answer: one unreadable file is said, and the rest is staged.
        let mut picked = Vec::new();
        assert_eq!(stage_attachments(&mut picked, &["/no/such/ember-file".into(), path.to_string()]), Err(ATTACH_INVALID));
        assert_eq!(picked.len(), 1);
        assert_eq!(stage_attachments(&mut picked, &[]), Ok(()));
        items.remove(0);
        assert_eq!(attachment_message("hello", &items), "hello");
    }

    #[test]
    fn fr_u7_hatch_lines_stay_inside_the_bar() {
        let (x, y, w, h) = (10.0, 20.0, 30.0, 50.0);
        let lines = hatch_lines(x, y, w, h, 5.0);
        assert!(!lines.is_empty());
        let eps = 1e-3;
        for (x1, y1, x2, y2) in &lines {
            for (px, py) in [(*x1, *y1), (*x2, *y2)] {
                assert!(px >= x - eps && px <= x + w + eps, "x {px}");
                assert!(py >= y - eps && py <= y + h + eps, "y {py}");
            }
            assert!(x2 > x1 && y2 < y1, "rises to the right");
        }
        let expected = ((w + h) / 5.0) as usize;
        assert!(lines.len() + 2 >= expected && lines.len() <= expected + 1);
        assert!(hatch_lines(x, y, 0.0, h, 5.0).is_empty());
        assert!(hatch_lines(x, y, w, h, 0.0).is_empty());
    }

    // ---- FR-L16: modes per harness ----

    #[test]
    fn fr_u7_chatgpt_token_days_fills_gaps_and_filters_accounts() {
        let row = |a: Option<&str>, day: &str, i: u64, o: u64| DailyUsage {
            account_id: a.map(str::to_string),
            day: day.into(),
            input_tokens: i,
            output_tokens: o,
            reports: 1,
        };
        let rows = [
            row(Some("g1"), "2026-02-28", 10, 5),
            row(Some("g1"), "2026-03-01", 100, 20),
            row(Some("g2"), "2026-03-01", 1, 1),
            row(Some("codex-a"), "2026-03-01", 999, 999),
            row(None, "2026-03-01", 999, 999),
        ];
        let ids = ["g1".to_string(), "g2".to_string()];
        let s = chatgpt_token_days(&rows, &ids, "2026-03-01", 3);
        assert_eq!(
            s,
            vec![("2026-02-27".to_string(), 0), ("2026-02-28".to_string(), 15), ("2026-03-01".to_string(), 122)]
        );
        assert!(chatgpt_token_days(&rows, &ids, "nope", 7).is_empty());
        assert_eq!(day_string(day_number("2024-02-29").unwrap() + 1), "2024-03-01");
        assert_eq!(day_number("1970-01-02"), Some(1));
    }

    #[test]
    fn fr_l16_claude_code_has_four_modes_codex_and_gemini_three() {
        assert_eq!(modes_for(Harness::ClaudeCode).len(), 4);
        assert_eq!(modes_for(Harness::Codex).len(), 3);
        assert_eq!(modes_for(Harness::Gemini).len(), 3);
        assert!(modes_for(Harness::ClaudeCode).contains(&PermMode::Plan));
        assert!(!modes_for(Harness::Codex).contains(&PermMode::Plan));
        assert!(!modes_for(Harness::Gemini).contains(&PermMode::Plan));
    }

    #[test]
    fn fr_l16_every_harness_lists_its_default_and_bypass_before_plan() {
        for h in Harness::ALL {
            let m = modes_for(h);
            assert!(m.contains(&default_mode(h)));
            // Mockup v8 order: ask, edits, bypass, then plan where the harness has it.
            let bypass = m.iter().position(|x| x.is_bypass()).unwrap();
            if let Some(plan) = m.iter().position(|x| *x == PermMode::Plan) {
                assert!(bypass < plan);
            } else {
                assert_eq!(bypass, m.len() - 1);
            }
            assert_eq!(m.iter().filter(|x| x.is_bypass()).count(), 1);
        }
    }

    #[test]
    fn fr_l16_picker_order_is_ask_edits_bypass_plan() {
        let rows = mode_picker_rows(Harness::ClaudeCode, PermMode::Ask);
        let order: Vec<PermMode> = rows.iter().map(|r| r.mode).collect();
        assert_eq!(order, [PermMode::Ask, PermMode::Edits, PermMode::Bypass, PermMode::Plan]);
        let codex: Vec<PermMode> = mode_picker_rows(Harness::Codex, PermMode::Ask).iter().map(|r| r.mode).collect();
        assert_eq!(codex, [PermMode::Ask, PermMode::Edits, PermMode::Bypass]);
    }

    #[test]
    fn fr_l16_every_row_has_a_korean_description() {
        for h in Harness::ALL {
            for r in mode_picker_rows(h, PermMode::Ask) {
                assert!(!r.description.is_empty());
                assert!(r.description.chars().any(|c| ('\u{ac00}'..='\u{d7a3}').contains(&c)), "{}", r.description);
                assert_ne!(r.description, r.title);
            }
        }
    }

    #[test]
    fn fr_l16_only_the_bypass_row_is_danger() {
        for h in Harness::ALL {
            let rows = mode_picker_rows(h, PermMode::Ask);
            assert_eq!(rows.iter().filter(|r| r.danger).count(), 1);
            assert!(rows.iter().find(|r| r.danger).unwrap().mode == PermMode::Bypass);
        }
    }

    #[test]
    fn fr_l16_exactly_the_current_mode_is_marked_chosen() {
        for m in modes_for(Harness::ClaudeCode) {
            let rows = mode_picker_rows(Harness::ClaudeCode, *m);
            assert_eq!(rows.iter().filter(|r| r.chosen).count(), 1);
            assert_eq!(rows.iter().find(|r| r.chosen).unwrap().mode, *m);
        }
        // A mode the harness lacks marks nothing.
        assert!(mode_picker_rows(Harness::Codex, PermMode::Plan).iter().all(|r| !r.chosen));
    }

    const T0: i64 = 10_000;

    #[test]
    fn fr_l16_first_tap_on_bypass_only_asks_for_confirmation() {
        let (pending, applied) = mode_tap(PermMode::Ask, None, PermMode::Bypass, T0);
        assert_eq!((pending, applied), (Some((PermMode::Bypass, T0)), None));
    }

    #[test]
    fn fr_l16_a_fast_second_tap_keeps_waiting() {
        let armed = Some((PermMode::Bypass, T0));
        let (pending, applied) = mode_tap(PermMode::Ask, armed, PermMode::Bypass, T0 + 100);
        assert_eq!((pending, applied), (armed, None));
        let last = crate::app::ui::vcs::AMEND_CONFIRM_DELAY_MS - 1;
        assert_eq!(mode_tap(PermMode::Ask, armed, PermMode::Bypass, T0 + last).1, None);
    }

    #[test]
    fn fr_l16_second_tap_after_600_ms_applies_bypass() {
        let armed = Some((PermMode::Bypass, T0));
        assert_eq!(mode_tap(PermMode::Ask, armed, PermMode::Bypass, T0 + 700), (None, Some(PermMode::Bypass)));
        assert_eq!(
            mode_tap(PermMode::Ask, armed, PermMode::Bypass, T0 + crate::app::ui::vcs::AMEND_CONFIRM_DELAY_MS).1,
            Some(PermMode::Bypass)
        );
    }

    #[test]
    fn fr_l16_tapping_another_row_applies_it_and_clears_the_wait() {
        for m in [PermMode::Ask, PermMode::Edits, PermMode::Plan] {
            assert_eq!(mode_tap(PermMode::Ask, Some((PermMode::Bypass, T0)), m, T0 + 50), (None, Some(m)));
            assert_eq!(mode_tap(PermMode::Ask, None, m, T0), (None, Some(m)));
        }
    }

    #[test]
    fn fr_l16_tapping_the_current_bypass_needs_no_confirmation() {
        assert_eq!(mode_tap(PermMode::Bypass, None, PermMode::Bypass, T0), (None, Some(PermMode::Bypass)));
    }

    #[test]
    fn fr_l16_pointing_at_another_row_withdraws_the_confirmation() {
        let armed = Some((PermMode::Bypass, T0));
        assert_eq!(mode_hover(armed, PermMode::Ask), None);
        assert_eq!(mode_hover(armed, PermMode::Bypass), armed);
        assert_eq!(mode_hover(None, PermMode::Ask), None);
    }

    #[test]
    fn fr_l16_a_waiting_bypass_row_says_so() {
        let rows = mode_picker_rows_pending(Harness::ClaudeCode, PermMode::Ask, Some(PermMode::Bypass));
        let b = rows.iter().find(|r| r.mode == PermMode::Bypass).unwrap();
        assert_eq!(b.title, "다시 눌러 바이패스 적용");
        assert_eq!(b.description, "한 번 더 누르면 모든 작업을 묻지 않고 실행합니다");
        assert!(b.danger);
        let others = rows.iter().filter(|r| r.mode != PermMode::Bypass);
        assert!(others.clone().all(|r| r.title == r.mode.label()));
        let idle = mode_picker_rows(Harness::ClaudeCode, PermMode::Ask);
        assert_eq!(idle.iter().find(|r| r.danger).unwrap().title, PermMode::Bypass.label());
    }

    #[test]
    fn fr_l15_popover_width_fits_the_window_beside_the_navigation() {
        // 561: rail 72 + margin 24 leaves 465. 700: 604 leaves room for 560. 900 and 1024: rail.
        // 1440: sidebar 234.
        assert_eq!(popover_width(560.0, 561.0), 465.0);
        assert_eq!(popover_width(560.0, 700.0), 560.0);
        assert_eq!(popover_width(560.0, 900.0), 560.0);
        assert_eq!(popover_width(560.0, 1024.0), 560.0);
        assert_eq!(popover_width(560.0, 1440.0), 560.0);
        assert_eq!(popover_width(340.0, 561.0), 340.0);
        for w in [561.0_f32, 600.0, 700.0, 900.0, 1024.0, 1440.0] {
            assert!(popover_width(560.0, w) + nav_width_for(w) <= w);
        }
    }

    #[test]
    fn fr_l15_chip_budget_gives_every_chip_its_icon_and_some_text() {
        for w in [200.0_f32, 300.0, 400.0, 450.0, 520.0, 560.0, 640.0, 720.0] {
            let b = composer_chip_budget(w);
            for i in 0..CHIP_COUNT {
                assert!(b[i] >= CHIP_TEXT_MINS[i] && b[i] <= CHIP_TEXT_CAPS[i], "{w} {i} {}", b[i]);
            }
            // Project and computer (chips 0 and 1, FR-L42 order) keep at least four Korean glyphs.
            assert!(b[0] >= 54.0 && b[1] >= 54.0);
        }
    }

    #[test]
    fn fr_l15_chip_budget_is_the_caps_when_a_line_has_room() {
        let b = composer_chip_budget(718.0);
        assert_eq!(b, CHIP_TEXT_CAPS);
        assert_eq!(b[1], 150.0);
        assert_eq!(b[2], 160.0);
        assert_eq!(b[3], 140.0);
    }

    #[test]
    fn fr_l15_composer_estimate_matches_the_measured_label() {
        let w = composer_text_px("Claude Code \u{b7} Opus 5.5 \u{b7} 높음");
        assert!((180.0..=200.0).contains(&w), "{w}");
        // The send sheet's pessimistic estimate is a different, larger function.
        assert!(crate::app::ui::files::chip_text_px("가나다") > composer_text_px("가나다"));
    }

    #[test]
    fn fr_l11_chip_estimate_matches_the_1440_capture() {
        // #573: the widths read off `.scratch/ui-audit-r8/app/home-default-1440-light.png`
        // (chip width less its frame), each within 3 dp.
        for (text, measured) in [
            ("기본 프로\u{2026}", 59.0_f32),
            ("명령마다 \u{2026}", 59.0),
            ("Claude Code \u{b7} Opus 5.5\u{2026}", 157.0),
            ("이 컴\u{2026}", 37.0),
        ] {
            let est = composer_text_px(text);
            assert!((est - measured).abs() <= 3.0, "{text}: {est} against {measured}");
        }
        // The estimate before #573 gave a Korean label about a quarter more than it takes.
        assert_eq!(composer_text_px("기본 프로젝트"), 75.5);
    }

    #[test]
    fn fr_l11_chip_frames_follow_the_mockup_pickchip() {
        // `.pickchip{padding:0 12px;gap:8px}` with a 16 glyph; the pickers add the 14 chevron.
        assert_eq!(CHIP_FRAMES, [12.0 + 16.0 + 8.0 + 12.0, 48.0, 70.0, 70.0]);
        assert_eq!(CHIP_FRAMES[2], CHIP_FRAMES[0] + 8.0 + 14.0);
    }

    /// The demo labels of the composer chips.
    fn demo_chip_labels() -> [String; CHIP_COUNT] {
        [
            DEFAULT_PROJECT.to_string(),
            "이 컴퓨터".to_string(),
            default_option(Harness::ClaudeCode).chip_label(),
            PermMode::Ask.label().to_string(),
        ]
    }

    #[test]
    fn fr_l11_default_demo_labels_are_whole_on_a_wide_card() {
        let fitted = composer_chip_fit(&demo_chip_labels(), 900.0);
        assert_eq!(fitted, demo_chip_labels());
        assert_eq!(composer_chip_line(&fitted, 900.0), ChipLine::Natural);
    }

    #[test]
    fn fr_l11_the_estimate_no_longer_cuts_the_demo_labels_at_1440() {
        // #573: the labels go to the toolkit whole at 718 (they were "기본 프로...", "Claude
        // Co...", "명령마다..." by the estimate). Since FR-L42 the model chip has no harness name
        // ("Opus 5.5 \u{b7} 높음"), so the demo labels need about 547 dp with the gaps and fit the
        // 602 the chips have: every chip keeps its own width.
        let fitted = composer_chip_fit(&demo_chip_labels(), 718.0);
        assert_eq!(fitted, demo_chip_labels());
        assert_eq!(composer_chip_line(&fitted, 718.0), ChipLine::Natural);
        // At a 700 dp window (card 564) the line is shared: each chip keeps its frame and gives
        // up part of its label only, and together they take the line the chips have.
        let narrow_fit = composer_chip_fit(&demo_chip_labels(), 564.0);
        let ChipLine::Shared(narrow) = composer_chip_line(&narrow_fit, 564.0) else {
            panic!("564 is shared");
        };
        for i in 0..CHIP_COUNT {
            assert!(narrow[i] > CHIP_FRAMES[i] && narrow[i] < composer_chip_width(i, &narrow_fit[i]), "{narrow:?}");
        }
        let sum: f32 = narrow.iter().sum();
        assert!((sum - (composer_chips_avail(564.0) - 3.0 * CHIP_GAP)).abs() < 0.5, "{sum}");
        // The short computer label still has room for a glyph and the ellipsis.
        assert!(narrow[1] - CHIP_FRAMES[1] >= 21.0, "{narrow:?}");
        assert!(narrow.iter().all(|w| *w > 48.0), "{narrow:?}");
    }

    #[test]
    fn fr_l11_short_labels_keep_their_own_widths() {
        // A line with room is not stretched: every chip is as wide as its content.
        let short = ["ember".to_string(), "Codex \u{b7} GPT-5".to_string(), "계획 모드".to_string(), "mini".to_string()];
        assert_eq!(composer_chip_line(&composer_chip_fit(&short, 718.0), 718.0), ChipLine::Natural);
    }

    #[test]
    fn fr_l11_composer_chips_stay_on_one_line_at_1440_and_at_700() {
        // Review 2026-11-14 H1 (#849): the mockup keeps the four chips on one line. 718 is the
        // card at 1440, 564 the card at a 700 dp window (rail 72, page padding 32 either side).
        // With the shorter FR-L42 model label the wide cards fit whole (Natural) and the
        // narrower ones share the line; none wraps.
        for w in [718.0_f32, 700.0, 640.0, 600.0, 564.0] {
            let line = composer_chip_line(&composer_chip_fit(&demo_chip_labels(), w), w);
            assert!(matches!(line, ChipLine::Natural | ChipLine::Shared(_)), "{w}: {line:?}");
        }
        assert_eq!(composer_chip_line(&composer_chip_fit(&demo_chip_labels(), 718.0), 718.0), ChipLine::Natural);
        assert!(matches!(composer_chip_line(&composer_chip_fit(&demo_chip_labels(), 600.0), 600.0), ChipLine::Shared(_)));
    }

    #[test]
    fn fr_l11_chips_wrap_only_when_the_minimums_do_not_fit() {
        let fitted = composer_chip_fit(&demo_chip_labels(), 540.0);
        let ChipLine::Wrapped(rows) = composer_chip_line(&fitted, 540.0) else { panic!("540 is too narrow for one line") };
        let mut all: Vec<usize> = rows.iter().flatten().copied().collect();
        all.sort();
        assert_eq!(all, vec![0, 1, 2, 3], "no chip is dropped: {rows:?}");
        assert!(rows.len() > 1);
    }

    #[test]
    fn fr_l11_a_long_label_is_cut_at_its_cap() {
        let mut labels = demo_chip_labels();
        labels[0] = "아주 긴 프로젝트 이름".repeat(8);
        let fitted = composer_chip_fit(&labels, 718.0);
        assert!(fitted[0].ends_with('\u{2026}'));
        assert!(composer_text_px(&fitted[0]) <= CHIP_TEXT_CAPS[0]);
        assert_eq!(fitted[1..], labels[1..]);
    }

    #[test]
    fn fr_l11_chip_fit_keeps_every_minimum() {
        for w in [300.0_f32, 400.0, 560.0, 718.0] {
            let fitted = composer_chip_fit(&demo_chip_labels(), w);
            for (i, f) in fitted.iter().enumerate() {
                let t = &demo_chip_labels()[i];
                assert!(composer_text_px(f) >= composer_text_px(t).min(CHIP_TEXT_MINS[i]) - 12.0, "{w} {i} {f}");
            }
        }
    }

    #[test]
    fn fr_l15_arrows_move_the_active_row_and_stop_at_the_ends() {
        assert_eq!(model_key("ArrowDown", 0x51, false, 9, Some(0), true), ModelKey::Move(1));
        assert_eq!(model_key("ArrowDown", 0x51, false, 9, Some(8), true), ModelKey::Move(8));
        assert_eq!(model_key("ArrowUp", 0x52, false, 9, Some(0), true), ModelKey::Move(0));
        assert_eq!(model_key("ArrowUp", 0x52, false, 9, Some(3), false), ModelKey::Move(2));
        // No active row yet counts as the first; a stale one is held inside the list.
        assert_eq!(model_key("ArrowDown", 0x51, false, 3, None, true), ModelKey::Move(1));
        assert_eq!(model_key("ArrowUp", 0x52, false, 3, Some(40), true), ModelKey::Move(1));
        assert_eq!(model_key("ArrowDown", 0x51, false, 0, None, true), ModelKey::Nothing);
    }

    #[test]
    fn fr_l15_home_and_end_jump_only_while_nothing_is_typed() {
        assert_eq!(model_key("Home", 0x4A, false, 9, Some(4), true), ModelKey::Move(0));
        assert_eq!(model_key("End", 0x4D, false, 9, Some(4), true), ModelKey::Move(8));
        assert_eq!(model_key("Home", 0x4A, false, 9, Some(4), false), ModelKey::Nothing);
        assert_eq!(model_key("End", 0x4D, false, 9, Some(4), false), ModelKey::Nothing);
        assert_eq!(model_key("a", 0x04, false, 9, Some(4), true), ModelKey::Nothing);
    }

    #[test]
    fn fr_l15_ctrl_number_chooses_the_row_its_key_cap_names() {
        assert_eq!(model_key("1", 0x1E, true, 9, None, true), ModelKey::Pick(0));
        assert_eq!(model_key("9", 0x26, true, 9, None, false), ModelKey::Pick(8));
        // Ctrl may change the key's text; the physical key still names the digit.
        assert_eq!(model_key("", 0x20, true, 9, None, true), ModelKey::Pick(2));
        // No such row, the 0 key, and a digit without Ctrl do nothing.
        assert_eq!(model_key("5", 0x22, true, 3, None, true), ModelKey::Nothing);
        assert_eq!(model_key("0", 0x27, true, 9, None, true), ModelKey::Nothing);
        assert_eq!(model_key("1", 0x1E, false, 9, None, true), ModelKey::Nothing);
        for i in 0..9 {
            assert_eq!(shortcut_label(i), Some(format!("Ctrl+{}", i + 1)));
            assert_eq!(model_key(&format!("{}", i + 1), 0, true, 9, None, true), ModelKey::Pick(i));
        }
    }

    #[test]
    fn fr_l15_picking_a_row_chooses_it_or_says_why_not() {
        let rows = filter_models(&model_catalog(), Some(Harness::ClaudeCode), "");
        assert_eq!(model_pick(&rows, 1, |_| None), ModelEnter::Choose(rows[1]));
        assert_eq!(model_pick(&rows, 1, |_| Some("준비 중입니다")), ModelEnter::Blocked("준비 중입니다"));
        assert_eq!(model_pick(&rows, rows.len(), |_| None), ModelEnter::Nothing);
    }

    #[test]
    fn fr_l15_model_sheet_is_four_fifths_of_a_phone_and_480_at_most() {
        assert_eq!(model_sheet_height(844.0), 480.0);
        assert_eq!(model_sheet_height(500.0), 400.0);
        assert_eq!(model_sheet_height(200.0), 240.0);
    }

    #[test]
    fn fr_l10_4_composer_pickers_open_8_below_the_composer_card() {
        // The card's padding is 16; a 32 chip ends 2 above the bottom of the 36 row.
        assert_eq!(composer_pop_offset(16.0), 26.0);
        assert_eq!(composer_pop_offset(12.0), 22.0);
    }

    #[test]
    fn fr_l15_model_popover_is_480_and_never_taller_than_the_window() {
        // #849: the popover has a fixed height so its list shows about seven rows.
        assert_eq!(model_popover_height(900.0), 480.0);
        assert_eq!(model_popover_height(800.0), 398.0, "the room under the composer card");
        assert_eq!(model_popover_height(400.0), 240.0);
        assert_eq!(model_popover_height(200.0), 240.0);
    }

    #[test]
    fn fr_l15_efforts_run_high_first_as_the_mockup() {
        // Review 2026-11-14 K2 (#849): 높음, 보통, 낮음, so the default 높음 row is the first row.
        assert_eq!(EFFORTS, ["High", "Medium", "Low"]);
        let rows = filter_models(&model_catalog(), Some(Harness::ClaudeCode), "");
        assert_eq!(rows[0], default_option(Harness::ClaudeCode));
        assert_eq!(model_active_row(&rows, default_option(Harness::ClaudeCode), ""), Some(0));
    }

    #[test]
    fn fr_l15_fit_text_cuts_with_an_ellipsis_only_over_the_budget() {
        // A Korean glyph is 12 and the ellipsis 9: two glyphs and it are 33.
        assert_eq!(composer_fit_text("가나다라마바사", 32.0), "가\u{2026}");
        assert_eq!(composer_fit_text("가나다라마바사", 33.0), "가나\u{2026}");
        assert_eq!(composer_fit_text("abc", 100.0), "abc");
    }

    #[test]
    fn fr_l15_chip_rows_wrap_instead_of_dropping_a_chip() {
        for w in [300.0_f32, 340.0, 400.0, 480.0, 560.0, 720.0] {
            let b = composer_chip_budget(w);
            let widths: Vec<f32> = b.iter().zip(CHIP_FRAMES).map(|(t, f)| f + t).collect();
            let rows = composer_chip_rows(&widths, w);
            let mut all: Vec<usize> = rows.iter().flatten().copied().collect();
            all.sort();
            assert_eq!(all, vec![0, 1, 2, 3], "{w}");
        }
        // 300 dp is too narrow for four chips in one line.
        let b = composer_chip_budget(300.0);
        let widths: Vec<f32> = b.iter().zip(CHIP_FRAMES).map(|(t, f)| f + t).collect();
        assert!(composer_chip_rows(&widths, 300.0).len() > 1);
    }

    #[test]
    fn fr_l15_chip_width_counts_the_frame_and_the_text() {
        assert_eq!(composer_chip_width(0, ""), 48.0);
        assert_eq!(composer_chip_width(2, "가나"), 70.0 + 24.0);
    }

    #[test]
    fn fr_l16_header_names_the_harness() {
        assert_eq!(mode_header(Harness::ClaudeCode), format!("권한 모드 \u{b7} {}", Harness::ClaudeCode.label()));
    }

    #[test]
    fn fr_l16_unsupported_mode_falls_back_to_the_harness_default() {
        assert_eq!(
            mode_after_harness_change(Harness::Codex, PermMode::Plan),
            PermMode::Ask
        );
        assert_eq!(
            mode_after_harness_change(Harness::Codex, PermMode::Bypass),
            PermMode::Bypass
        );
        assert_eq!(
            mode_after_harness_change(Harness::ClaudeCode, PermMode::Plan),
            PermMode::Plan
        );
    }

    #[test]
    fn fr_l16_mode_labels() {
        assert_eq!(PermMode::Ask.label(), "명령마다 확인");
        assert_eq!(PermMode::Edits.label(), "자동 승인(편집만)");
        assert_eq!(PermMode::Bypass.label(), "바이패스(모두 허용)");
        assert_eq!(PermMode::Plan.label(), "계획 모드");
    }


    // ---- FR-L15: model picker ----

    #[test]
    fn fr_l15_catalog_has_one_row_per_model_and_effort() {
        let all = model_catalog();
        let claude = all
            .iter()
            .filter(|o| o.harness == Harness::ClaudeCode)
            .count();
        assert_eq!(claude, 3 * EFFORTS.len());
        // Gemini has no effort: one row per model.
        let gemini: Vec<_> = all
            .iter()
            .filter(|o| o.harness == Harness::Gemini)
            .collect();
        assert_eq!(gemini.len(), 2);
        assert!(gemini.iter().all(|o| o.effort.is_none()));
    }

    #[test]
    fn fr_l20e_catalog_follows_the_server_list() {
        use crate::core::api::{AgentModelInfo, AgentModels};
        let list = vec![AgentModels {
            agent: "codex".into(),
            models: vec![
                AgentModelInfo { id: "gpt-z".into(), name: "GPT Z".into(), efforts: vec!["High".into(), "Ultra".into()], default_effort: Some("Ultra".into()) },
                AgentModelInfo { id: " ".into(), name: "blank".into(), efforts: vec![], default_effort: None },
            ],
            modes: vec![],
            error: None,
        }];
        let c = catalog_from_server(&list);
        let codex = &c.models.iter().find(|(h, _)| *h == Harness::Codex).unwrap().1;
        assert_eq!(codex.len(), 1, "a model without an id is left out");
        assert_eq!((codex[0].model, codex[0].name), ("gpt-z", "GPT Z"));
        assert_eq!(codex[0].efforts, ["High"], "only Ember's efforts");
        assert_eq!(codex[0].default_effort, Some("High"), "an unknown default falls to the first effort");
        assert!(c.models.iter().find(|(h, _)| *h == Harness::ClaudeCode).unwrap().1.is_empty(), "not listed: no models");
    }

    #[test]
    fn fr_l20e_a_harness_without_models_offers_its_own_default() {
        let row = own_default(Harness::ClaudeCode);
        assert_eq!(row.name, OWN_DEFAULT_MODEL);
        assert_eq!(row.model_id(), None, "the agent's own default: no model is sent");
        assert_eq!(default_option(Harness::Codex).model_id().as_deref(), Some("gpt-5"));
    }

    #[test]
    fn fr_l15_default_option_is_in_the_catalog() {
        let all = model_catalog();
        for h in Harness::ALL {
            assert!(all.contains(&default_option(h)), "{h:?}");
        }
    }

    #[test]
    fn fr_l15_effort_names_are_korean() {
        assert_eq!(effort_name("Low"), "낮음");
        assert_eq!(effort_name("Medium"), "보통");
        assert_eq!(effort_name("High"), "높음");
        assert_eq!(effort_name("Max"), "Max");
        for e in EFFORTS {
            assert_ne!(effort_name(e), e);
        }
    }

    #[test]
    fn fr_l15_no_row_or_chip_shows_an_english_effort() {
        for o in model_catalog() {
            for t in [o.row_title(), o.chip_label()] {
                for en in EFFORTS {
                    assert!(!t.contains(en), "{t}");
                }
            }
        }
    }

    #[test]
    fn fr_l15_search_finds_a_row_by_its_korean_effort() {
        let all = model_catalog();
        let hits = filter_models(&all, None, "높음");
        assert!(!hits.is_empty());
        assert!(hits.iter().all(|o| o.effort == Some("High")));
    }

    #[test]
    fn fr_l15_chip_and_row_text() {
        let o = default_option(Harness::ClaudeCode);
        assert_eq!(o.chip_label(), "Opus 5.5 · 높음", "FR-L42: no harness name in the composer chip");
        assert_eq!(o.full_label(), "Claude Code · Opus 5.5 · 높음");
        assert_eq!(o.row_title(), "Opus 5.5 (높음)");
        let g = default_option(Harness::Gemini);
        assert_eq!(g.chip_label(), "Gemini Pro");
        assert_eq!(g.full_label(), "Gemini · Gemini Pro");
        assert_eq!(g.row_title(), "Gemini Pro");
    }

    #[test]
    fn fr_l15_rail_lists_only_that_harness() {
        let all = model_catalog();
        let rows = filter_models(&all, Some(Harness::Codex), "");
        assert!(!rows.is_empty());
        assert!(rows.iter().all(|o| o.harness == Harness::Codex));
        assert_eq!(filter_models(&all, None, "").len(), all.len());
    }

    #[test]
    fn fr_l15_search_finds_models_across_harnesses_ignoring_the_rail() {
        let all = model_catalog();
        let rows = filter_models(&all, Some(Harness::Codex), "opus");
        assert!(!rows.is_empty());
        assert!(rows.iter().all(|o| o.harness == Harness::ClaudeCode));
        // Case-insensitive; several words must all match.
        let rows = filter_models(&all, None, "gpt-5-codex HIGH");
        assert!(!rows.is_empty());
        assert!(
            rows.iter()
                .all(|o| o.model == "gpt-5-codex" && o.effort == Some("High"))
        );
        assert!(filter_models(&all, None, "zzz").is_empty());
        // A blank query is not a search.
        assert_eq!(filter_models(&all, Some(Harness::Gemini), "  ").len(), 2);
    }

    #[test]
    fn fr_l15_rail_opens_on_the_chosen_harness_and_has_no_all_entry() {
        assert_eq!(model_view(None, Harness::Codex), Harness::Codex);
        assert_eq!(model_view(Some(Harness::ClaudeCode), Harness::Codex), Harness::ClaudeCode);
        let all = model_catalog();
        let rows = filter_models(&all, Some(model_view(None, Harness::ClaudeCode)), "");
        assert!(rows.iter().all(|o| o.harness == Harness::ClaudeCode));
    }

    #[test]
    fn fr_l15_enter_takes_the_chosen_row_or_the_first_match() {
        let all = model_catalog();
        let current = default_option(Harness::ClaudeCode);
        let rows = filter_models(&all, Some(Harness::ClaudeCode), "");
        let at = model_active_row(&rows, current, "").expect("a row");
        assert_eq!(rows[at], current);
        // Typing moves the active row to the first match.
        let hits = filter_models(&all, Some(Harness::ClaudeCode), "gpt-5 mini");
        assert_eq!(model_active_row(&hits, current, "gpt-5 mini"), Some(0));
        assert_eq!(model_enter(&hits, current, "gpt-5 mini", |_| None), ModelEnter::Choose(hits[0]));
        // A current model that is not listed falls back to the first row.
        let codex = filter_models(&all, Some(Harness::Codex), "");
        assert_eq!(model_active_row(&codex, current, ""), Some(0));
        assert_eq!(model_active_row(&[], current, ""), None);
        assert_eq!(model_enter(&[], current, "", |_| None), ModelEnter::Nothing);
    }

    #[test]
    fn fr_l15_enter_on_a_blocked_row_says_why_and_chooses_nothing() {
        let all = model_catalog();
        let current = default_option(Harness::ClaudeCode);
        let gemini = filter_models(&all, None, "gemini flash");
        let block = |h: Harness| harness_block(h, &[], &[]);
        assert_eq!(model_enter(&gemini, current, "gemini flash", block), ModelEnter::Blocked("준비 중입니다"));
    }

    #[test]
    fn fr_l15_row_detail_names_the_harness_and_the_reason_and_no_profile() {
        let o = default_option(Harness::Codex);
        assert_eq!(model_row_detail(&o, None), "Codex");
        assert_eq!(
            model_row_detail(&o, Some("이 컴퓨터에 설치되어 있지 않습니다")),
            "Codex · 이 컴퓨터에 설치되어 있지 않습니다"
        );
        for o in model_catalog() {
            let d = model_row_detail(&o, None);
            assert!(!d.contains("개인") && !d.contains("팀"), "no invented profile: {d}");
        }
    }

    #[test]
    fn fr_l15_shortcuts_are_ctrl_1_to_9_for_the_first_nine_rows() {
        assert_eq!(shortcut_label(0).as_deref(), Some("Ctrl+1"));
        assert_eq!(shortcut_label(8).as_deref(), Some("Ctrl+9"));
        assert_eq!(shortcut_label(9), None);
    }

    #[test]
    fn fr_l15_changing_harness_resets_model_and_effort_to_its_defaults() {
        let s = Selection::initial().with_option(ModelOption {
            harness: Harness::ClaudeCode,
            model: "haiku",
            name: "Haiku 5.5",
            effort: Some("Low"),
        });
        let t = s.with_harness(Harness::Codex);
        assert_eq!(t.option, default_option(Harness::Codex));
        // The same harness keeps the row.
        assert_eq!(s.with_harness(Harness::ClaudeCode), s);
    }

    #[test]
    fn fr_l15_blocked_harness_is_dimmed_with_a_reason() {
        let agents = vec![
            ("claude-code".to_string(), true),
            ("codex".to_string(), false),
        ];
        assert_eq!(harness_block(Harness::ClaudeCode, &agents, &[]), None);
        assert!(harness_block(Harness::Codex, &agents, &[]).is_some());
        // Not listed at all: not installed.
        assert!(harness_block(Harness::Gemini, &agents, &[]).is_some());
        let limited = vec!["claude-code".to_string()];
        assert!(harness_block(Harness::ClaudeCode, &agents, &limited).is_some());
    }

    #[test]
    fn fr_l15_nothing_is_blocked_before_the_server_answers() {
        for h in Harness::ALL.into_iter().filter(|h| *h != Harness::Gemini) {
            assert_eq!(harness_block(h, &[], &[]), None);
        }
    }

    #[test]
    fn fr_l15_gemini_is_not_antigravity_and_is_disabled() {
        assert_ne!(Harness::Gemini.kind(), "antigravity");
        assert_eq!(Harness::ClaudeCode.kind(), "claude-code");
        assert_eq!(Harness::Codex.kind(), "codex");
        // Disabled even when the server lists it as installed, and before the server answers.
        assert_eq!(
            harness_block(Harness::Gemini, &[], &[]),
            Some("준비 중입니다")
        );
        let agents = vec![("gemini".to_string(), true)];
        assert_eq!(
            harness_block(Harness::Gemini, &agents, &[]),
            Some("준비 중입니다")
        );
    }

    #[test]
    fn fr_l15_harness_kinds_round_trip() {
        for h in Harness::ALL {
            assert_eq!(Harness::from_kind(h.kind()), Some(h));
        }
        assert_eq!(Harness::from_kind("nope"), None);
    }

    // ---- FR-L11: chips, suggestions, send ----

    #[test]
    fn fr_l11_first_view_is_the_default_project_and_claude_code() {
        let s = Selection::initial();
        assert_eq!(s.project, "기본 프로젝트");
        assert_eq!(s.option.harness, Harness::ClaudeCode);
        assert_eq!(s.mode, PermMode::Ask);
        assert_eq!(s.computer, None);
    }

    #[test]
    fn fr_l11_switching_harness_moves_the_mode_chip() {
        let s = Selection::initial().with_mode(PermMode::Plan);
        assert_eq!(s.mode, PermMode::Plan);
        let t = s.with_harness(Harness::Codex);
        assert_eq!(t.mode, PermMode::Ask);
        // A mode the harness lacks cannot be chosen.
        assert_eq!(t.with_mode(PermMode::Plan).mode, PermMode::Ask);
        // Bypass survives the switch.
        let b = Selection::initial().with_mode(PermMode::Bypass);
        assert_eq!(b.with_harness(Harness::Gemini).mode, PermMode::Bypass);
    }

    #[test]
    fn fr_l11_project_chip_lists_the_default_first_without_duplicates() {
        let existing = vec![
            "ember".to_string(),
            "기본 프로젝트".to_string(),
            "core".to_string(),
            "ember".to_string(),
        ];
        assert_eq!(
            project_options(&existing),
            ["기본 프로젝트", "ember", "core"]
        );
        assert_eq!(project_options(&[]), ["기본 프로젝트"]);
    }

    #[test]
    fn fr_l11_computer_chip_names_the_computer_or_the_main_server() {
        let cs = vec![("c1".to_string(), "mac-mini".to_string())];
        assert_eq!(computer_chip_text(Some("c1"), &cs), "mac-mini");
        assert_eq!(computer_chip_text(None, &cs), "이 서버");
        assert_eq!(computer_chip_text(Some("gone"), &cs), "이 서버");
    }

    #[test]
    fn fr_l11_narrow_window_wraps_chips_and_suggestions() {
        assert!(split_chip_rows(800.0));
        assert!(!split_chip_rows(1400.0));
        assert_eq!(
            suggestion_lines(&SUGGESTIONS, 800.0).len(),
            SUGGESTIONS.len()
        );
        assert_eq!(suggestion_lines(&SUGGESTIONS, 1400.0).len(), 1);
    }

    #[test]
    fn fr_l11_a_suggestion_replaces_the_draft() {
        assert_eq!(apply_suggestion("abc", SUGGESTIONS[1]), SUGGESTIONS[1]);
        assert_eq!(SUGGESTIONS.len(), 3);
    }

    #[test]
    fn fr_l11_send_needs_text_and_no_create_in_flight() {
        assert!(can_send("hello", false));
        assert!(!can_send("   \n", false));
        assert!(!can_send("hello", true));
        assert!(!can_send("", false));
    }

    #[test]
    fn fr_l11_cwd_falls_back_through_remembered_project_then_any() {
        assert_eq!(
            resolve_cwd(Some("/a"), Some("/b"), Some("/c")).as_deref(),
            Some("/a")
        );
        assert_eq!(
            resolve_cwd(None, Some("/b"), Some("/c")).as_deref(),
            Some("/b")
        );
        assert_eq!(
            resolve_cwd(Some(" "), None, Some("/c")).as_deref(),
            Some("/c")
        );
        assert_eq!(resolve_cwd(None, None, None), None);
    }

    #[test]
    fn fr_l11_title_is_the_first_line_of_the_message() {
        assert_eq!(
            title_from_message("고쳐 주세요\n자세히"),
            "고쳐 주세요\u{2026}"
        );
        assert_eq!(title_from_message("짧은 말"), "짧은 말");
    }

    // ---- FR-L23: dashboard ----

    #[test]
    fn fr_l23_success_percent() {
        assert_eq!(success_percent(3, 1), Some(75));
        assert_eq!(success_percent(0, 2), Some(0));
        assert_eq!(success_percent(5, 0), Some(100));
        assert_eq!(success_percent(0, 0), None);
    }

    #[test]
    fn fr_l23_status_counts_total_and_buckets() {
        let mut c = StatusCounts::default();
        for s in [
            LauncherStatus::Running,
            LauncherStatus::Running,
            LauncherStatus::WaitingForApproval,
            LauncherStatus::FinishedUnread,
            LauncherStatus::Finished,
            LauncherStatus::Failed,
            LauncherStatus::Idle,
            LauncherStatus::Unknown,
        ] {
            c.add(s);
        }
        assert_eq!(
            (c.running, c.waiting, c.unread, c.done, c.failed, c.idle),
            (2, 1, 1, 1, 1, 2)
        );
        assert_eq!(c.total(), 8);
    }

    /// The window's answer with `(completed, failed, interrupted)` per member `m<i>`.
    fn window(rows: &[(u64, u64, u64)]) -> Load<MembersUsage> {
        Load::Ready(MembersUsage {
            from: "2026-11-04".into(),
            to: "2026-11-10".into(),
            members: rows
                .iter()
                .enumerate()
                .map(|(i, &(completed, failed, interrupted))| MemberUsageRow {
                    session_id: format!("m{i}"),
                    agent: "codex".into(),
                    completed,
                    failed,
                    interrupted,
                    total_tokens: completed * 1_000,
                    reported: true,
                })
                .collect(),
        })
    }

    #[test]
    fn fr_l23_kpis_use_only_what_the_client_has() {
        let c = StatusCounts {
            running: 2,
            waiting: 1,
            done: 3,
            failed: 1,
            ..Default::default()
        };
        let k = kpis(&c, 2, 3, &window(&[(3, 1, 0)]), &Load::Loading);
        assert_eq!((k[0].value.as_str(), k[0].unit), ("2", "명"));
        assert_eq!(k[0].note.as_deref(), Some("대기 1"));
        assert_eq!(k[1].value, "2/3");
        assert_eq!((k[2].value.as_str(), k[2].unit), ("75", "%"));
        assert!(k.iter().take(3).all(|x| x.available));
        // The summary is not in yet: the usage loading sentence, never a number.
        assert_eq!(k[3].value, crate::app::ui::usage::LOADING);
        assert!(!k[3].available);
        assert_eq!(k[3].note.as_deref(), Some("지금 1건 대기"));
    }

    #[test]
    fn fr_u7a_approval_wait_kpi_shows_the_server_median() {
        let c = StatusCounts { waiting: 2, ..Default::default() };
        let summary = |median: Option<u64>, n: u64| {
            Load::Ready(crate::core::api::UsageSummary {
                approval_wait_median_ms: median,
                approvals_answered: n,
                ..Default::default()
            })
        };
        let k = kpis(&c, 0, 0, &Load::Loading, &summary(Some(90_000), 4));
        assert_eq!(k[3].label, "승인 대기 중앙값");
        assert_eq!((k[3].value.as_str(), k[3].unit), ("1.5", "분"));
        assert!(k[3].available);
        assert_eq!(k[3].note.as_deref(), Some("지금 2건 대기"));
        // No answered approval: said so, not 0.
        let k = kpis(&c, 0, 0, &Load::Loading, &summary(None, 0));
        assert_eq!(k[3].value, APPROVAL_WAIT_NONE);
        assert!(!k[3].available);
        let k = kpis(&c, 0, 0, &Load::Loading, &Load::Failed("x".into()));
        assert_eq!(k[3].value, crate::app::ui::usage::FAILED);
        assert!(!k[3].available);
    }

    #[test]
    fn fr_u7a_approval_wait_tile_text() {
        let ready = Load::Ready(crate::core::api::UsageSummary {
            approval_wait_median_ms: Some(42_000),
            approvals_answered: 3,
            ..Default::default()
        });
        assert_eq!(approval_wait_tile(&ready), ("42초".to_string(), "답한 승인 3건의 중앙값".to_string()));
        let none = Load::Ready(crate::core::api::UsageSummary::default());
        assert_eq!(approval_wait_tile(&none), (APPROVAL_WAIT_EMPTY.to_string(), String::new()));
        // Only a median is a number; the empty, loading and failed sentences are not.
        assert!(approval_wait_has_value(&ready));
        assert!(!approval_wait_has_value(&none));
        assert!(!approval_wait_has_value(&Load::Loading));
        assert!(!approval_wait_has_value(&Load::Failed("e".into())));
        assert_eq!(approval_wait_tile(&Load::Loading).0, crate::app::ui::usage::LOADING);
        assert_eq!(approval_wait_tile(&Load::Failed("e".into())).0, crate::app::ui::usage::FAILED);
    }

    #[test]
    fn fr_u7a_wait_reads_in_seconds_minutes_or_hours() {
        assert_eq!(approval_wait_parts(0), ("0".to_string(), "초"));
        assert_eq!(approval_wait_parts(42_400), ("42".to_string(), "초"));
        assert_eq!(approval_wait_parts(60_000), ("1".to_string(), "분"));
        assert_eq!(approval_wait_parts(90_000), ("1.5".to_string(), "분"));
        assert_eq!(approval_wait_parts(95_000), ("1.6".to_string(), "분"));
        assert_eq!(approval_wait_parts(3_600_000), ("1".to_string(), "시간"));
        assert_eq!(approval_wait_parts(5_400_000), ("1.5".to_string(), "시간"));
    }

    #[test]
    fn fr_u7a_no_server_todo_for_the_approval_wait() {
        let src = include_str!("home.rs");
        let production = src.split("#[cfg(test)]").next().unwrap();
        assert!(!production.contains(concat!("TODO", "(server")));
    }

    #[test]
    fn fr_l23_success_rate_with_nothing_ended_is_unavailable_not_zero() {
        let k = kpis(&StatusCounts::default(), 0, 0, &window(&[]), &Load::Loading);
        assert!(!k[2].available);
        assert_ne!(k[2].value, "0");
        assert_eq!(k[1].value, "0/0");
        assert_eq!(k[2].note.as_deref(), Some(EFF_NONE));
        // Before the answer the KPI says it is loading, not that nothing ended.
        let k = kpis(&StatusCounts::default(), 0, 0, &Load::Loading, &Load::Loading);
        assert!(!k[2].available);
        assert_eq!(k[2].note.as_deref(), Some(crate::app::ui::usage::LOADING));
    }

    #[test]
    fn fr_l23_eff_success_tile_counts_window_turns_not_session_statuses() {
        // Session statuses say nothing: the tile is the window's completed and failed turns.
        let eff = window(&[(5, 1, 9), (3, 1, 0)]);
        let t = success_tile(&eff);
        assert_eq!(t, SuccessTile { ok: 8, failed: 2, percent: Some(80), note: None });
        // Interrupted turns only: no rate, and the tile says why.
        let t = success_tile(&window(&[(0, 0, 4)]));
        assert_eq!((t.ok, t.failed, t.percent), (0, 0, None));
        assert_eq!(t.note, Some(EFF_NO_OUTCOME));
        // Before the answer: loading, not zero.
        let t = success_tile(&Load::Loading);
        assert_eq!((t.percent, t.note), (None, Some(crate::app::ui::usage::LOADING)));
        assert_eq!(success_tile(&window(&[])).note, Some(EFF_NONE));
    }

    #[test]
    fn fr_l23_eff_kpi_is_completed_over_completed_and_failed_of_every_member() {
        // Session statuses no longer decide it: three failed sessions, but the window's turns
        // are 20 completed and 5 failed over eight members, two of them beyond the tile's six.
        let c = StatusCounts { failed: 3, ..Default::default() };
        let rows = [(5, 1, 9), (4, 1, 0), (3, 0, 0), (3, 1, 0), (2, 0, 0), (1, 1, 0), (1, 0, 0), (1, 1, 4)];
        let eff = window(&rows);
        let k = kpis(&c, 0, 0, &eff, &Load::Loading);
        assert_eq!(window_turns(&eff), Some((20, 5)));
        assert_eq!((k[2].value.as_str(), k[2].unit), ("80", "%"));
        assert_eq!(k[2].note.as_deref(), Some("최근 7일 실패 5"));
        // Interrupted turns count in neither: only interrupted turns give no rate.
        let k = kpis(&c, 0, 0, &window(&[(0, 0, 3)]), &Load::Loading);
        assert!(!k[2].available);
        assert_eq!(k[2].note.as_deref(), Some(EFF_NO_OUTCOME));
    }

    #[test]
    fn fr_l23_eff_rows_are_most_completed_first_and_at_most_six() {
        use crate::core::state::Input;
        use crate::core::wire::{SessionRecord, SessionStatus};
        let mut s = State::new();
        s.apply(Input::SessionsLoaded(vec![SessionRecord {
            id: "m7".into(),
            project: "ember".into(),
            agent: "claude-code".into(),
            agent_unknown: false,
            cwd: "/w".into(),
            model: None,
            native_id: None,
            status: SessionStatus::Finished,
            title: "리뷰어".into(),
            created_at: 0,
            updated_at: 0,
            last_seq: 0,
            account_id: None,
            account_reason: None,
            pinned: false,
            archived: false,
            resumed: false,
            chat_mode: crate::core::wire::ChatMode::Agent,
        }]));
        // m7 completed the most; the server's order is not trusted.
        let Load::Ready(m) = window(&[(1, 0, 0), (2, 1, 0), (3, 0, 0), (4, 0, 0), (5, 0, 0), (6, 0, 0), (0, 0, 2), (8, 2, 0)]) else {
            unreachable!()
        };
        let rows = eff_rows(&s, &m);
        assert_eq!(rows.len(), EFF_MAX_ROWS);
        let ids: Vec<&str> = rows.iter().map(|r| r.session_id.as_str()).collect();
        assert_eq!(ids, ["m7", "m5", "m4", "m3", "m2", "m1"]);
        // The member's name, as the project screen names it, not the session's task title.
        assert_eq!((rows[0].name.as_str(), rows[0].project.as_str()), ("ember-claude-code", "ember"));
        assert_ne!(rows[0].name, "리뷰어");
        assert_eq!(rows[1].name, "m5", "a member the client does not hold is named by its id");
        assert_eq!(rows[0].completed, 8);
        assert_eq!(rows[0].bar, 1.0);
        assert_eq!(rows[5].bar, 2.0 / 8.0);
        assert_eq!(rows[0].success, Some(80));
        assert_eq!(rows[4].success, Some(100));
        assert_eq!(rows[5].success, Some(67));
        assert_eq!(rows[0].tokens_per_task, "1.0K");
    }

    #[test]
    fn fr_l23_eff_member_with_only_interrupted_turns_has_no_ring_value() {
        let Load::Ready(m) = window(&[(0, 0, 3)]) else { unreachable!() };
        let rows = eff_rows(&State::new(), &m);
        assert_eq!(rows[0].success, None);
        assert_eq!(rows[0].bar, 0.0);
        assert_eq!(eff_ring_text(rows[0].success), "성공률 집계 전");
        assert_eq!(eff_ring_text(Some(93)), "성공률 93%");
        // A member that only failed has a ring value of 0, not none.
        assert_eq!(success_percent(0, 2), Some(0));
    }

    #[test]
    fn fr_l23_eff_tokens_per_task_is_unknown_without_a_report() {
        let mut r = MemberUsageRow { session_id: "a".into(), completed: 4, total_tokens: 164_000, reported: true, ..Default::default() };
        assert_eq!(tokens_per_task(&r), "41.0K");
        assert_eq!(eff_tokens_text(&tokens_per_task(&r)), "토큰/작업 41.0K");
        r.reported = false;
        assert_eq!(tokens_per_task(&r), crate::app::ui::usage::UNKNOWN);
        assert_eq!(eff_tokens_text(&tokens_per_task(&r)), "토큰/작업 알 수 없음");
        // No cost in the slot while FR-U7 prices nothing.
        assert!(!eff_tokens_text(&tokens_per_task(&r)).contains('$'));
    }

    #[test]
    fn fr_l23_eff_caption_names_the_window_and_marks_the_demo() {
        assert_eq!(EFF_WINDOW, "최근 7일");
        assert_eq!(EFF_DAYS, 7);
        assert_eq!(EFF_TOKENS_LABEL, "토큰/작업");
        assert!(eff_caption(false).starts_with("최근 7일"));
        assert!(!eff_caption(false).contains("예시"));
        assert!(eff_caption(true).contains("예시"));
    }

    #[test]
    fn fr_l23_eff_states_say_why_there_are_no_rows() {
        use crate::app::ui::usage::{FAILED, LOADING};
        assert_eq!(eff_status_text(&Load::Loading), Some(LOADING));
        assert_eq!(eff_status_text(&Load::Failed("x".into())), Some(FAILED));
        assert_eq!(eff_status_text(&window(&[])), Some(EFF_NONE));
        assert_eq!(eff_status_text(&window(&[(1, 0, 0)])), None);
        assert_eq!(window_turns(&Load::Loading), None);
    }

    #[test]
    fn fr_l23_eff_zone_is_the_devices_iana_name_or_utc() {
        assert_eq!(zone_or_utc(Some("Asia/Seoul".into())), "Asia/Seoul");
        assert_eq!(zone_or_utc(Some(" Europe/Berlin ".into())), "Europe/Berlin");
        assert_eq!(zone_or_utc(Some("Mars/Olympus".into())), "UTC");
        assert_eq!(zone_or_utc(None), "UTC");
        assert!(local_time_zone().parse::<chrono_tz::Tz>().is_ok());
    }

    #[test]
    fn fr_l23_eff_demo_figures_follow_the_mockup_and_are_marked() {
        let sessions: Vec<(String, String)> =
            (1..=7).map(|i| (format!("demo-s{i}"), "claude-code".to_string())).collect();
        let m = crate::app::demo::members_usage(crate::app::demo::now_ms(), &sessions);
        let tasks: Vec<u64> = m.members.iter().map(|r| r.completed).collect();
        assert_eq!(tasks, [14, 11, 9, 8, 7, 5]);
        let rows = eff_rows(&State::new(), &m);
        assert_eq!(rows[5].tokens_per_task, crate::app::ui::usage::UNKNOWN);
        assert!(eff_caption(true).contains("예시"));
    }

    #[test]
    fn fr_l23_bars_scale_to_the_largest_and_never_vanish() {
        let r = bar_rects(&[4, 2, 1, 0], 100.0, 40.0, 4.0);
        assert_eq!(r.len(), 4);
        // Largest fills the height; its top is 0.
        assert_eq!((r[0].1, r[0].3), (0.0, 40.0));
        assert_eq!(r[1].3, 20.0);
        assert!(r[2].3 >= 2.0);
        assert_eq!(r[3].3, 0.0);
        // Left to right, gap apart, inside the width.
        assert!(r[1].0 > r[0].0 + r[0].2);
        assert!(r[3].0 + r[3].2 <= 100.0 + 0.01);
        assert!(bar_rects(&[], 100.0, 40.0, 4.0).is_empty());
        assert!(
            bar_rects(&[0, 0], 100.0, 40.0, 4.0)
                .iter()
                .all(|b| b.3 == 0.0)
        );
    }

    #[test]
    fn fr_l23_ring_segments_start_at_twelve_and_cover_the_circle() {
        let s = ring_segments(&[1, 1, 2]);
        assert_eq!(s[0].0, -90.0);
        assert_eq!(s[0].1, 90.0);
        assert_eq!(s[1].0, 0.0);
        assert_eq!(s[2].1, 180.0);
        let sum: f32 = s.iter().map(|x| x.1).sum();
        assert!((sum - 360.0).abs() < 0.01);
        assert!(ring_segments(&[0, 0]).is_empty());
        assert_eq!(ring_segments(&[0, 3])[0].1, 0.0);
    }

    #[test]
    fn fr_l23_texts() {
        assert_eq!(computers_line(2, 3), "컴퓨터 2/3 온라인");
        let t = ProjectTile {
            name: "ember".into(),
            total: 3,
            running: 1,
            waiting: 1,
        };
        assert_eq!(project_tile_line(&t), "팀원 3명 · 실행 1 · 대기 1");
    }

    // ---- FR-L26: archived projects excluded from dashboard ----

    #[test]
    fn fr_l26_dashboard_excludes_archived_projects() {
        use crate::core::state::Input;
        use crate::core::wire::{Project, SessionRecord, SessionStatus};

        let mk = |id: &str, project: &str, agent: &str, status: SessionStatus, at: i64| SessionRecord {
            id: id.into(),
            project: project.into(),
            agent: agent.into(),
            agent_unknown: false,
            cwd: format!("/w/{project}"),
            model: None,
            native_id: None,
            status,
            title: format!("title {id}"),
            created_at: 0,
            updated_at: at,
            last_seq: 0,
            account_id: None,
            account_reason: None,
            pinned: false,
            archived: false,
            chat_mode: crate::core::wire::ChatMode::Agent,
            resumed: false,
        };

        let mut s = State::new();
        s.apply(Input::SessionsLoaded(vec![
            mk("a1", "alpha", "claude-code", SessionStatus::Running, 10),
            mk("a2", "alpha", "codex", SessionStatus::Finished, 20),
            mk("b1", "beta", "gemini", SessionStatus::WaitingForApproval, 30),
            mk("b2", "beta", "claude-code", SessionStatus::Running, 40),
        ]));
        s.apply(Input::ProjectsLoaded(vec![
            Project { name: "alpha".into(), archived: false, ..Default::default() },
            Project { name: "beta".into(), archived: true, ..Default::default() },
        ]));

        let counts = status_counts(&s);
        assert_eq!(
            (counts.running, counts.waiting, counts.done, counts.total()),
            (1, 0, 1, 2),
            "archived project sessions are excluded from status_counts"
        );

        let usage = harness_usage(&s);
        assert_eq!(
            usage,
            vec![
                HarnessBar { label: Harness::ClaudeCode.label().to_string(), sessions: 1 },
                HarnessBar { label: Harness::Codex.label().to_string(), sessions: 1 },
            ],
            "archived project sessions are excluded from harness_usage"
        );

        let members = crew(&s, 10);
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].id, "a1");
        assert_eq!(members[0].project, "alpha");

        let tiles = project_tiles(&s, 10);
        assert_eq!(tiles.len(), 1);
        assert_eq!(tiles[0].name, "alpha");
        assert_eq!((tiles[0].total, tiles[0].running, tiles[0].waiting), (2, 1, 0));
    }

    // ---- NFR-L4 ----

    #[test]
    fn nfr_l4_home_text_has_no_plain_da_endings() {
        let mut strings: Vec<String> = vec![
            UNAVAILABLE,
            DEFAULT_PROJECT,
            GREETING,
            COMPOSER_PLACEHOLDER,
            EMPTY_CREW,
            EMPTY_PROJECTS,
            EMPTY_HARNESS_USAGE,
        ]
        .into_iter()
        .map(String::from)
        .collect();
        strings.extend(SUGGESTIONS.iter().map(|s| s.to_string()));
        for h in Harness::ALL {
            for m in modes_for(h) {
                strings.push(m.label().to_string());
            }
        }
        let c = StatusCounts::default();
        for k in kpis(&c, 0, 0, &Load::Loading, &Load::Loading).into_iter().chain(kpis(&c, 0, 0, &window(&[(0, 0, 1)]), &Load::Loading)) {
            strings.push(k.label.to_string());
            strings.push(k.value.clone());
            strings.extend(k.note.clone());
        }
        strings.push(computers_line(1, 2));
        for r in [
            harness_block(Harness::Codex, &[("x".into(), true)], &[]),
            harness_block(Harness::Codex, &[], &["codex".into()]),
        ]
        .into_iter()
        .flatten()
        {
            strings.push(r.to_string());
        }
        for s in strings {
            assert!(
                !s.ends_with('다') || s.ends_with("니다"),
                "{s}"
            );
        }
    }

    #[test]
    fn no_em_dash_in_home_strings() {
        for s in [UNAVAILABLE, GREETING, COMPOSER_PLACEHOLDER] {
            assert!(!s.contains('\u{2014}'));
        }
    }
}
