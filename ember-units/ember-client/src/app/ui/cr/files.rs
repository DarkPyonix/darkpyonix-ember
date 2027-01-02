//! compose-rust version of the Files screen (#220 phase 5; FR-L27, FR-L27.1 to FR-L27.6,
//! `docs/DESIGN.md` section 6.8): file transfer between the user's devices (D24, FR-F).
//!
//! The decisions (devices, the transfer state machine, sizes and speeds, offers, the send
//! blockers, the KPIs) are `ui::files`' plain functions and the [`TransferService`] trait, used
//! as they are. The transfer feature has no server or node API yet (FR-F is Draft), so the
//! screen shows the user's real computers as devices and "준비 중입니다" for the rest;
//! `EMBER_CR_FILES_SAMPLE=1` fills it with sample data so every section can be reviewed.
//!
//! A whole tile is the click target (container `on_click`, compose-rust#372). Files come from the
//! platform's file dialog ([`pick_send_files`], compose-rust#483) or are dropped on a device tile
//! (`FileDropTarget`, compose-rust#485), which opens the send sheet with that device and the files.

#![allow(non_snake_case)]

use std::rc::Rc;

use compose_rust::runtime::{mutable_state_of, remember, MutableState};
use compose_rust::ui as cu;
use compose_rust::ui::Modifier;
use compose_rust::{Alignment, ShapeRole};

use crate::core::state::Computer;

pub use crate::app::ui::files::{
    answer_offer, build_model, share_agents, share_devices, share_file_card, share_tap, ShareTap, SHARE_ACTIONS, SHARE_AGENTS_LABEL, SHARE_NAME_LINES, ShareDot, SHARE_NOTE, connected_count, empty_text, format_bytes, grid, kpis, offer_line,
    path_label, percent, progress_line, send_blocker, sendable_devices, transfer_service,
    offer_card_shown, user_actions, visible_offers, Answer, Device, DeviceKind, Direction, FilesKpi, FilesModel,
    HistoryEntry, HistoryResult, Offer, PathKind, Presence, ReceivedFile, SendDraft, SendTarget,
    Transfer, TransferAction, TransferService, action_button_name, TransferState, FILE_DIALOG_TITLE, file_picker_available, note_file_picker_unavailable, FILE_PICK_REASON, PickOutcome, pick_outcome,
    FILE_PICK_UNAVAILABLE, LOCK_LINE, UNAVAILABLE, clean_member_name, demo_files, is_demo,
};
use crate::app::ui::files::{choose_target, chip_avail, chip_label, chip_rows, chip_text_max_for, chip_width_est, files_line, fit_chip_text, send_state_at, server_status, share_tap_at, tile_tap_notice};
use super::compat::{Banner, CardPart, CardPiece};
use crate::app::model::Tone;
use super::characters::{CharState, Character};
use super::components::{EmberSheetSized, AppButton, ButtonKind, Clickable, EmberCard, EmberSheet, FilterChip, InkIconButton, Label, NamedClickable, NamedDisabled, Pill, PillTone};
use super::home::{fit_label, text_px, CaptureScroll, Cols, Part};
use super::notice;
use super::project::{HeaderGap, ThemeButton};
use super::shell::NavIcon;
use super::theme::*;
use crate::app::services::services;
use crate::app::ui::coexist::{shared_ui, SharedUi};
use crate::app::ui::home::{crew, CrewMember};

macro_rules! line_icon {
    ($d:literal) => {
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"><path d=""#,
            $d,
            r#""/></svg>"#
        )
    };
}

// Heroicons outline paths, as in the mockup's `FL_IC`.
const ICON_PHONE: &str = line_icon!("M10.5 1.5H8.25A2.25 2.25 0 0 0 6 3.75v16.5a2.25 2.25 0 0 0 2.25 2.25h7.5A2.25 2.25 0 0 0 18 20.25V3.75a2.25 2.25 0 0 0-2.25-2.25H13.5m-3 0V3h3V1.5m-3 0h3m-3 18.75h3");
const ICON_TABLET: &str = line_icon!("M10.5 19.5h3m-6.75 2.25h10.5a2.25 2.25 0 0 0 2.25-2.25v-15a2.25 2.25 0 0 0-2.25-2.25H6.75A2.25 2.25 0 0 0 4.5 4.5v15a2.25 2.25 0 0 0 2.25 2.25Z");
const ICON_DESKTOP: &str = line_icon!("M9 17.25v1.007a3 3 0 0 1-.879 2.122L7.5 21h9l-.621-.621A3 3 0 0 1 15 18.257V17.25m6-12V15a2.25 2.25 0 0 1-2.25 2.25H5.25A2.25 2.25 0 0 1 3 15V5.25m18 0A2.25 2.25 0 0 0 18.75 3H5.25A2.25 2.25 0 0 0 3 5.25m18 0V12a2.25 2.25 0 0 1-2.25 2.25H5.25A2.25 2.25 0 0 1 3 12V5.25");
const ICON_LAPTOP: &str = line_icon!("M4.5 15V6.75A1.5 1.5 0 0 1 6 5.25h12a1.5 1.5 0 0 1 1.5 1.5V15M2.25 15h19.5l-.6 1.8a1.5 1.5 0 0 1-1.42 1.02H4.27a1.5 1.5 0 0 1-1.42-1.02L2.25 15Z");
const ICON_SERVER: &str = line_icon!("M21.75 17.25v-.228a4.5 4.5 0 0 0-.12-1.03l-2.268-9.64a3.375 3.375 0 0 0-3.285-2.602H7.923a3.375 3.375 0 0 0-3.285 2.602l-2.268 9.64a4.5 4.5 0 0 0-.12 1.03v.228m19.5 0a3 3 0 0 1-3 3H5.25a3 3 0 0 1-3-3m19.5 0a3 3 0 0 0-3-3H5.25a3 3 0 0 0-3 3m16.5 0h.008v.008h-.008v-.008Zm-3 0h.008v.008h-.008v-.008Z");
const ICON_DOC: &str = line_icon!("M19.5 14.25v-2.625a3.375 3.375 0 0 0-3.375-3.375h-1.5A1.125 1.125 0 0 1 13.5 7.125v-1.5a3.375 3.375 0 0 0-3.375-3.375H8.25m0 12.75h7.5m-7.5 3H12M10.5 2.25H5.625c-.621 0-1.125.504-1.125 1.125v17.25c0 .621.504 1.125 1.125 1.125h12.75c.621 0 1.125-.504 1.125-1.125V11.25a9 9 0 0 0-9-9Z");
const ICON_UP: &str = line_icon!("M12 19.5v-15m0 0l-6 6m6-6l6 6");
const ICON_DOWN: &str = line_icon!("M12 4.5v15m0 0l6-6m-6 6l-6-6");
const ICON_LOCK: &str = line_icon!("M16.5 10.5V6.75a4.5 4.5 0 1 0-9 0v3.75m-.75 11.25h10.5a2.25 2.25 0 0 0 2.25-2.25v-6.75a2.25 2.25 0 0 0-2.25-2.25H6.75a2.25 2.25 0 0 0-2.25 2.25v6.75a2.25 2.25 0 0 0 2.25 2.25Z");
const ICON_CLOCK: &str = line_icon!("M12 7v5l3 2M21 12a9 9 0 11-18 0 9 9 0 0118 0z");
const ICON_FOLDER: &str = include_str!("../../../../assets/nav/folder.svg");
const ICON_CHAT: &str = include_str!("../../../../assets/nav/chat.svg");
const ICON_SHARE: &str = line_icon!("M9 8.25H7.5a2.25 2.25 0 0 0-2.25 2.25v9a2.25 2.25 0 0 0 2.25 2.25h9a2.25 2.25 0 0 0 2.25-2.25v-9a2.25 2.25 0 0 0-2.25-2.25H15m0-3-3-3m0 0-3 3m3-3V15");
const ICON_SWAP: &str = include_str!("../../../../assets/nav/arrows-right-left.svg");

// ---------------------------------------------------------------------------------------------
// Layout decisions and pure helpers
// ---------------------------------------------------------------------------------------------

/// Device tile columns: 4, 2 up to 640 px (`.fl-devgrid`).
pub fn device_cols(width_dp: f32) -> usize {
    if width_dp > 640.0 {
        4
    } else {
        2
    }
}

/// Width of one tile of a grid of `cols` columns in `avail` with `gap` between.
pub fn tile_width(avail: f32, cols: usize, gap: f32) -> f32 {
    let cols = cols.max(1) as f32;
    ((avail - (cols - 1.0) * gap) / cols).max(1.0)
}

/// Rows of an equal-width grid: how many tiles each row has and how many empty columns follow,
/// so a short last row keeps the width of the rows above (device cards are all the same width).
pub fn equal_rows(n: usize, cols: usize) -> Vec<(usize, usize)> {
    let cols = cols.max(1);
    let mut rows = Vec::new();
    let mut left = n;
    while left > 0 {
        let k = left.min(cols);
        rows.push((k, cols - k));
        left -= k;
    }
    rows
}

/// Transfers beside the received files above 1100 px (`.fl-cols`).
pub fn side_by_side(width_dp: f32) -> bool {
    width_dp > 1100.0
}

// More mockup glyphs (`FL_IC`): the file types, pause and play.
const ICON_IMG: &str = line_icon!("m2.25 15.75 5.159-5.159a2.25 2.25 0 0 1 3.182 0l5.159 5.159m-1.5-1.5 1.409-1.409a2.25 2.25 0 0 1 3.182 0l2.909 2.909M3.75 21h16.5A2.25 2.25 0 0 0 22.5 18.75V5.25A2.25 2.25 0 0 0 20.25 3H3.75A2.25 2.25 0 0 0 1.5 5.25v13.5A2.25 2.25 0 0 0 3.75 21Zm10.5-11.25h.008v.008h-.008V9.75Z");
const ICON_VIDEO: &str = line_icon!("m15.75 10.5 4.72-4.72a.75.75 0 0 1 1.28.53v11.38a.75.75 0 0 1-1.28.53l-4.72-4.72M4.5 18.75h9a2.25 2.25 0 0 0 2.25-2.25v-9A2.25 2.25 0 0 0 13.5 5.25h-9A2.25 2.25 0 0 0 2.25 7.5v9a2.25 2.25 0 0 0 2.25 2.25Z");
const ICON_AUDIO: &str = line_icon!("m9 9 10.5-3m0 6.553v3.75a2.25 2.25 0 0 1-1.632 2.163l-1.32.377a1.803 1.803 0 1 1-.99-3.467l2.31-.66a2.25 2.25 0 0 0 1.632-2.163Zm0 0V2.25L9 5.25v10.303m0 0v3.75a2.25 2.25 0 0 1-1.632 2.163l-1.32.377a1.803 1.803 0 0 1-.99-3.467l2.31-.66A2.25 2.25 0 0 0 9 15.553Z");
const ICON_ZIP: &str = line_icon!("m20.25 7.5-.625 10.632a2.25 2.25 0 0 1-2.247 2.118H6.622a2.25 2.25 0 0 1-2.247-2.118L3.75 7.5m8.25 3v6.75m0 0-3-3m3 3 3-3M3.375 7.5h17.25c.621 0 1.125-.504 1.125-1.125v-1.5c0-.621-.504-1.125-1.125-1.125H3.375c-.621 0-1.125.504-1.125 1.125v1.5c0 .621.504 1.125 1.125 1.125Z");
const ICON_PAUSE: &str = line_icon!("M15.75 5.25v13.5m-7.5-13.5v13.5");
/// `.fl-x`: the cancel button's cross (heroicons x-mark, as the mockup's `I("close")`).
const ICON_CANCEL: &str = line_icon!("M6 18 18 6M6 6l12 12");
const ICON_PLAY: &str = line_icon!("M5.25 5.653c0-.856.917-1.398 1.667-.986l11.54 6.347a1.125 1.125 0 0 1 0 1.972l-11.54 6.347a1.125 1.125 0 0 1-1.667-.986V5.653Z");

/// What the device list shows beyond [`Device`]: the system line and when it was last seen. The
/// service does not report them yet, so only the sample fills it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    pub os: String,
    pub seen: String,
}

/// Extra display data keyed by device id, and the times of the received files by index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Extras {
    pub devices: std::collections::HashMap<String, DeviceInfo>,
    pub received_at: Vec<String>,
}

/// The kind of a file, by its extension (`.t-img`, `.t-video`, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Image,
    Video,
    Audio,
    Zip,
    Doc,
}

impl FileKind {
    pub fn of(name: &str) -> FileKind {
        let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "heic" | "webp" | "svg" => FileKind::Image,
            "mov" | "mp4" | "mkv" | "avi" | "webm" => FileKind::Video,
            "mp3" | "wav" | "flac" | "m4a" | "aac" => FileKind::Audio,
            "zip" | "tar" | "gz" | "7z" | "rar" | "tgz" => FileKind::Zip,
            _ => FileKind::Doc,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            FileKind::Image => "이미지",
            FileKind::Video => "동영상",
            FileKind::Audio => "오디오",
            FileKind::Zip => "압축",
            FileKind::Doc => "문서",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            FileKind::Image => ICON_IMG,
            FileKind::Video => ICON_VIDEO,
            FileKind::Audio => ICON_AUDIO,
            FileKind::Zip => ICON_ZIP,
            FileKind::Doc => ICON_DOC,
        }
    }

    /// The colour family of the type chip (`.t-img` sky, `.t-video` red, `.t-audio` orange,
    /// `.t-zip` green, `.t-doc` blue).
    pub fn tone(self) -> PillTone {
        match self {
            FileKind::Image => PillTone::Sky,
            FileKind::Video => PillTone::Red,
            FileKind::Audio => PillTone::Orange,
            FileKind::Zip => PillTone::Green,
            FileKind::Doc => PillTone::Blue,
        }
    }
}

/// A history entry's `when` ("오늘 09:41") as its day and its time.
pub fn split_when(when: &str) -> (&str, &str) {
    when.split_once(' ').unwrap_or(("", when))
}

/// The `shown` entries (their places in `history`) grouped by day, in the order the days first
/// appear.
pub fn history_days<'a>(history: &'a [HistoryEntry], shown: &[usize]) -> Vec<(&'a str, Vec<usize>)> {
    let mut days: Vec<(&str, Vec<usize>)> = Vec::new();
    for i in shown.iter().copied() {
        let day = split_when(&history[i].when).0;
        match days.iter_mut().find(|(d, _)| *d == day) {
            Some((_, v)) => v.push(i),
            None => days.push((day, vec![i])),
        }
    }
    days
}

/// The device names in the history, for the device filter.
pub fn history_devices(history: &[HistoryEntry]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for h in history {
        if !out.contains(&h.device) {
            out.push(h.device.clone());
        }
    }
    out
}

/// The widths of a tile grid's rows, so that a tile spanning several columns lines up with the
/// columns above it: a span of `s` columns is `s * column + (s - 1) * gap` wide. `avail` is the
/// width of the grid; see [`grid_weights`] for the spans.
pub fn grid_widths(n: usize, cols: usize, avail: f32, gap: f32) -> Vec<Vec<f32>> {
    let cols = cols.max(1);
    let column = ((avail - (cols as f32 - 1.0) * gap) / cols as f32).max(1.0);
    grid_weights(n, cols)
        .into_iter()
        .map(|row| row.into_iter().map(|s| s * column + (s - 1.0) * gap).collect())
        .collect()
}


/// The history filter (`.fl-hfilter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryFilter {
    All,
    Sent,
    Received,
    Problems,
}

impl HistoryFilter {
    pub const ALL: [HistoryFilter; 4] = [HistoryFilter::All, HistoryFilter::Sent, HistoryFilter::Received, HistoryFilter::Problems];

    pub fn label(self) -> &'static str {
        match self {
            HistoryFilter::All => "전체",
            HistoryFilter::Sent => "보냄",
            HistoryFilter::Received => "받음",
            HistoryFilter::Problems => "실패와 거절",
        }
    }

    pub fn matches(self, h: &HistoryEntry) -> bool {
        let done = h.result == HistoryResult::Done;
        match self {
            HistoryFilter::All => true,
            HistoryFilter::Sent => done && h.direction == Direction::Send,
            HistoryFilter::Received => done && h.direction == Direction::Receive,
            HistoryFilter::Problems => !done,
        }
    }
}

/// The glyph of a device kind.
fn kind_icon(k: DeviceKind) -> &'static str {
    match k {
        DeviceKind::Phone => ICON_PHONE,
        DeviceKind::Tablet => ICON_TABLET,
        DeviceKind::Laptop => ICON_LAPTOP,
        DeviceKind::Server => ICON_SERVER,
        DeviceKind::Desktop | DeviceKind::Computer => ICON_DESKTOP,
    }
}

fn presence_color(p: Presence, pal: &Palette) -> compose_rust::Color {
    match p {
        Presence::Online => pal.green.strong,
        Presence::Sleeping => pal.orange.strong,
        Presence::Offline | Presence::Unknown => pal.grey.strong,
    }
}

fn presence_tone(p: Presence) -> PillTone {
    match p {
        Presence::Online => PillTone::Green,
        Presence::Sleeping => PillTone::Orange,
        Presence::Offline | Presence::Unknown => PillTone::Grey,
    }
}

fn path_tone(p: PathKind) -> PillTone {
    match p {
        PathKind::Nearby => PillTone::Green,
        PathKind::Direct => PillTone::Blue,
        PathKind::Relay => PillTone::Grey,
    }
}

/// Sample data for `EMBER_CR_FILES_SAMPLE=1`, so the sections the service does not fill yet can
/// be reviewed against the mockup. Never shown otherwise.
pub fn sample_model() -> (FilesModel, Vec<Offer>) {
    let dev = |id: &str, name: &str, kind, presence, path, ms| Device { id: id.into(), name: name.into(), kind, presence, path, latency_ms: ms };
    let devices = vec![
        dev("d1", "macbook-pro", DeviceKind::Laptop, Presence::Online, Some(PathKind::Nearby), Some(3)),
        dev("d2", "BREW의 iPhone", DeviceKind::Phone, Presence::Online, Some(PathKind::Nearby), Some(6)),
        dev("d3", "ws-linux-01", DeviceKind::Server, Presence::Online, Some(PathKind::Direct), Some(18)),
        dev("d4", "iPad Pro", DeviceKind::Tablet, Presence::Online, Some(PathKind::Relay), Some(41)),
        dev("d5", "Pixel 10", DeviceKind::Phone, Presence::Sleeping, None, None),
        dev("d6", "win-desktop", DeviceKind::Desktop, Presence::Offline, None, None),
        dev("d7", "gpu-box", DeviceKind::Server, Presence::Unknown, None, None),
    ];
    let transfers = vec![
        Transfer { id: "t1".into(), name: "design-assets-v8.zip".into(), device: "macbook-pro".into(), direction: Direction::Send, total: 820 << 20, done: 560 << 20, bytes_per_sec: Some(54 << 20), state: TransferState::Sending },
        Transfer { id: "t2".into(), name: "IMG_2041.mov".into(), device: "BREW의 iPhone".into(), direction: Direction::Receive, total: 1_200 << 20, done: 300 << 20, bytes_per_sec: None, state: TransferState::Paused },
    ];
    let received = vec![
        ReceivedFile { name: "screenshot-0925.png".into(), size: 2 << 20, from: "BREW의 iPhone".into() },
        ReceivedFile { name: "notes.pdf".into(), size: 640 << 10, from: "iPad Pro".into() },
    ];
    let now = crate::app::demo::now_ms();
    let history = vec![
        HistoryEntry { name: "release-notes.md".into(), device: "ws-linux-01".into(), direction: Direction::Send, size: 12 << 10, result: HistoryResult::Done, when: "오늘 09:41".into(), timestamp_ms: Some(now - 3 * 3_600_000) },
        HistoryEntry { name: "dump.sql".into(), device: "iPad Pro".into(), direction: Direction::Receive, size: 48 << 20, result: HistoryResult::Failed, when: "어제 22:10".into(), timestamp_ms: Some(now - 86_400_000) },
        HistoryEntry { name: "photo.heic".into(), device: "Pixel 10".into(), direction: Direction::Send, size: 4 << 20, result: HistoryResult::Declined, when: "어제 18:02".into(), timestamp_ms: Some(now - 86_400_000 - 4 * 3_600_000) },
    ];
    let offers = vec![Offer { id: "o1".into(), from: "BREW의 iPhone".into(), files: vec!["IMG_2042.heic".into(), "IMG_2043.heic".into()], total: 9 << 20 }];
    (FilesModel { devices, transfers, received, history, ready: true, lost: false }, offers)
}

/// The sample's system lines, last-seen times and received times.
pub fn sample_extras() -> Extras {
    let info = |os: &str, seen: &str| DeviceInfo { os: os.into(), seen: seen.into() };
    let mut devices = std::collections::HashMap::new();
    devices.insert("d1".to_string(), info("macOS 26", ""));
    devices.insert("d2".to_string(), info("iOS 26 \u{b7} 배터리 64%", ""));
    devices.insert("d3".to_string(), info("Ubuntu 24.04", ""));
    devices.insert("d4".to_string(), info("iPadOS 26 \u{b7} 배터리 88%", ""));
    devices.insert("d5".to_string(), info("Android 17", "12분 전"));
    devices.insert("d6".to_string(), info("Windows 11", "2일 전"));
    devices.insert("d7".to_string(), info("Linux (확인 중)", ""));
    Extras { devices, received_at: vec!["오늘 오전 5:33".into(), "어제 오후 9:12".into()] }
}

// ---------------------------------------------------------------------------------------------
// The screen
// ---------------------------------------------------------------------------------------------

/// `EMBER_CR_FILES_SHEET=send` opens the send sheet at the start, for review captures.
#[derive(Clone)]
pub(super) struct State {
    pub(super) sheet: MutableState<Option<SendDraft>>,
    answered: MutableState<Vec<String>>,
    filter: MutableState<HistoryFilter>,
    /// The history's device filter: 0 is every device, then the devices in the history.
    peer: MutableState<usize>,
    version: MutableState<u64>,
}

impl State {
    pub(super) fn new() -> State {
        State {
            sheet: mutable_state_of((crate::app::capture::is("EMBER_CR_FILES_SHEET", "send")).then(SendDraft::default)),
            answered: mutable_state_of(Vec::new()),
            filter: mutable_state_of(HistoryFilter::All),
            peer: mutable_state_of(0),
            version: mutable_state_of(0),
        }
    }
}

/// The screen with the service's data, or the sample with `EMBER_CR_FILES_SAMPLE=1`.
pub fn FilesScreen() {
    let ui = shared_ui().clone();
    // The service has no change signal yet: redraw with the launcher state.
    let _ = ui.live.launcher.get();
    let svc = transfer_service();
    let demo = is_demo();
    let extras = if demo { sample_extras() } else { Extras::default() };
    let (computers, members): (Vec<Computer>, Vec<CrewMember>) =
        services().client.read(|s| (s.computers().to_vec(), crew(s, 4)));
    let model = build_model(&computers, svc);
    let pending = svc.pending_offers();
    FilesScreenWith(&model, pending, members, &extras);
}

pub fn FilesScreenWith(model: &FilesModel, pending: Vec<Offer>, members: Vec<CrewMember>, extras: &Extras) {
    let ui = shared_ui().clone();
    let st = remember(State::new);
    let _ = st.version.get();
    let svc = transfer_service();
    let (computers, _): (Vec<Computer>, _) = services().client.read(|s| (s.computers().to_vec(), ()));
    let live_model = if st.version.get() > 0 {
        build_model(&computers, svc)
    } else {
        model.clone()
    };
    let live_pending = if st.version.get() > 0 {
        svc.pending_offers()
    } else {
        pending
    };
    // `EMBER_CR_FILES_SHEET=share` opens the share sheet at the start, for review captures.
    let share_open = remember(|| mutable_state_of(crate::app::capture::is("EMBER_CR_FILES_SHEET", "share")));
    let window = crate::app::ui::window_size::current_window_size();
    let w = window.width_dp;
    let compact = w <= 560.0;
    let pad = page_pad(w);
    let cells = kpi_cells(&live_model);
    let (live_model, members, extras) = (Rc::new(live_model), Rc::new(members), Rc::new(extras.clone()));
    let history = Rc::new(HistoryView::new(&live_model.history, st.filter.get(), st.peer.get(), w));
    let offers = visible_offers(&live_pending, &st.answered.get());
    let ready = live_model.ready;
    let page_list = cu::remember_lazy_list_state();
    match capture_scroll(crate::app::capture::env("EMBER_CR_SCROLL").as_deref()) {
        Some(CaptureScroll::End) => ListToEnd(page_list.clone(), HISTORY_ITEM + history.lines.len()),
        Some(CaptureScroll::To(dp)) => ListToOnce(page_list.clone(), dp),
        None => {}
    }

    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().fill_max_width().fill_max_height(), {
        // The page is one list, so the history makes only the lines in view (NFR-L8): a card in a
        // scrolling page has no height of its own to keep a list in.
        let (page_model, page_members, page_st, page_ui) = (live_model.clone(), members.clone(), st.clone(), ui.clone());
        { use ::compose_rust::ui::LazyColumn; LazyColumn!(state = page_list, modifier = Modifier::new().fill_max_width().fill_max_height(), content = move |page| {
            // A block of the page: the padding at its sides, and 20 under it.
            let block = move |top: f32| Modifier::new().fill_max_width().padding_each(pad, top, pad, SP[4]);
            let (model, st, ui) = (page_model.clone(), page_st.clone(), page_ui.clone());
            page.item(move || {
                { use ::compose_rust::ui::Column; Column!(spacing = SP[4], modifier = block(pad), {
                    // On a phone the header keeps the menu button's room beside the title.
                    let subtitle = "연결된 모든 장비 사이에서 파일을 주고받습니다. 휴대폰과 태블릿도 포함됩니다.";
                    let secondary = || {
                        ShareButton(compact, {
                            let o = share_open;
                            move || o.set(true)
                        });
                        ThemeButton(&ui);
                    };
                    let primary = || {
                        let s = st.sheet;
                        let open = move || s.set(Some(SendDraft::default()));
                        if compact {
                            InkIconButton(crate::app::ui::cr::conversation::ICON_SEND_SVG, "보내기", open);
                        } else {
                            AppButton("보내기", Some(crate::app::ui::cr::conversation::ICON_SEND_SVG), ButtonKind::Primary, false, true, false, open);
                        }
                    };
                    if compact || w > 900.0 {
                        HeaderGap("파일", subtitle, compact, compact, 6.0, compact, || {
                            secondary();
                            primary();
                        });
                    } else {
                        { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
                            { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                                { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().weight(1.0), {
                                    Label("파일", Fs::Xl2, PAGE_TITLE_WEIGHT, None, Some(1));
                                }) };
                                secondary();
                            }) };
                            Label(subtitle, Fs::Xs, Weight::Regular, Some(paint(ember_theme().palette.muted)), Some(2));
                            primary();
                        }) };
                    }
                    // The lost server, said on the screen and not only in the send sheet (FR-L27.9).
                    if let Some(line) = server_status(&model) {
                        Banner(&line, Tone::Error);
                    }
                }) };
            });
            page.item(move || {
                { use ::compose_rust::ui::Column; Column!(modifier = block(0.0), {
                    Cols(
                        if w > 1279.0 { 4 } else { 2 },
                        SP[4],
                        cells.iter().map(|c| -> Part { Box::new(move || KpiView(c, compact)) }).collect(),
                    );
                }) };
            });
            let (model, extras_stage, st, ui) = (page_model.clone(), extras.clone(), page_st.clone(), page_ui.clone());
            page.item(move || {
                { use ::compose_rust::ui::Column; Column!(modifier = block(0.0), {
                    Stage(&model, &page_members, &extras_stage, &st, &ui, w);
                }) };
            });
            let (model, st) = (page_model.clone(), page_st.clone());
            page.item(move || {
                let transfers = || TransfersCard(&model, &st, ready);
                let received = || ReceivedCard(&model, &extras, ready, w);
                if side_by_side(w) {
                    { use ::compose_rust::ui::Row; Row!(spacing = SP[4], modifier = block(0.0), {
                        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.1), content = transfers) };
                        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), content = received) };
                    }) };
                } else {
                    { use ::compose_rust::ui::Column; Column!(spacing = SP[4], modifier = block(0.0), {
                        transfers();
                        received();
                    }) };
                }
            });
            let (model, st, head, count) = (page_model.clone(), page_st.clone(), history.clone(), history.lines.len());
            page.item(move || {
                let none_yet = model.history.is_empty();
                let card = || HistoryHead(&head, none_yet, &st, ready, w);
                let bottom = if count == 0 { pad } else { 0.0 };
                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width().padding_each(pad, 0.0, pad, bottom), {
                    if count == 0 {
                        EmberCard(false, true, None, None, None, card);
                    } else {
                        CardPiece(CardPart::Top, 0.0, (PAD_CARD_H, PAD_CARD_V), card);
                    }
                }) };
            });
            page.items(count, move |i| {
                let bottom = if i + 1 == count { pad } else { 0.0 };
                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width().padding_each(pad, 0.0, pad, bottom), {
                    CardPiece(CardPart::of_row(i, count), SP[2], (PAD_CARD_H, PAD_CARD_V), || {
                        HistoryLineRow(&page_model.history, history.lines[i], w);
                    });
                }) };
            });
        }) };
        // The incoming offer floats over the page, at the top right (above the tab bar on a phone),
        // and waits while a sheet is open: drawn above the sheet's scrim it stayed bright (F8).
        let sheet_open = st.sheet.get().is_some();
        if let Some(offer) = offers.first().filter(|_| offer_card_shown(true, sheet_open, share_open.get())) {
            OfferCard(offer, &live_pending, &live_model.devices, &st, w);
        }
        // The lists stay when the server is lost; only sending is blocked (FR-L27.8), and the
        // sheets say it is the server (FR-L27.9).
        let can_send = ready && transfer_service().can_send();
        let lost = live_model.lost;
        SendSheet(&st, &live_model.devices, &members, can_send, lost, w);
        ShareSheet(&share_open, &live_model.devices, &members, can_send, lost);
    }) };
}

/// The page's list item of the history card's head: after the header, the KPIs, the devices and the
/// transfers.
const HISTORY_ITEM: usize = 4;

/// Scrolls `list` to `dp` when it enters the composition (review captures). The Renderer stops at
/// the end of the list.
#[compose_rust::runtime::Composable]
fn ListToOnce(list: cu::LazyListState, dp: f32) {
    compose_rust::runtime::launched_effect(dp.to_bits(), move || async move { list.scroll_to_item(0, dp) });
}

/// Brings `list` to its end, which is item `last` (review captures). The rows on the way are made
/// as they come into view, so it asks again until the end is there, and then leaves the list to the
/// person.
#[compose_rust::runtime::Composable]
fn ListToEnd(list: cu::LazyListState, last: usize) {
    let arrived = remember(|| mutable_state_of(false));
    let (row, _, more) = (list.first_visible_item(), list.first_visible_item_offset(), list.can_scroll_forward());
    compose_rust::runtime::side_effect(move || {
        if arrived.get_untracked() {
            return;
        }
        if row > 0 && !more {
            arrived.set(true);
        } else {
            list.scroll_to_item(last, 0.0);
        }
    });
}

/// The page padding: 16 on a phone, 24 up to 1279, 32 above.
pub fn page_pad(width_dp: f32) -> f32 {
    if width_dp <= 560.0 {
        SP[3]
    } else if width_dp <= 1279.0 {
        SP[5]
    } else {
        SP[6]
    }
}


/// Where `EMBER_CR_SCROLL=<dp|bottom|agents|tray|transfers|history>` starts the screen for
/// review captures: the page's list scrolls there (`LazyListState::scroll_to_item`). Named starts
/// put that block at the top, by the estimated heights of the blocks above it.
fn capture_scroll(value: Option<&str>) -> Option<CaptureScroll> {
    let to = match value.map(str::trim)? {
        "bottom" => return Some(CaptureScroll::End),
        "agents" => EST_HEAD + EST_DEVICES,
        "tray" => EST_HEAD + EST_DEVICES + EST_AGENTS,
        "transfers" => EST_HEAD + EST_DEVICES + EST_AGENTS + EST_TRAY,
        "history" => EST_HEAD + EST_DEVICES + EST_AGENTS + EST_TRAY + EST_TRANSFERS,
        n => n.parse::<f32>().ok()?,
    };
    (to > 0.0).then_some(CaptureScroll::To(to))
}

/// Estimated heights of the blocks, for the named starts of [`capture_scroll`].
const EST_HEAD: f32 = 230.0;
const EST_DEVICES: f32 = 470.0;
const EST_AGENTS: f32 = 250.0;
const EST_TRAY: f32 = 130.0;
const EST_TRANSFERS: f32 = 330.0;

/// One KPI of the strip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KpiCell {
    pub label: &'static str,
    pub value: String,
    pub unit: &'static str,
    /// A pill beside the value (`전체 7`, `멈춤 1`).
    pub pill: Option<(String, PillTone)>,
    /// A meter under the value, in percent (the direct connection ratio).
    pub meter: Option<u32>,
    pub available: bool,
}

/// The four KPIs as the mockup draws them. What the service cannot say is "준비 중입니다".
pub fn kpi_cells(m: &FilesModel) -> [KpiCell; 4] {
    kpi_cells_at(m, crate::app::demo::now_ms())
}

/// [`kpi_cells`] evaluated at `now_ms`.
pub fn kpi_cells_at(m: &FilesModel, now_ms: i64) -> [KpiCell; 4] {
    let base = crate::app::ui::files::kpis_at(m, now_ms);
    let unavailable = |label| KpiCell { label, value: UNAVAILABLE.to_string(), unit: "", pill: None, meter: None, available: false };
    let running = m.transfers.iter().filter(|t| matches!(t.state, TransferState::Sending | TransferState::Queued)).count();
    let stopped = m.transfers.iter().filter(|t| matches!(t.state, TransferState::Paused | TransferState::Failed)).count();
    let active = if m.ready {
        KpiCell {
            label: "지금 전송 중",
            value: running.to_string(),
            unit: "",
            pill: Some(if stopped > 0 { (format!("멈춤 {stopped}"), PillTone::Blue) } else { ("모두 진행".to_string(), PillTone::Grey) }),
            meter: None,
            available: true,
        }
    } else {
        unavailable("지금 전송 중")
    };
    let sent_week = if base[2].available {
        KpiCell {
            label: "이번 주 보낸 용량",
            value: base[2].value.clone(),
            unit: "",
            pill: None,
            meter: None,
            available: true,
        }
    } else {
        unavailable("이번 주 보낸 용량")
    };
    let direct = match base[3].value.strip_suffix('%').and_then(|v| v.parse::<u32>().ok()).filter(|_| base[3].available) {
        Some(p) => KpiCell { label: "직접 연결 비율", value: p.to_string(), unit: "%", pill: None, meter: Some(p), available: true },
        None => unavailable("직접 연결 비율"),
    };
    [
        KpiCell {
            label: "연결된 장비",
            value: connected_count(&m.devices).to_string(),
            unit: "",
            pill: Some((format!("전체 {}", m.devices.len()), PillTone::Green)),
            meter: None,
            available: true,
        },
        active,
        sent_week,
        direct,
    ]
}

/// The row weights of a tile grid: equal, except that a last row of three tiles in four columns
/// gives its last tile two, one of two tiles gives its last three, and an odd last tile of two
/// columns takes both (`.fl-devgrid>.fl-dev:last-child:nth-child(...)`).
pub fn grid_weights(n: usize, cols: usize) -> Vec<Vec<f32>> {
    let cols = cols.max(1);
    let mut rows: Vec<Vec<f32>> = Vec::new();
    let mut left = n;
    while left > 0 {
        let k = left.min(cols);
        let mut row = vec![1.0; k];
        if k < cols {
            let extra = (cols - k) as f32;
            if let Some(last) = row.last_mut() {
                *last += extra;
            }
        }
        rows.push(row);
        left -= k;
    }
    rows
}

/// A grid of tiles. With `span_last` a short last row stretches by [`grid_widths`] so spanning
/// tiles line up with the columns above; without it the tiles keep the column width and empty
/// columns fill the row ([`equal_rows`]).
fn TileGrid<'a>(cols: usize, gap: f32, avail: f32, span_last: bool, tiles: Vec<Part<'a>>) {
    // The rows measured 15 apart for a 12 gap: the toolkit's rows run about 3 dp taller.
    { use ::compose_rust::ui::Column; Column!(spacing = (gap - 3.0).max(0.0), modifier = Modifier::new().fill_max_width(), {
        let mut it = tiles.into_iter();
        if span_last {
            for row in grid_widths(it.len(), cols, avail, gap) {
                { use ::compose_rust::ui::Row; Row!(spacing = gap, modifier = Modifier::new().fill_max_width(), {
                    for wt in row {
                        if let Some(tile) = it.next() {
                            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(wt), content = tile) };
                        }
                    }
                }) };
            }
        } else {
            for (k, empty) in equal_rows(it.len(), cols) {
                { use ::compose_rust::ui::Row; Row!(spacing = gap, modifier = Modifier::new().fill_max_width(), {
                    for _ in 0..k {
                        if let Some(tile) = it.next() {
                            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), content = tile) };
                        }
                    }
                    for _ in 0..empty {
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                    }
                }) };
            }
        }
    }) };
}

/// A KPI number's type step: 28 (`--fs-2xl`), 18 on a phone (`.kpi .v{font-size:var(--fs-xl)}`
/// at 560 px and below, review F5).
pub fn kpi_value_fs(compact: bool) -> Fs {
    if compact { Fs::Xl } else { Fs::Xl2 }
}

/// A KPI: the label, the number with its small unit and pill, and the green meter.
fn KpiView(c: &KpiCell, compact: bool) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Column; Column!(spacing = 0.0, modifier = Modifier::new().fill_max_width(), {
        Label(c.label, Fs::Md, Weight::Regular, Some(paint(p.muted)), Some(1));
        if c.available {
            { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, {
                { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, {
                    Label(&c.value, kpi_value_fs(compact), Weight::Regular, None, Some(1));
                    if !c.unit.is_empty() {
                        Label(c.unit, Fs::Md, Weight::Medium, Some(paint(p.muted)), Some(1));
                    }
                }) };
                if let Some((text, tone)) = &c.pill {
                    Pill(text, *tone, true);
                }
            }) };
            if let Some(pct) = c.meter {
                // `.fl-meter`: a 6 px track with the green fill.
                { use ::compose_rust::ui::Row; Row!(modifier = Modifier::new().fill_max_width().height(6.0).background(paint(p.track)).shape_role(ShapeRole::Full), {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight((pct as f32).max(0.5)).height(6.0).background(paint(p.green.strong)).shape_role(ShapeRole::Full)) };
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight((100 - pct.min(100)) as f32 + 0.001)) };
                }) };
            }
        } else {
            Label(&c.value, Fs::Md, Weight::Regular, Some(paint(p.muted)), Some(1));
        }
    }) };
}

/// 장비: my devices, the agents and the tray, in one card (`.fl-stage`).
fn Stage(model: &FilesModel, members: &[CrewMember], extras: &Extras, st: &State, ui: &SharedUi, w: f32) {
    let p = ember_theme().palette;
    let ready = model.ready;
    super::components::EmberCard(false, true, None, None, None, || {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[3], modifier = Modifier::new().fill_max_width(), {
            let cols = device_cols(w);
            // The card's inner width, for the spanning tiles to line up with the columns.
            let avail = super::home::content_width(w, page_pad(w)) - 2.0 * PAD_CARD_H;
            let demo = is_demo();
            let sender = if demo { "mac-mini".to_string() } else { crate::app::terminal_stream::device_name() };
            { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                NavIcon(ICON_DESKTOP, p.text_2.to_argb(), 28.0);
                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
                    Label("보내는 장비", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                    Label(&sender, Fs::Xl, Weight::Semibold, None, Some(1));
                }) };
                if model.lost {
                    Pill("오프라인", PillTone::Red, true);
                } else if demo {
                    super::home::Dot(p.green.strong);
                    Label("근처 장비를 찾는 중입니다", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
                }
            }) };
            if model.devices.is_empty() {
                Label(empty_text(crate::app::ui::files::Section::Devices, ready), Fs::Md, Weight::Regular, Some(paint(p.muted)), None);
            }
            TileGrid(
                cols,
                SP[2],
                avail,
                false,
                model
                    .devices
                    .iter()
                    .map(|d| -> Part {
                        let s = st.sheet;
                        let d_id = d.id.clone();
                        let d_name = d.name.clone();
                        let presence = d.presence;
                        let lost = model.lost;
                        let demo = is_demo();
                        let tile_device = d.clone();
                        Box::new(move || {
                            DeviceTile(&tile_device, extras.devices.get(&tile_device.id), move |dropped: Vec<String>| {
                                if let Some(why) = tile_tap_notice(lost, presence, &d_name) {
                                    notice::post(why);
                                } else if let Some(draft) = drop_draft(&d_id, &dropped) {
                                    s.set(Some(draft));
                                } else {
                                    let initial_files = if demo {
                                        vec![demo_files()[0].to_string()]
                                    } else {
                                        Vec::new()
                                    };
                                    s.set(Some(SendDraft {
                                        target: Some(SendTarget::Device(d_id.clone())),
                                        files: initial_files,
                                    }));
                                }
                            })
                        })
                    })
                    .collect(),
            );
            // The title and its hint share a line, the hint wrapping below on a phone.
            { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                Label("에이전트에게 보내기", Fs::Lg, Weight::Semibold, None, Some(1));
                if w > 900.0 {
                    Label("팀원이 일하는 컴퓨터의 작업 폴더로 보내고 그 대화에 첨부합니다", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                }
            }) };
            if w <= 900.0 {
                Label("팀원이 일하는 컴퓨터의 작업 폴더로 보내고 그 대화에 첨부합니다", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
            }
            if members.is_empty() {
                Label(empty_text(crate::app::ui::files::Section::Agents, ready), Fs::Md, Weight::Regular, Some(paint(p.muted)), None);
            }
            let a_cols = cols;
            let text_w = tile_width(avail, a_cols, SP[2]) - 2.0 * SP[2] - 2.0;
            TileGrid(
                a_cols,
                SP[2],
                avail,
                true,
                members
                    .iter()
                    .map(|m| -> Part { Box::new(move || AgentTile(m, ui, text_w)) })
                    .collect(),
            );
            // `.fl-tray`: the files to send.
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().fill_max_width().height(1.0).background(paint(p.line))) };
            { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                Label("보낼 파일", Fs::Md, Weight::Semibold, None, Some(1));
                Label(if w > 560.0 { "장비를 누르면 받는 곳을 고르고 파일을 보냅니다." } else { "장비를 누르면 보낼 파일을 고릅니다." }, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
            }) };
            let demo = is_demo();
            let can_pick = file_picker_available() || demo;
            let (s, version) = (st.sheet, st.version);
            { use ::compose_rust::ui::Column; Column!(spacing = SP[1], {
                AppButton("파일 고르기", Some(crate::app::ui::cr::shell::ICON_PLUS_SVG), ButtonKind::Default, true, can_pick, false, move || {
                    if demo {
                        s.set(Some(SendDraft {
                            target: None,
                            files: vec![demo_files()[0].to_string()],
                        }));
                    } else {
                        let (s, version) = (s, version);
                        pick_send_files(move |draft| s.set(Some(draft)), move || version.set(version.get_untracked() + 1));
                    }
                });
                if !can_pick {
                    Label(FILE_PICK_REASON, Fs::Xs, Weight::Regular, Some(paint(p.text_2)), Some(2));
                }
            }) };
        }) };
    });
}

/// Opens the platform's file dialog for the files to send. The Renderer shows its own panel where
/// it has one (macOS and Windows) and answers "unavailable" where it has none; that answer is
/// remembered ([`note_file_picker_unavailable`]), said once, and `redraw` lets the screen stop
/// offering the dialog.
fn pick_send_files(on_pick: impl FnOnce(SendDraft) + 'static, redraw: impl FnOnce() + 'static) {
    compose_rust::FileDialog::open_files().title(FILE_DIALOG_TITLE).show(move |result| {
        let available = !matches!(result, compose_rust::FileDialogResult::Unavailable);
        let outcome = match result {
            compose_rust::FileDialogResult::Chosen { paths, .. } => pick_outcome(Some(paths), true),
            compose_rust::FileDialogResult::Cancelled => pick_outcome(None, true),
            compose_rust::FileDialogResult::Unavailable => pick_outcome(None, false),
        };
        match outcome {
            PickOutcome::Draft(draft) => on_pick(draft),
            PickOutcome::Nothing => {}
            PickOutcome::Say(why) => {
                if !available {
                    note_file_picker_unavailable();
                    redraw();
                }
                notice::post(why);
            }
        }
    });
}

/// The send sheet's draft for files dropped on the device `target` (`.fl-dev` drop, `files.js`
/// `flSend`); `None` when the drop carried no path.
pub fn drop_draft(target: &str, dropped: &[String]) -> Option<SendDraft> {
    (!dropped.is_empty()).then(|| SendDraft { target: Some(SendTarget::Device(target.to_string())), files: dropped.to_vec() })
}

/// "근처", "직접 연결" or "릴레이".
pub fn path_name(p: PathKind) -> &'static str {
    match p {
        PathKind::Nearby => "근처",
        PathKind::Direct => "직접 연결",
        PathKind::Relay => "릴레이",
    }
}

/// `.fl-dev`: a device card: the kind glyph with its presence dot, the name, the system line, and
/// the path pill with the latency beside it (or the state and when it was last seen). The whole
/// tile sends to the device (it opens the send sheet), as in the mockup. The tile is the
/// container's `on_click` (compose-rust#372); its text names it. Files dropped on it
/// (`FileDropTarget`, compose-rust#485) go to `on_send` with their paths; a tap sends none.
fn DeviceTile(d: &Device, info: Option<&DeviceInfo>, on_send: impl FnMut(Vec<String>) + 'static) {
    let p = ember_theme().palette;
    let on_send = std::rc::Rc::new(std::cell::RefCell::new(on_send));
    let on_drop = on_send.clone();
    let m = Modifier::new().fill_max_width().background(paint(p.surface)).border(1.0, paint(p.line)).squircle(CORNER_LG).padding(SP[3]);
    let offline = matches!(d.presence, Presence::Offline | Presence::Unknown);
    let sub = info.map(|i| i.os.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| d.kind.label().to_string());
    { use ::compose_rust::ui::FileDropTarget; FileDropTarget!(move |drop: compose_rust::FileDrop| (*on_drop.borrow_mut())(drop.paths().to_vec()), modifier = Modifier::new().fill_max_width(), content = move || {
    Clickable(if offline { m.alpha(0.62) } else { m }, Alignment::TopStart, move || (*on_send.borrow_mut())(Vec::new()), || {
        { use ::compose_rust::ui::Column; Column!(spacing = 2.0, modifier = Modifier::new().fill_max_width(), {
            { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().size(48.0, 48.0), {
                { use ::compose_rust::ui::Box; Box!(alignment = Alignment::Center, modifier = Modifier::new().size(48.0, 48.0).background(paint(p.surface_2)).border(1.0, paint(p.line)).shape_role(ShapeRole::Full), content = || NavIcon(kind_icon(d.kind), p.text.to_argb(), 24.0)) };
                { use ::compose_rust::ui::Box; Box!(alignment = Alignment::BottomEnd, modifier = Modifier::new().size(48.0, 48.0), {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().size(12.0, 12.0).background(paint(presence_color(d.presence, p))).border(2.0, paint(p.surface)).shape_role(ShapeRole::Full)) };
                }) };
            }) };
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(SP[1])) };
            Label(&fit_label(&d.name, 150.0, Fs::Md.size()), Fs::Md, Weight::Semibold, None, Some(1));
            // The system line wraps to a second line rather than losing the battery level.
            Label(&sub, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(SP[1])) };
            // The foot: the path pill and the latency as plain text; sleeping, offline and
            // unknown devices show their state and when they were last seen.
            let seen = info.map(|i| i.seen.clone()).unwrap_or_default();
            { use ::compose_rust::ui::Row; Row!(spacing = SP[0], alignment = Alignment::CenterStart, content = || match (d.presence, d.path) {
                (Presence::Online, Some(path)) => {
                    Pill(path_name(path), path_tone(path), false);
                    if let Some(ms) = d.latency_ms {
                        Label(&format!("{ms} ms"), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                    }
                }
                (presence, _) => {
                    Pill(presence.label(), presence_tone(presence), false);
                    if !seen.is_empty() {
                        Label(&seen, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                    }
                }
            }) };
            // The measured card is 167 px; the toolkit's line boxes leave it about 3 short.
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(3.0)) };
        }) };
    });
    }) };
}

/// The computer an agent's session runs on (FR-X7b).
pub fn agent_host(session_id: &str) -> String {
    services().client.read(|s| crate::app::ui::project::session_computer_name(s, session_id))
}

/// An agent's tile: its character (48 px, as the mockup's `.fl-dev-ic.bot`), name, computer and
/// task, and its status. Clicking the tile opens its conversation (`ui.open_conversation`), as in
/// the mockup; sending to an agent stays in the top "보내기" send sheet. The tile is the
/// container's `on_click` (compose-rust#372).
fn AgentTile(m: &CrewMember, ui: &SharedUi, text_w: f32) {
    let p = ember_theme().palette;
    let open_id = m.id.clone();
    let ui_open = ui.clone();
    let name = clean_member_name(&m.project, &m.agent, &m.title);
    let state = if m.waiting { CharState::Wait } else { CharState::Run };
    let host = agent_host(&m.id);
    Clickable(
        Modifier::new().fill_max_width().background(paint(p.surface)).border(1.0, paint(p.line)).squircle(CORNER_LG).padding(SP[3]),
        Alignment::TopStart,
        move || ui_open.open_conversation(&open_id),
        || {
            { use ::compose_rust::ui::Column; Column!(spacing = 2.0, modifier = Modifier::new().fill_max_width(), {
                Character(&m.agent, false, 48.0, &name, &m.project, state, None);
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(SP[1])) };
                Label(&fit_label(&name, text_w, Fs::Md.size()), Fs::Md, Weight::Semibold, None, Some(1));
                Label(&fit_label(&host, text_w, Fs::Xs.size()), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                Label(&fit_label(&m.title, text_w, Fs::Xs.size()), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(SP[1])) };
                if m.waiting {
                    Pill("승인 대기", PillTone::Orange, false);
                } else {
                    Pill("실행 중", PillTone::Blue, false);
                }
            }) };
        },
    );
}

/// The receiving computer's folder for received files, from its transfer settings (`FR-F8`);
/// `None` until the service has read them, and then no folder is shown.
fn inbox() -> Option<String> {
    transfer_service().inbox()
}

/// The notice when a received file is not in its folder any more (`FR-F8`).
pub const RECEIVED_FILE_MISSING: &str = crate::core::transfers::ReceivedFileError::Missing.text_ko();
/// The notice when the OS could not open a received file.
pub const RECEIVED_FILE_OPEN_FAILED: &str = "파일을 열 수 없습니다";
/// The notice when the OS could not show a received file in its folder.
pub const RECEIVED_FILE_REVEAL_FAILED: &str = "폴더를 열 수 없습니다";

/// The file `name` (the path below the received-files folder, with `/`, as the server lists it)
/// inside `inbox` (`FR-F8`). `None` for a folder that is not absolute or a name that is empty,
/// absolute or climbs out of the folder, so nothing outside the received-files folder is opened.
pub fn received_path(inbox: &str, name: &str) -> Option<std::path::PathBuf> {
    use std::path::{Component, Path};
    let dir = Path::new(inbox.trim());
    if !dir.is_absolute() || name.contains('\\') || name.contains('\0') {
        return None;
    }
    let mut out = dir.to_path_buf();
    let mut parts = 0;
    for part in name.split('/') {
        let mut comps = Path::new(part).components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(c)), None) => out.push(c),
            _ => return None,
        }
        parts += 1;
    }
    (parts > 0).then_some(out)
}

/// Whether the receiving computer is this device: the app reaches its main server over plain
/// HTTP on a loopback address (`localhost`, `127.0.0.0/8`, `::1`). Only then is a received file
/// a file on this device that the OS can open or show (`FR-F8`).
pub fn receiver_is_this_device(server_url: &str, over_transport: bool) -> bool {
    if over_transport {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(server_url) else { return false };
    let Some(host) = url.host_str() else { return false };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => host.eq_ignore_ascii_case("localhost"),
    }
}

/// The OS command that shows `path` selected in its folder (`FR-F8`): Finder's `open -R`,
/// Explorer's `/select,`, or the folder itself with `xdg-open`. Never a shell. `os` is the
/// running platform's name (`std::env::consts::OS`), passed in so no `cfg` picks it (FR-D3).
pub fn reveal_file_command(os: &str, path: &std::path::Path) -> (&'static str, Vec<std::ffi::OsString>) {
    use std::ffi::OsString;
    match os {
        "macos" => ("open", vec![OsString::from("-R"), path.as_os_str().to_os_string()]),
        "windows" => {
            let mut arg = OsString::from("/select,");
            arg.push(path.as_os_str());
            ("explorer", vec![arg])
        }
        _ => {
            let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(path);
            ("xdg-open", vec![dir.as_os_str().to_os_string()])
        }
    }
}

/// Opens a received file with the OS handler; a missing file is said, not passed to the OS.
pub fn open_received_file(path: &std::path::Path) -> Result<(), &'static str> {
    if !path.is_file() {
        return Err(RECEIVED_FILE_MISSING);
    }
    let target = path.to_str().ok_or(RECEIVED_FILE_OPEN_FAILED)?;
    ember_platform::open::url(target).map_err(|e| {
        tracing::warn!("opening a received file failed: {e}");
        RECEIVED_FILE_OPEN_FAILED
    })
}

/// Shows a received file in the OS file manager; a missing file is said, not passed to the OS.
pub fn reveal_received_file(path: &std::path::Path) -> Result<(), &'static str> {
    if !path.is_file() {
        return Err(RECEIVED_FILE_MISSING);
    }
    let (program, args) = reveal_file_command(std::env::consts::OS, path);
    let mut cmd = std::process::Command::new(program);
    #[cfg(windows)]
    {
        // Explorer parses `/select,` itself and refuses the whole argument quoted, which std
        // would do for a path with a space.
        use std::os::windows::process::CommandExt;
        let _ = args;
        cmd.raw_arg(format!("/select,\"{}\"", path.display()));
    }
    #[cfg(not(windows))]
    cmd.args(&args);
    cmd.spawn().map(|_| ()).map_err(|e| {
        tracing::warn!("revealing a received file failed: {e}");
        RECEIVED_FILE_REVEAL_FAILED
    })
}

/// Where 열기 and 폴더에서 보기 find a received file's bytes (`FR-F8`).
#[derive(Debug, Clone, PartialEq, Eq)]
enum ReceivedAt {
    /// The receiving computer is this device: the file itself.
    Here(std::path::PathBuf),
    /// The receiving computer is another device: a copy downloaded into this device's cache
    /// (#1221).
    Remote,
}

/// Where the received file `name` is reached; `None` in the demo and before the receiving
/// computer's folder is known (`FR-F8`).
fn received_at(name: &str) -> Option<ReceivedAt> {
    let s = crate::app::services::try_services()?;
    if s.demo.is_some() {
        return None;
    }
    let inbox = inbox()?;
    if receiver_is_this_device(&s.config.server_url, s.client.api().peer().is_some()) {
        return received_path(&inbox, name).map(ReceivedAt::Here);
    }
    Some(ReceivedAt::Remote)
}

/// This device's cache folder for files it downloads (`FR-F8`, #1221): the OS cache folder's
/// `ember/`, else `cache/` in the app's data folder. `None` when neither is an absolute folder.
pub fn cache_root(os_cache: Option<std::path::PathBuf>, data_dir: Option<&std::path::Path>) -> Option<std::path::PathBuf> {
    os_cache
        .map(|d| d.join("ember"))
        .or_else(|| data_dir.map(|d| d.join("cache")))
        .filter(|d| d.is_absolute())
}

/// One folder name per server, from its base URL (`http://host:port` or `peer:<id>`): every
/// character other than an ASCII letter, a digit, `.` or `-` becomes `_`, so the name is safe
/// on every OS and two servers do not share their cached copies.
pub fn server_cache_key(server_url: &str) -> String {
    let key: String = server_url
        .trim_end_matches('/')
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' })
        .collect();
    if key.is_empty() || key.chars().all(|c| c == '.') { "_".into() } else { key }
}

/// Where the downloaded copy of the received file `name` goes:
/// `<cache>/received/<server>/<name>`, with the same rules as [`received_path`].
pub fn received_cache_path(cache: &std::path::Path, server_url: &str, name: &str) -> Option<std::path::PathBuf> {
    let folder = cache.join("received").join(server_cache_key(server_url));
    received_path(folder.to_str()?, name)
}

/// The received files being downloaded, by name, with the bytes so far and the total.
#[derive(Debug, Default)]
pub struct Downloads(std::collections::HashMap<String, (u64, Option<u64>)>);

impl Downloads {
    /// Starts `name`; `false` when it is already downloading, so a second tap starts nothing.
    pub fn begin(&mut self, name: &str) -> bool {
        if self.0.contains_key(name) {
            return false;
        }
        self.0.insert(name.to_string(), (0, None));
        true
    }

    pub fn set(&mut self, name: &str, done: u64, total: Option<u64>) {
        if let Some(p) = self.0.get_mut(name) {
            *p = (done, total);
        }
    }

    pub fn end(&mut self, name: &str) {
        self.0.remove(name);
    }

    pub fn progress(&self, name: &str) -> Option<(u64, Option<u64>)> {
        self.0.get(name).copied()
    }
}

fn downloads() -> std::sync::MutexGuard<'static, Downloads> {
    static DOWNLOADS: std::sync::OnceLock<std::sync::Mutex<Downloads>> = std::sync::OnceLock::new();
    DOWNLOADS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// The percent done, when the total is known and not zero.
pub fn download_percent(done: u64, total: Option<u64>) -> Option<u32> {
    total.filter(|t| *t > 0).map(|t| ((done.min(t) as u128 * 100) / t as u128) as u32)
}

/// The card's line while a received file downloads.
pub fn download_label(done: u64, total: Option<u64>) -> String {
    match download_percent(done, total) {
        Some(pct) => format!("내려받는 중 {pct}% \u{b7} {} / {}", format_bytes(done), format_bytes(total.unwrap_or(done))),
        None => format!("내려받는 중 {}", format_bytes(done)),
    }
}

/// How often a download redraws the card: each percent, or each MiB without a total.
fn download_step(done: u64, total: Option<u64>) -> u64 {
    download_percent(done, total).map(u64::from).unwrap_or(done >> 20)
}

/// What to do with a downloaded copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterDownload {
    Open,
    Reveal,
}

/// Downloads the received file `name` from the receiving computer into this device's cache,
/// then opens it or shows it in its folder (`FR-F8`, #1221). A tap while it downloads starts
/// nothing; a failure is said in one sentence.
fn download_received(name: &str, then: AfterDownload) {
    use crate::core::transfers::ReceivedFileError;
    let Some(s) = crate::app::services::try_services() else { return };
    let Some(cache) = cache_root(dirs::cache_dir(), s.config.data_dir.as_deref()) else {
        notice::post(ReceivedFileError::NoCache.text_ko());
        return;
    };
    let Some(dest) = received_cache_path(&cache, &s.config.server_url, name) else {
        notice::post(ReceivedFileError::Refused.text_ko());
        return;
    };
    if !downloads().begin(name) {
        return;
    }
    crate::app::ui::files_service::redraw();
    let api = s.client.api().clone();
    let name = name.to_string();
    s.spawn(async move {
        let mut step = None;
        let got = api
            .download_received_file(&name, &dest, |done, total| {
                downloads().set(&name, done, total);
                let now = download_step(done, total);
                if step != Some(now) {
                    step = Some(now);
                    crate::app::ui::files_service::redraw();
                }
            })
            .await;
        downloads().end(&name);
        crate::app::ui::files_service::redraw();
        let shown = match got {
            Ok(_) => match then {
                AfterDownload::Open => open_received_file(&dest),
                AfterDownload::Reveal => reveal_received_file(&dest),
            },
            Err(e) => Err(e.text_ko()),
        };
        if let Err(e) = shown {
            notice::post(e);
        }
    });
}

/// The incoming offer (FR-F3) as the mockup's floating card (`.fl-offer`): the sender's icon and
/// name, the files, where they will be saved, the encryption note, and equal 거절 and 받기.
fn OfferCard(offer: &Offer, pending: &[Offer], devices: &[Device], st: &State, w: f32) {
    let p = ember_theme().palette;
    let compact = w <= 560.0;
    let sender = devices.iter().find(|d| d.name == offer.from);
    let card_w = (w - 2.0 * SP[3]).min(360.0);
    let route = sender.and_then(|d| d.path).map(path_name);
    let card = || {
        { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().width(card_w).background(paint(p.surface)).border(1.0, paint(p.line)).squircle(CORNER_LG).padding(SP[3]), {
                { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
                    { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                        { use ::compose_rust::ui::Box; Box!(alignment = Alignment::Center, modifier = Modifier::new().size(40.0, 40.0).background(paint(p.surface_2)).border(1.0, paint(p.line)).shape_role(ShapeRole::Full), content = || NavIcon(kind_icon(sender.map(|d| d.kind).unwrap_or(DeviceKind::Computer)), p.text.to_argb(), 20.0)) };
                        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
                            Label(&fit_label(&offer.from, card_w - 100.0, Fs::Md.size()), Fs::Md, Weight::Semibold, None, Some(1));
                            Label(&format!("파일 {}개, {}를 보내려고 합니다", offer.files.len(), format_bytes(offer.total)), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(2));
                        }) };
                    }) };
                    { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                        for _ in offer.files.iter().take(3) {
                            FileChip(ICON_DOC, PillTone::Blue);
                        }
                        Label(&fit_label(&offer.files.join(", "), card_w - 150.0, Fs::Xs.size()), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                    }) };
                    if let Some(dir) = inbox() {
                        Label(&format!("저장 위치 {dir}"), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                    }
                    if transfer_service().encrypted() { { use ::compose_rust::ui::Row; Row!(spacing = 4.0, alignment = Alignment::CenterStart, {
                        NavIcon(ICON_LOCK, p.muted.to_argb(), 12.0);
                        let text = match route {
                            Some(r) => format!("종단 간 암호화 \u{b7} {r}"),
                            None => "종단 간 암호화".to_string(),
                        };
                        Label(&text, Fs::Xs2, Weight::Regular, Some(paint(p.muted)), Some(1));
                    }) }; }
                    { use ::compose_rust::ui::Row; Row!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
                        for (text, kind, answer) in [("거절", ButtonKind::Default, Answer::Decline), ("받기", ButtonKind::Primary, Answer::Accept)] {
                            let (id, pending, answered) = (offer.id.clone(), pending.to_vec(), st.answered);
                            let st_ver = st.version;
                            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
                                AppButton(text, None, kind, false, true, true, move || {
                                    let mut list = answered.get_untracked();
                                    answer_offer(transfer_service(), &pending, &mut list, &id, answer);
                                    answered.set(list);
                                    st_ver.set(st_ver.get_untracked() + 1);
                                    let msg = match answer {
                                        Answer::Accept => "파일 전송 요청을 수락했습니다.",
                                        Answer::Decline => "파일 전송 요청을 거절했습니다.",
                                    };
                                    notice::post(msg);
                                });
                            }) };
                        }
                    }) };
                }) };
            }) };
    };
    if compact {
        // Above the tab bar, not over it: a column that pushes the card to the bottom
        // (`Alignment` is not relied on for a bottom placement).
        { use ::compose_rust::ui::Column; Column!(alignment = Alignment::Center, modifier = Modifier::new().fill_max_width().fill_max_height(), {
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
            card();
            // The shell lays the tab bar out below the content, so only a small gap.
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(SP[1])) };
        }) };
    } else {
        { use ::compose_rust::ui::Box; Box!(alignment = Alignment::TopEnd, modifier = Modifier::new().fill_max_width().fill_max_height().padding(SP[5]), content = card) };
    }
}

// --- transfers, received, history -------------------------------------------------------------

/// A 32 px file-type chip (`.fl-ft`).
fn FileChip(icon: &'static str, tone: PillTone) {
    let p = ember_theme().palette;
    let (fg, bg) = super::components::pill_colors(tone, p);
    { use ::compose_rust::ui::Box; Box!(alignment = Alignment::Center, modifier = Modifier::new().size(32.0, 32.0).background(paint(bg)).squircle(CORNER_SM), content = || NavIcon(icon, fg.to_argb(), 16.0)) };
}

/// A 32 px round icon button with a line glyph (`.icon-btn.sm`), named by `label` for assistive
/// technology (compose-rust v0.0.7, #372, #460). The toolkit has no pause or play glyph, so the
/// glyph is Ember's SVG.
fn RoundGlyph(icon: &'static str, label: &'static str, on_click: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    super::components::NamedClickable(
        label,
        Modifier::new().size(H_CTL, H_CTL).background(paint(p.surface)).border(1.0, paint(p.line)).shape_role(ShapeRole::Full),
        Alignment::Center,
        on_click,
        || NavIcon(icon, p.text_2.to_argb(), 16.0),
    );
}

/// A single-line bar: `pct` of the track in `fill` (`.fl-bar`). Drawn here rather than with the
/// toolkit indicator, whose colours are the design system's (compose-rust#377 made only the
/// ring's stroke scale), so the done part
/// is the token colour and the rest the track in both schemes.
fn Bar(pct: u32, height: f32, fill: compose_rust::Color) {
    super::components::TrackBar(pct.min(100) as f32, height, fill);
}

fn TransfersCard(model: &FilesModel, st: &State, ready: bool) {
    let p = ember_theme().palette;
    EmberCard(false, true, None, None, None, || {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
            super::home::CardHead(ICON_SWAP, "전송 중", || {
                Pill(&model.transfers.len().to_string(), PillTone::Grey, false);
            });
            if model.transfers.is_empty() {
                Label(empty_text(crate::app::ui::files::Section::Transfers, ready), Fs::Md, Weight::Regular, Some(paint(p.muted)), None);
            }
            for (i, t) in model.transfers.iter().enumerate() {
                if i > 0 {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().fill_max_width().height(1.0).background(paint(p.line))) };
                }
                TransferRow(t, &model.devices, st);
            }
        }) };
    });
}

/// "종단 간 암호화 · P2P 직접 연결" and the like, from the other device's path.
pub fn route_line(path: Option<PathKind>) -> String {
    match path {
        Some(PathKind::Nearby) => "종단 간 암호화 \u{b7} 근처 직접 연결".to_string(),
        Some(PathKind::Direct) => "종단 간 암호화 \u{b7} P2P 직접 연결".to_string(),
        Some(PathKind::Relay) => "종단 간 암호화 \u{b7} 릴레이 경유".to_string(),
        None => "종단 간 암호화".to_string(),
    }
}

fn TransferRow(t: &Transfer, devices: &[Device], st: &State) {
    let p = ember_theme().palette;
    let svc = transfer_service();
    let dir = crate::app::ui::files::row_subtitle(t.direction, t.state);
    let path = devices.iter().find(|d| d.name == t.device).and_then(|d| d.path);
    let fill = match t.state {
        TransferState::Sending | TransferState::Done => p.blue.strong,
        TransferState::Failed => p.orange.strong,
        _ => p.grey.strong,
    };
    { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
        { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
            FileChip(FileKind::of(&t.name).icon(), FileKind::of(&t.name).tone());
            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
                Label(&fit_label(&t.name, 260.0, Fs::Md.size()), Fs::Md, Weight::Medium, None, Some(1));
                { use ::compose_rust::ui::Row; Row!(spacing = 4.0, alignment = Alignment::CenterStart, {
                    NavIcon(if t.direction == Direction::Send { ICON_UP } else { ICON_DOWN }, p.muted.to_argb(), 12.0);
                    Label(&format!("{dir} \u{b7} {}", t.device), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                }) };
            }) };
            { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, {
                Label(&percent(t).to_string(), Fs::Xl2, Weight::Regular, None, Some(1));
                Label("%", Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1));
            }) };
        }) };
        Bar(percent(t), 8.0, fill);
        // The foot: the amounts and the state at the left, the round buttons at the right.
        { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
                Label(&format!("{} / {}", format_bytes(t.done), format_bytes(t.total)), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                Label(&fit_label(&progress_line(t), 230.0, Fs::Xs.size()), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
            }) };
            for action in user_actions(t.state).iter().copied() {
                let id = t.id.clone();
                let glyph = match action {
                    TransferAction::Pause => ICON_PAUSE,
                    TransferAction::Resume | TransferAction::Retry | TransferAction::Start => ICON_PLAY,
                    _ => ICON_CANCEL,
                };
                let st_ver = st.version;
                let on_act = move || {
                    svc.control(&id, action);
                    st_ver.set(st_ver.get_untracked() + 1);
                };
                RoundGlyph(glyph, action_button_name(action), on_act);
            }
        }) };
        // The claim is shown only where it is true (#487): plain HTTP is not end to end.
        if svc.encrypted() {
            { use ::compose_rust::ui::Row; Row!(spacing = 4.0, alignment = Alignment::CenterStart, {
                NavIcon(ICON_LOCK, p.muted.to_argb(), 12.0);
                Label(&route_line(path), Fs::Xs2, Weight::Regular, Some(paint(p.muted)), Some(1));
            }) };
        }
    }) };
}

fn ReceivedCard(model: &FilesModel, extras: &Extras, ready: bool, w: f32) {
    let p = ember_theme().palette;
    let cols = if w <= 560.0 || side_by_side(w) { 2 } else { 3 };
    EmberCard(false, true, None, None, None, || {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
            super::home::CardHead(ICON_DOWN, "받은 파일", || {
                if let Some(dir) = inbox() {
                    Label(&dir, Fs::Xs2, Weight::Regular, Some(paint(p.muted)), Some(1));
                }
            });
            if model.received.is_empty() {
                Label(empty_text(crate::app::ui::files::Section::Received, ready), Fs::Md, Weight::Regular, Some(paint(p.muted)), None);
            }
            Cols(
                cols,
                SP[2],
                model
                    .received
                    .iter()
                    .enumerate()
                    .map(|(i, f)| -> Part { Box::new(move || ReceivedTile(f, extras.received_at.get(i).map(String::as_str))) })
                    .collect(),
            );
        }) };
    });
}

/// `.fl-rc`: an 84 px preview tile in the file type's colour with the type label, the name, the
/// size and sender, the time, the folder, and the 열기 and show-in-folder buttons.
fn ReceivedTile(f: &ReceivedFile, at: Option<&str>) {
    let p = ember_theme().palette;
    let kind = FileKind::of(&f.name);
    let (fg, bg) = super::components::pill_colors(kind.tone(), p);
    { use ::compose_rust::ui::Column; Column!(spacing = 2.0, modifier = Modifier::new().fill_max_width(), {
        { use ::compose_rust::ui::Box; Box!(alignment = Alignment::Center, modifier = Modifier::new().fill_max_width().height(84.0).background(paint(bg)).squircle(CORNER_MD), {
                NavIcon(kind.icon(), fg.to_argb(), 28.0);
                { use ::compose_rust::ui::Box; Box!(alignment = Alignment::TopStart, modifier = Modifier::new().fill_max_width().height(84.0).padding(SP[1]), {
                    Label(kind.label(), Fs::Xs2, Weight::Medium, Some(paint(fg)), Some(1));
                }) };
            }) };
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(SP[0])) };
        Label(&fit_label(&f.name, 150.0, Fs::Sm.size()), Fs::Sm, Weight::Medium, None, Some(1));
        Label(&fit_label(&format!("{} \u{b7} {}", format_bytes(f.size), f.from), 150.0, Fs::Xs.size()), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
        if let Some(at) = at {
            Label(at, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
        }
        if let Some(dir) = inbox() {
            Label(&dir, Fs::Xs2, Weight::Regular, Some(paint(p.muted)), Some(1));
        }
        // Open and show in folder act on the file itself where the receiving computer is this
        // device, and on a copy downloaded into this device's cache where it is another (FR-F8).
        match received_at(&f.name) {
            Some(ReceivedAt::Here(path)) => {
                { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, {
                    let open = path.clone();
                    AppButton("열기", None, ButtonKind::Default, true, true, false, move || {
                        if let Err(e) = open_received_file(&open) {
                            notice::post(e);
                        }
                    });
                    RoundGlyph(ICON_FOLDER, "폴더에서 보기", move || {
                        if let Err(e) = reveal_received_file(&path) {
                            notice::post(e);
                        }
                    });
                }) };
            }
            Some(ReceivedAt::Remote) => match downloads().progress(&f.name) {
                Some((done, total)) => {
                    Bar(download_percent(done, total).unwrap_or(0), 6.0, p.blue.strong);
                    Label(&download_label(done, total), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                }
                None => {
                    { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::CenterStart, {
                        let open = f.name.clone();
                        AppButton("열기", None, ButtonKind::Default, true, true, false, move || {
                            download_received(&open, AfterDownload::Open);
                        });
                        let reveal = f.name.clone();
                        RoundGlyph(ICON_FOLDER, "폴더에서 보기", move || {
                            download_received(&reveal, AfterDownload::Reveal);
                        });
                    }) };
                }
            },
            None => {}
        }
    }) };
}

/// One line of the history card: one transfer, or two side by side on a wide window. It names them
/// by their place in the model, so nothing is copied for a line that is not on screen (NFR-L8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HistoryLine {
    first: usize,
    second: Option<usize>,
    /// The first line of its day, which carries the day's label.
    new_day: bool,
    /// A rule above it: a day after another one.
    rule: bool,
}

/// What the history card shows for the filters as they are.
struct HistoryView {
    filter: HistoryFilter,
    peer: usize,
    /// The device filter's choices.
    options: Vec<String>,
    lines: Vec<HistoryLine>,
}

impl HistoryView {
    fn new(history: &[HistoryEntry], filter: HistoryFilter, peer: usize, w: f32) -> HistoryView {
        let mut options = vec!["모든 장비".to_string()];
        options.extend(history_devices(history));
        let peer = peer.min(options.len() - 1);
        let shown: Vec<usize> =
            (0..history.len()).filter(|i| filter.matches(&history[*i]) && (peer == 0 || options[peer] == history[*i].device)).collect();
        let cols = if w > 900.0 { 2 } else { 1 };
        let mut lines = Vec::new();
        for (day, (_, entries)) in history_days(history, &shown).iter().enumerate() {
            for (line, pair) in entries.chunks(cols).enumerate() {
                lines.push(HistoryLine { first: pair[0], second: pair.get(1).copied(), new_day: line == 0, rule: day > 0 && line == 0 });
            }
        }
        HistoryView { filter, peer, options, lines }
    }
}

/// The head of the history card: its title, the filters, and why there are no rows.
fn HistoryHead(view: &HistoryView, none_yet: bool, st: &State, ready: bool, w: f32) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
        super::home::CardHead(ICON_CLOCK, "전송 기록", || {});
        // `.fl-hfilter`: the direction filter and the device filter.
        { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
            { use ::compose_rust::ui::ScrollRow; ScrollRow!(modifier = Modifier::new().weight(1.0).height(H_CTL + SP[0]), {
                for f in HistoryFilter::ALL {
                    let s = st.filter;
                    FilterChip(f.label(), f == view.filter, move || s.set(f));
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
                }
            }) };
            if w > 560.0 {
                let s = st.peer;
                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().width(200.0), {
                    super::components::Select(&view.options[view.peer], &view.options, view.peer, 200.0, move |i| s.set(i));
                }) };
            }
        }) };
        if view.lines.is_empty() {
            let text = if none_yet { empty_text(crate::app::ui::files::Section::History, ready) } else { "조건에 맞는 전송 기록이 없습니다" };
            Label(text, Fs::Md, Weight::Regular, Some(paint(p.muted)), None);
        }
    }) };
}

/// One line of the history card, with its day's label and rule.
fn HistoryLineRow(history: &[HistoryEntry], line: HistoryLine, w: f32) {
    let p = ember_theme().palette;
    // `.fl-day`: the day label at the left (96 px; above the rows on a phone).
    let label = || {
        if line.new_day {
            Label(split_when(&history[line.first].when).0, Fs::Sm, Weight::Medium, Some(paint(p.text_2)), Some(1));
        }
    };
    let entries = || {
        Cols(
            if w > 900.0 { 2 } else { 1 },
            SP[2],
            std::iter::once(line.first).chain(line.second).map(|i| -> Part { Box::new(move || HistoryRow(&history[i])) }).collect(),
        )
    };
    { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width(), {
        if line.rule {
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().fill_max_width().height(1.0).background(paint(p.line))) };
        }
        if w > 560.0 {
            { use ::compose_rust::ui::Row; Row!(spacing = SP[4], modifier = Modifier::new().fill_max_width(), {
                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().width(96.0), content = label) };
                { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), content = entries) };
            }) };
        } else {
            { use ::compose_rust::ui::Column; Column!(spacing = SP[0], modifier = Modifier::new().fill_max_width(), {
                label();
                entries();
            }) };
        }
    }) };
}

fn HistoryRow(h: &HistoryEntry) {
    let p = ember_theme().palette;
    let failed = h.result != HistoryResult::Done;
    let tone = if failed { PillTone::Red } else { PillTone::Grey };
    let (label, pill) = match (h.result, h.direction) {
        (HistoryResult::Done, Direction::Send) => ("보냄", PillTone::Green),
        (HistoryResult::Done, Direction::Receive) => ("받음", PillTone::Blue),
        (HistoryResult::Declined | HistoryResult::Expired | HistoryResult::Cancelled | HistoryResult::DeviceRemoved, _) => (h.result.label(), PillTone::Orange),
        (HistoryResult::Failed, _) => (h.result.label(), PillTone::Red),
    };
    let who = crate::app::ui::files::history_peer_label(h.direction);
    let time = split_when(&h.when).1;
    { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
        FileChip(if h.direction == Direction::Send { ICON_UP } else { ICON_DOWN }, tone);
        // The lines measured 14.5 apart for the mockup's 18.
        { use ::compose_rust::ui::Column; Column!(spacing = 3.5, modifier = Modifier::new().weight(1.0), {
            Label(&fit_label(&h.name, 220.0, Fs::Sm.size()), Fs::Sm, Weight::Medium, None, Some(1));
            Label(&format!("{who} {}", h.device), Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
            Label(time, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
        }) };
        { use ::compose_rust::ui::Column; Column!(alignment = Alignment::CenterEnd, spacing = 2.0, {
            Label(&format_bytes(h.size), Fs::Md, Weight::Regular, None, Some(1));
            Pill(label, pill, true);
        }) };
    }) };
}

// --- the send sheet ---------------------------------------------------------------------------

/// A receiver chip of the send sheet (`.fl-tg`): an outlined pill with the device glyph or the
/// agent's character; the selected one takes the `ink` border, an offline one is dimmed. It is
/// the container's `on_click` (compose-rust#372) and says whether it is selected (v0.0.7, #429).
fn TargetChip(label: &str, name: &str, icon: TargetIcon, selected: bool, disabled: bool, on_click: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    let fill = if selected { p.sel } else { p.surface };
    let border = if selected { p.ink } else { p.line };
    let m = Modifier::new()
        .height(H_CTL)
        .background(paint(fill))
        .border(1.0, paint(border))
        .shape_role(ShapeRole::Full)
        .selected(selected);
    let content = || {
        { use ::compose_rust::ui::Row; Row!(alignment = Alignment::CenterStart, {
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(12.0)) };
            match &icon {
                TargetIcon::Kind(k) => NavIcon(kind_icon(*k), (if disabled { p.muted } else { p.text_2 }).to_argb(), 16.0),
                TargetIcon::Agent(m) => {
                    let name = clean_member_name(&m.project, &m.agent, &m.title);
                    Character(&m.agent, false, 22.0, &name, &m.project, if m.waiting { CharState::Wait } else { CharState::Run }, None);
                }
            }
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
            let text_color = if disabled {
                p.muted
            } else if selected {
                p.text
            } else {
                p.text_2
            };
            Label(label, Fs::Sm, Weight::Regular, Some(paint(text_color)), Some(1));
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(12.0)) };
        }) };
    };
    if disabled {
        let name = format!("{name} {}", crate::app::ui::files::OFFLINE_TAG);
        NamedDisabled(&name, m.alpha(0.5), Alignment::CenterStart, content);
    } else {
        NamedClickable(name, m, Alignment::CenterStart, on_click, content);
    }
}

/// The chip text: the name cut to fit, with the offline tag for an offline device.
fn shown_label(name: &str, offline: bool, glyph: f32, avail: f32) -> String {
    chip_label(name, offline, chip_text_max_for(avail, glyph), fit_chip_text)
}

enum TargetIcon {
    Kind(DeviceKind),
    Agent(CrewMember),
}

/// A chip's width: 12 padding, the 16 px glyph (22 for a character), 8, the text, 12 padding.
pub fn target_chip_width(label: &str, glyph: f32) -> f32 {
    12.0 + glyph + 8.0 + text_px(label, Fs::Sm.size()) + 12.0
}

/// The send sheet: pick the receiver (every device and every agent), then the files (FR-L27.5).
pub(super) fn SendSheet(st: &State, devices: &[Device], members: &[CrewMember], ready: bool, lost: bool, w: f32) {
    let p = ember_theme().palette;
    let draft = st.sheet.get();
    let open = draft.is_some();
    let d = draft.unwrap_or_default();
    let demo = is_demo();
    let picker = file_picker_available();
    let (blocker, can_send) = send_state_at(&d, devices, picker || demo, ready, lost);
    let target_device = match &d.target {
        Some(SendTarget::Device(id)) => Some(id.clone()),
        _ => None,
    };
    // The full name of the chosen receiver: a chip may end in an ellipsis, this line never does.
    let chosen_name = match &d.target {
        Some(SendTarget::Device(id)) => devices.iter().find(|x| x.id == *id).map(|x| x.name.clone()),
        Some(SendTarget::Agent(id)) => members
            .iter()
            .find(|m| m.id == *id)
            .map(|m| clean_member_name(&m.project, &m.agent, &m.title)),
        None => None,
    };
    let sheet_w = super::components::sheet_width(w, super::components::SHEET_WIDTH_DEFAULT);
    let inner = chip_avail(sheet_w);
    let close = {
        let s = st.sheet;
        move || s.set(None)
    };
    // The receivers flow left to right and wrap: devices first, then agents.
    let mut chips: Vec<(String, TargetIcon, bool, bool, SendTarget)> = Vec::new();
    for dev in devices {
        let is_online = dev.presence == Presence::Online;
        let sel = is_online && target_device.as_deref() == Some(dev.id.as_str());
        chips.push((dev.name.clone(), TargetIcon::Kind(dev.kind), sel, !is_online, SendTarget::Device(dev.id.clone())));
    }
    for m in members {
        let name = clean_member_name(&m.project, &m.agent, &m.title);
        let sel = matches!(&d.target, Some(SendTarget::Agent(id)) if *id == m.id);
        chips.push((name, TargetIcon::Agent(m.clone()), sel, false, SendTarget::Agent(m.id.clone())));
    }
    let widths: Vec<f32> = chips
        .iter()
        .map(|(l, icon, _, dim, _)| {
            let glyph = if matches!(icon, TargetIcon::Agent(_)) { 22.0 } else { 16.0 };
            chip_width_est(&shown_label(l, *dim, glyph, inner), glyph)
        })
        .collect();
    let lines = chip_rows(&widths, SP[1], inner);
    EmberSheet("파일 보내기", open, close, None, || {
        { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().fill_max_width().padding(SP[4]), {
            Label("받는 곳", Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1));
            // The full name below the chips, only when the chosen chip had to cut it.
            if let Some(name) = chosen_name.as_ref().filter(|n| fit_chip_text(n, chip_text_max_for(inner, 22.0)) != **n) {
                Label(&format!("선택한 이름: {name}"), Fs::Xs, Weight::Regular, Some(paint(p.text_2)), Some(2));
            }
            if chips.is_empty() {
                Label("보낼 수 있는 장비가 없습니다", Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1));
            }
            for line in lines.iter() {
                { use ::compose_rust::ui::Row; Row!(spacing = SP[1], modifier = Modifier::new().fill_max_width(), {
                    for &i in line {
                        let (label, icon, sel, dim, target) = &chips[i];
                        let (s, base) = (st.sheet, d.clone());
                        let target = target.clone();
                        let is_disabled = *dim;
                        let glyph = if matches!(icon, TargetIcon::Agent(_)) { 22.0 } else { 16.0 };
                        let shown = shown_label(label, *dim, glyph, inner);
                        let devs: Vec<Device> = devices.to_vec();
                        let icon = match icon {
                            TargetIcon::Kind(k) => TargetIcon::Kind(*k),
                            TargetIcon::Agent(m) => TargetIcon::Agent(m.clone()),
                        };
                        TargetChip(&shown, label, icon, *sel, is_disabled, move || {
                            match choose_target(&base, &devs, target.clone()) {
                                Ok(next) => s.set(Some(next)),
                                Err(note) => notice::post(note),
                            }
                        });
                    }
                }) };
            }
            Label("파일", Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1));
            Label(&files_line(d.files.len(), picker || demo), Fs::Sm, Weight::Regular, None, Some(2));
            if picker && !demo {
                let (sheet, version) = (st.sheet, st.version);
                AppButton("파일 고르기", Some(crate::app::ui::cr::shell::ICON_PLUS_SVG), ButtonKind::Default, true, !lost, false, move || {
                    let (sheet, version) = (sheet, version);
                    pick_send_files(
                        move |picked| {
                            if let Some(mut draft) = sheet.get_untracked() {
                                draft.files = picked.files;
                                sheet.set(Some(draft));
                            }
                        },
                        move || version.set(version.get_untracked() + 1),
                    );
                });
            }
            if demo {
                { use ::compose_rust::ui::ScrollRow; ScrollRow!(modifier = Modifier::new().fill_max_width().height(H_CTL), {
                    for fname in demo_files() {
                        let fname_str = fname.to_string();
                        let is_file_sel = d.files.iter().any(|f| f == fname);
                        let s = st.sheet;
                        let base = d.clone();
                        FilterChip(fname, is_file_sel, move || {
                            let mut next = base.clone();
                            if is_file_sel {
                                next.files.retain(|f| f != &fname_str);
                            } else {
                                next.files.push(fname_str.clone());
                            }
                            s.set(Some(next));
                        });
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[1])) };
                    }
                }) };
            }
            if let Some(text) = blocker {
                Label(text, Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(2));
            }
        }) };
        // The footer: the encryption note at the left, the send button at the right.
        { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width().padding(SP[4]), {
            if transfer_service().encrypted() {
                NavIcon(ICON_LOCK, p.muted.to_argb(), 12.0);
                Label("종단 간 암호화", Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
            }
            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
            let (files, s) = (d.files.clone(), st.sheet);
            let target = target_device.clone();
            let st_ver = st.version;
            AppButton("보내기", Some(crate::app::ui::cr::conversation::ICON_SEND_SVG), ButtonKind::Primary, true, can_send, false, move || {
                if let Some(id) = target.as_deref() {
                    let svc = transfer_service();
                    match svc.send(id, files.clone()) {
                        Ok(()) => {
                            st_ver.set(st_ver.get_untracked() + 1);
                            s.set(None);
                            notice::post("파일 전송을 시작했습니다.");
                        }
                        Err(why) => notice::post(why),
                    }
                }
            });
        }) };
    });
}

// --- the share sheet (FR-L27.7) -----------------------------------------------------------------

/// The header's "공유 시트" button (`.fl-sharebtn`): a 32 px outlined pill with the share glyph
/// and the label; icon only on a phone (`.lbl{display:none}`). Named "공유 시트 열기" in both
/// forms (compose-rust v0.0.7, #460).
fn ShareButton(compact: bool, on_click: impl FnMut() + 'static) {
    let p = ember_theme().palette;
    let m = Modifier::new().height(H_CTL).background(paint(p.surface)).border(1.0, paint(p.line)).shape_role(ShapeRole::Full);
    let m = if compact { m.width(H_CTL) } else { m };
    super::components::NamedClickable(super::a11y::SHARE, m, Alignment::Center, on_click, || {
        { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::Center, {
            NavIcon(ICON_SHARE, p.text_2.to_argb(), 16.0);
            if !compact {
                Label("공유 시트", Fs::Sm, Weight::Medium, Some(paint(p.text_2)), Some(1));
            }
        }) };
    });
}

/// The colour of a share tile's presence dot (`.fl-sh-near` green, `.fl-sh-p2p` blue, else
/// `--c-grey`).
pub fn share_dot_color(dot: ShareDot, p: &Palette) -> compose_rust::Color {
    match dot {
        ShareDot::Green => p.green.strong,
        ShareDot::Blue => p.blue.strong,
        ShareDot::Grey => p.grey.strong,
    }
}

/// One receiver of the share sheet (`.fl-sh-dev`): a 60 px round glyph, the name on one line
/// with an ellipsis and a small line (72 px wide). A device's avatar has a 1 px `line` border
/// and, when it is online, a 12 px presence dot 2 px in from its bottom right with a 2 px
/// `surface-2` ring (`.fl-sh-av i`); an agent's has no border (`.fl-sh-av.bot`). A device that
/// is not connected is dimmed.
fn ShareTile(
    name: &str,
    caption: &str,
    dim: bool,
    bordered: bool,
    dot: Option<ShareDot>,
    on_click: impl FnMut() + 'static,
    glyph: impl FnOnce(),
) {
    let p = ember_theme().palette;
    let m = Modifier::new().width(72.0);
    Clickable(if dim { m.alpha(0.5) } else { m }, Alignment::TopCenter, on_click, || {
        { use ::compose_rust::ui::Column; Column!(spacing = 2.0, alignment = Alignment::Center, modifier = Modifier::new().width(72.0), {
            { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().size(60.0, 60.0), alignment = Alignment::BottomEnd, {
                let avatar = Modifier::new().size(60.0, 60.0).background(paint(p.surface)).shape_role(ShapeRole::Full);
                { use ::compose_rust::ui::Box; Box!(modifier = if bordered { avatar.border(1.0, paint(p.line)) } else { avatar }, alignment = Alignment::Center, content = glyph) };
                if let Some(d) = dot {
                    { use ::compose_rust::ui::Row; Row!({
                        { use ::compose_rust::ui::Column; Column!({
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new()
                                    .size(12.0, 12.0)
                                    .background(paint(share_dot_color(d, p)))
                                    .border(2.0, paint(p.surface_2))
                                    .shape_role(ShapeRole::Full)) };
                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(2.0)) };
                        }) };
                        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(2.0)) };
                    }) };
                }
            }) };
            // One line, cut with an ellipsis to the 72 px tile (`.fl-sh-dev .ellipsis`).
            super::components::CentredLabel(&fit_label(name, 72.0, Fs::Xs2.size()), Fs::Xs2, Weight::Regular, None, Some(SHARE_NAME_LINES));
            Label(&fit_label(caption, 72.0, Fs::Xs2.size()), Fs::Xs2, Weight::Regular, Some(paint(p.muted)), Some(1));
        }) };
    });
}

/// The share sheet, a preview of the phone's share sheet (mockup state `files-sharesheet`): the
/// file being shared, "Ember로 보내기" (the real devices, connected ones first), "팀원에게"
/// (running agents), the sheet's own actions and a note. Nothing can be shared yet (no file
/// picker, no transfer service, #487), so the file card and the actions say so and a tap on a
/// receiver explains why nothing was sent instead of reporting success.
///
/// Laid out as `.fl-share` (FR-L27.7, #878): no title bar, the close button at the end of the
/// file card, padding 12 16 20 and 12 between rows, and each section's receivers in one row that
/// scrolls sideways (`.fl-share-row`).
pub(super) fn ShareSheet(open: &MutableState<bool>, devices: &[Device], members: &[CrewMember], ready: bool, lost: bool) {
    let p = ember_theme().palette;
    let is_open = open.get();
    let close = {
        let o = *open;
        move || o.set(false)
    };
    let window = crate::app::ui::window_size::current_window_size();
    let bottom = super::components::sheet_wraps_content(window.width_dp);
    // FR-L32.1 (#878, compose-rust#778, v0.0.11): with no title bar the room is the whole sheet.
    // The body is capped at the room (`Modifier::max_height`), so it takes its content height
    // when that fits and scrolls inside the cap when it does not.
    let room = super::components::sheet_body_max_height(window.width_dp, window.height_dp, false, 0.0);
    let rows = share_devices(devices);
    let agents = share_agents(members);
    let picked = remember(|| mutable_state_of(Vec::<String>::new()));
    let files = picked.get();
    // Redrawn when the platform answers that it has no file dialog.
    let picker_answer = remember(|| mutable_state_of(0_u32));
    let _ = picker_answer.get();
    let picker = file_picker_available();
    let (file_title, file_why) = share_file_card(&files, picker);
    let tap = {
        let (devices, o, files, picked_clear) = (devices.to_vec(), *open, files.clone(), picked);
        move |target: SendTarget| match share_tap_at(&target, &devices, &files, picker, ready, lost) {
            ShareTap::Blocked(why) => notice::post(why),
            ShareTap::Send(SendTarget::Device(id)) => match transfer_service().send(&id, files.clone()) {
                Ok(()) => {
                    picked_clear.set(Vec::new());
                    o.set(false);
                }
                Err(why) => notice::post(why),
            },
            // The service has no send to an agent's computer yet.
            ShareTap::Send(SendTarget::Agent(_)) => notice::post(UNAVAILABLE),
        }
    };
    // The dialog draws the mockup's grab bar; the bottom sheet has the toolkit's own.
    let grab = !bottom;
    // An empty title: `.fl-share` has no header. Escape and the scrim still close it.
    EmberSheetSized("", is_open, SHARE_SHEET_WIDTH, false, close, None, || {
        let body = || {
            // `.fl-share` padding `--sp3 --sp4 --sp5`: 12 above, 16 at the sides, 20 below.
            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width(), {
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(SP[2])) };
                { use ::compose_rust::ui::Row; Row!(modifier = Modifier::new().fill_max_width(), {
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[3])) };
                    { use ::compose_rust::ui::Column; Column!(spacing = SP[2], modifier = Modifier::new().weight(1.0), {
                        if grab {
                            // `.fl-share-grab`: 36 x 5, `--c-grey`, centred.
                            { use ::compose_rust::ui::Box; Box!(alignment = Alignment::Center, modifier = Modifier::new().fill_max_width(), {
                                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().size(36.0, 5.0).background(paint(p.grey.strong)).shape_role(ShapeRole::Full)) };
                            }) };
                        }
                        // The file being shared, with the sheet's close button (`.fl-share-file`).
                        { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width().background(paint(p.surface)).squircle(CORNER_MD).padding(SP[2]), {
                                let pick_content = || {
                                    { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width(), {
                                        { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().size(44.0, 44.0).background(paint(p.surface_2)).squircle(CORNER_LG), alignment = Alignment::Center, content = || NavIcon(ICON_DOC, p.text_2.to_argb(), 22.0)) };
                                        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
                                            Label(&file_title, Fs::Md, Weight::Semibold, None, Some(1));
                                            if let Some(why) = file_why {
                                                Label(why, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                                            }
                                        }) };
                                    }) };
                                };
                                if picker {
                                    let (picked, answer) = (picked, picker_answer);
                                    NamedClickable(
                                        "파일 고르기",
                                        Modifier::new().weight(1.0).squircle(CORNER_SM),
                                        Alignment::CenterStart,
                                        move || {
                                            let (picked, answer) = (picked, answer);
                                            pick_send_files(move |draft| picked.set(draft.files), move || answer.set(answer.get_untracked() + 1));
                                        },
                                        pick_content,
                                    );
                                } else {
                                    { use ::compose_rust::ui::Box; Box!(modifier = Modifier::new().weight(1.0), alignment = Alignment::CenterStart, content = pick_content) };
                                }
                                super::components::CloseButton(close);
                            }) };
                        ShareSectionLabel("Ember로 보내기");
                        if rows.is_empty() {
                            Label("보낼 수 있는 장비가 없습니다", Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1));
                        } else {
                            ShareRow(|| {
                                for d in rows.iter() {
                                    let (t, id) = (tap.clone(), d.id.clone());
                                    ShareTile(&d.name, &d.caption, !d.online, true, d.dot, move || t(SendTarget::Device(id.clone())), || {
                                        NavIcon(kind_icon(d.kind), p.text_2.to_argb(), 26.0)
                                    });
                                }
                            });
                        }
                        // `팀원에게`, with no hint under it (review r6).
                        ShareSectionLabel(SHARE_AGENTS_LABEL);
                        if agents.is_empty() {
                            Label("일하는 팀원이 없습니다", Fs::Sm, Weight::Regular, Some(paint(p.muted)), Some(1));
                        } else {
                            ShareRow(|| {
                                for m in agents.iter() {
                                    let name = clean_member_name(&m.project, &m.agent, &m.title);
                                    let (t, id) = (tap.clone(), m.id.clone());
                                    let host = agent_host(&m.id);
                                    ShareTile(&name, &host, false, false, None, move || t(SendTarget::Agent(id.clone())), || {
                                        Character(&m.agent, false, 30.0, &name, &m.project, if m.waiting { CharState::Wait } else { CharState::Run }, None);
                                    });
                                }
                            });
                        }
                        // The sheet's own actions (`.fl-share-acts`, rows `--pad-row` 12 16): not
                        // built, so each says so.
                        { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().fill_max_width().background(paint(p.surface)).squircle(CORNER_MD), {
                                for (i, label) in SHARE_ACTIONS.iter().enumerate() {
                                    if i > 0 {
                                        { use ::compose_rust::ui::Separator; Separator!(Some(paint(p.line))) };
                                    }
                                    { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::CenterStart, modifier = Modifier::new().fill_max_width().padding(SP[2]).alpha(0.6), {
                                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
                                            NavIcon([ICON_DOC, ICON_CHAT, ICON_FOLDER][i], p.text_2.to_argb(), 18.0);
                                            Label(label, Fs::Md, Weight::Regular, None, Some(1));
                                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().weight(1.0)) };
                                            Label(UNAVAILABLE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
                                            { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
                                        }) };
                                }
                            }) };
                        { use ::compose_rust::ui::Row; Row!(spacing = SP[1], alignment = Alignment::TopStart, modifier = Modifier::new().fill_max_width(), {
                            NavIcon(ICON_LOCK, p.muted.to_argb(), 14.0);
                            { use ::compose_rust::ui::Column; Column!(modifier = Modifier::new().weight(1.0), {
                                Label(SHARE_NOTE, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(3));
                            }) };
                        }) };
                    }) };
                    { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[3])) };
                }) };
                { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().height(SP[4])) };
            }) };
        };
        let surface = Modifier::new().fill_max_width().background(paint(p.surface_2));
        { use ::compose_rust::ui::ScrollColumn; ScrollColumn!(modifier = surface.max_height(room), content = body) };
    });
}

/// A share section's label (`.fl-share-l small muted`, padding 0 4).
fn ShareSectionLabel(text: &str) {
    let p = ember_theme().palette;
    { use ::compose_rust::ui::Row; Row!(modifier = Modifier::new().fill_max_width(), {
        { use ::compose_rust::ui::Spacer; Spacer!(modifier = Modifier::new().width(SP[0])) };
        Label(text, Fs::Xs, Weight::Regular, Some(paint(p.muted)), Some(1));
    }) };
}

/// One section's receivers in a row that scrolls sideways (`.fl-share-row`: 12 apart, the
/// tiles `flex:none`), so a long list does not make the sheet taller.
fn ShareRow(tiles: impl FnOnce()) {
    { use ::compose_rust::ui::ScrollRow; ScrollRow!(modifier = Modifier::new().fill_max_width(), {
        { use ::compose_rust::ui::Row; Row!(spacing = SP[2], alignment = Alignment::TopStart, content = tiles) };
    }) };
}

/// The share sheet's width: the mockup's `min(400px, 100%)`.
pub const SHARE_SHEET_WIDTH: f32 = 400.0;

#[cfg(test)]
mod tests {
    /// FR-F8: a received file is `<received_dir>/<name>`, with the name's `/` parts below the
    /// folder; nothing that leaves the folder or is not under an absolute folder resolves.
    #[test]
    fn fr_f8_received_path_stays_inside_the_received_folder() {
        let inbox = if cfg!(windows) { r"C:\ember\received" } else { "/data/received" };
        let base = std::path::PathBuf::from(inbox);
        assert_eq!(received_path(inbox, "notes.pdf"), Some(base.join("notes.pdf")));
        assert_eq!(received_path(inbox, "스크린샷 (1).png"), Some(base.join("스크린샷 (1).png")));
        assert_eq!(received_path(inbox, "photos/a.png"), Some(base.join("photos").join("a.png")));
        for bad in ["", ".", "..", "../x", "a/../x", "a//b", "/etc/passwd", "a\\b", "a\0b", "./a"] {
            assert_eq!(received_path(inbox, bad), None, "{bad:?}");
        }
        assert_eq!(received_path("received", "a"), None, "a relative folder is not this device's");
        assert_eq!(received_path("", "a"), None);
    }

    /// FR-F8: only a main server on this device (plain HTTP, loopback) has its received files here.
    #[test]
    fn fr_f8_the_receiver_is_this_device_only_on_a_loopback_server() {
        for url in ["http://127.0.0.1:8740", "http://localhost:8740/", "http://[::1]:8740", "https://LOCALHOST"] {
            assert!(receiver_is_this_device(url, false), "{url}");
        }
        for url in ["http://192.168.0.2:8740", "http://mini.local:8740", "not a url", "peer:abc"] {
            assert!(!receiver_is_this_device(url, false), "{url}");
        }
        assert!(!receiver_is_this_device("http://127.0.0.1:8740", true), "over the transport the server is another device");
    }

    /// FR-F8: open and reveal run the OS's own opener and file manager, never a shell.
    #[test]
    fn fr_f8_reveal_uses_the_file_manager_without_a_shell() {
        use std::ffi::OsString;
        let target = std::path::Path::new("/data/received/notes.pdf");
        for os in ["macos", "windows", "linux"] {
            let (bin, _) = reveal_file_command(os, target);
            assert!(!matches!(bin, "sh" | "bash" | "zsh" | "cmd" | "cmd.exe" | "powershell"), "{os}");
        }
        assert_eq!(reveal_file_command("macos", target), ("open", vec![OsString::from("-R"), OsString::from(target)]));
        assert_eq!(reveal_file_command("windows", target), ("explorer", vec![OsString::from(format!("/select,{}", target.display()))]));
        assert_eq!(reveal_file_command("linux", target), ("xdg-open", vec![OsString::from("/data/received")]));
    }

    /// FR-F8 (#1221): the cache is the OS cache folder's `ember/`, else the data folder's
    /// `cache/`; a relative folder is not a cache.
    #[test]
    fn fr_f8_received_cache_root_prefers_the_os_cache() {
        use std::path::{Path, PathBuf};
        let abs = |s: &str| if cfg!(windows) { PathBuf::from(format!("C:\\{s}")) } else { PathBuf::from(format!("/{s}")) };
        assert_eq!(cache_root(Some(abs("cache")), Some(&abs("data"))), Some(abs("cache").join("ember")));
        assert_eq!(cache_root(None, Some(&abs("data"))), Some(abs("data").join("cache")));
        assert_eq!(cache_root(None, None), None);
        assert_eq!(cache_root(None, Some(Path::new("data"))), None);
    }

    /// FR-F8 (#1221): a downloaded copy is `<cache>/received/<server>/<name>`, one folder per
    /// server, and nothing that leaves the folder resolves.
    #[test]
    fn fr_f8_received_cache_path_is_per_server_and_stays_inside() {
        let cache = if cfg!(windows) { std::path::PathBuf::from(r"C:\cache\ember") } else { std::path::PathBuf::from("/cache/ember") };
        assert_eq!(server_cache_key("http://192.168.0.2:8740/"), "http___192.168.0.2_8740");
        assert_eq!(server_cache_key("peer:ab12"), "peer_ab12");
        assert_eq!(server_cache_key(".."), "_");
        assert_eq!(server_cache_key(""), "_");
        assert_ne!(server_cache_key("http://a:1"), server_cache_key("http://b:1"));
        let base = cache.join("received").join("peer_ab12");
        assert_eq!(received_cache_path(&cache, "peer:ab12", "photos/a.png"), Some(base.join("photos").join("a.png")));
        for bad in ["", "..", "../x", "a/../../x", "/etc/passwd", "a\\b"] {
            assert_eq!(received_cache_path(&cache, "peer:ab12", bad), None, "{bad:?}");
        }
    }

    /// FR-F8 (#1221): one download per file at a time, and the card's progress line.
    #[test]
    fn fr_f8_received_download_progress_and_one_at_a_time() {
        let mut d = Downloads::default();
        assert!(d.begin("a.png"));
        assert!(!d.begin("a.png"), "a second tap starts nothing");
        assert!(d.begin("b.png"));
        d.set("a.png", 512 << 10, Some(1 << 20));
        assert_eq!(d.progress("a.png"), Some((512 << 10, Some(1 << 20))));
        d.end("a.png");
        assert_eq!(d.progress("a.png"), None);
        assert!(d.begin("a.png"), "a finished download can run again");

        assert_eq!(download_percent(0, Some(0)), None);
        assert_eq!(download_percent(5, None), None);
        assert_eq!(download_percent(1, Some(3)), Some(33));
        assert_eq!(download_percent(9, Some(3)), Some(100));
        assert_eq!(download_percent(u64::MAX, Some(u64::MAX)), Some(100));
        assert!(download_label(512 << 10, Some(1 << 20)).starts_with("내려받는 중 50% \u{b7} "));
        assert!(download_label(3, None).starts_with("내려받는 중 "));
    }

    /// FR-F8 (#1221): the card's missing-file sentence is the download error's.
    #[test]
    fn fr_f8_missing_sentence_is_shared_with_the_download() {
        assert_eq!(RECEIVED_FILE_MISSING, crate::core::transfers::ReceivedFileError::Missing.text_ko());
    }

    /// FR-F8: a received file that is gone is said, and the OS is not asked to open it.
    #[test]
    fn fr_f8_a_missing_received_file_is_said() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("gone.pdf");
        assert_eq!(open_received_file(&missing), Err(RECEIVED_FILE_MISSING));
        assert_eq!(reveal_received_file(&missing), Err(RECEIVED_FILE_MISSING));
        assert_eq!(open_received_file(dir.path()), Err(RECEIVED_FILE_MISSING), "a folder is not a received file");
    }

    #[test]
    fn fr_l27_10_the_phone_title_has_no_extra_row_above_it() {
        let src = include_str!("files.rs");
        let production = &src[..src.find("#[cfg(test)]").unwrap()];
        let head = &production[production.find("LazyColumn!(state = page_list,").unwrap()..];
        let head = &head[..head.find("HeaderGap(").unwrap()];
        assert!(!head.contains("Spacer()"), "no row of the screen's own above the header");
        assert!(production.contains("HeaderGap(\"파일\""));
    }

    use super::*;

    #[test]
    fn fr_l32_1_share_sheet_caps_its_scroll_body() {
        // #878, compose-rust#778 (v0.0.11): the body takes Modifier::max_height(room) instead of
        // share_body_estimate or a fixed 640 height.
        let src = include_str!("files.rs");
        let production = &src[..src.find("#[cfg(test)]").unwrap()];
        assert!(!production.contains(&["share_body", "_estimate"].concat()));
        assert!(!production.contains(concat!("TODO(compose-rust#", "778")));
        let sheet = &production[production.find("fn ShareSheet(").unwrap()..];
        let sheet = &sheet[..sheet.find("\n}\n").unwrap()];
        assert!(!sheet.contains(".min(640.0)"), "{sheet}");
        assert!(!sheet.contains(".height(room)"), "{sheet}");
        assert!(sheet.contains("ScrollColumn!(modifier = surface.max_height(room), content = body)"), "{sheet}");
        assert!(!sheet.contains("wrap_lines"), "the receivers no longer wrap into lines");
    }

    /// The share sheet's nodes at `size`, open, with the sample devices and no agents.
    fn share_nodes(size: (f32, f32)) -> Vec<(String, Vec<String>, Vec<String>)> {
        use compose_rust::runtime::{mutable_state_of, remember};
        crate::app::ui::window_size::set_opened_for_test(Some(size));
        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                let open = remember(|| mutable_state_of(true));
                let (model, _) = sample_model();
                ShareSheet(&open, &model.devices, &[], true, false);
            }))
        });
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let mut nodes: Vec<(u32, String, Vec<String>, Vec<String>)> = Vec::new();
        for m in batch.iter() {
            match m {
                Mutation::Create { node_id, widget } => nodes.push((*node_id, format!("{widget:?}"), Vec::new(), Vec::new())),
                Mutation::SetProp { node_id, property, value } => {
                    if let Some(n) = nodes.iter_mut().find(|n| n.0 == *node_id) {
                        n.2.push(format!("{property:?}={value:?}"));
                    }
                }
                Mutation::SetModifier { node_id, modifier, .. } => {
                    if let Some(n) = nodes.iter_mut().find(|n| n.0 == *node_id) {
                        n.3.push(format!("{modifier:?}"));
                    }
                }
                _ => {}
            }
        }
        crate::app::ui::window_size::set_opened_for_test(None);
        compose_rust::window::reset_window_size();
        nodes.into_iter().map(|(_, w, p, m)| (w, p, m)).collect()
    }

    #[test]
    fn fr_l27_7_share_sheet_has_no_title_bar_and_scrolls_receivers_sideways() {
        let _guard = crate::app::services::test_guard();
        for size in [(1440.0, 900.0), (390.0, 844.0)] {
            let nodes = share_nodes(size);
            let texts: Vec<&String> = nodes.iter().flat_map(|n| n.1.iter()).filter(|p| p.starts_with("Text=")).collect();
            assert!(!texts.iter().any(|t| t.contains("\"공유 시트\"")), "{size:?}: no title bar: {texts:?}");
            assert!(texts.iter().any(|t| t.contains("Ember로 보내기")), "{size:?}: {texts:?}");
            // Only the lines between the three actions: no line under a header.
            assert_eq!(nodes.iter().filter(|n| n.0 == "Divider").count(), 2, "{size:?}");
            // One sideways row for the devices; no agents, so their line says so.
            assert_eq!(nodes.iter().filter(|n| n.0 == "ScrollRow").count(), 1, "{size:?}");
            // The body is a capped ScrollColumn (`SizeIn` with `max_h`), not a fixed-height one.
            let scrolls: Vec<_> = nodes.iter().filter(|n| n.0 == "ScrollColumn").collect();
            assert_eq!(scrolls.len(), 1, "{size:?}");
            assert!(scrolls[0].2.iter().any(|m| m.starts_with("SizeIn") && m.contains("max_height:")), "{size:?}: {:?}", scrolls[0].2);
            assert!(!scrolls[0].2.iter().any(|m| m.starts_with("Height(")), "{size:?}: {:?}", scrolls[0].2);
            // The sheet's close button (32 px, clickable) is still there, in the file card.
            let close = nodes.iter().any(|n| n.1.iter().any(|p| p.starts_with("OnClick=")) && n.2.windows(2).any(|w| w[0] == "Width(32.0)" && w[1] == "Height(32.0)"));
            assert!(close, "{size:?}: close button");
        }
        // The dialog draws the mockup's 36 x 5 grab bar; the bottom sheet leaves it to the toolkit.
        let grab = |nodes: &[(String, Vec<String>, Vec<String>)]| nodes.iter().any(|n| n.2.windows(2).any(|w| w[0] == "Width(36.0)" && w[1] == "Height(5.0)"));
        assert!(grab(&share_nodes((1440.0, 900.0))));
        assert!(!grab(&share_nodes((390.0, 844.0))));
        // Review r6: a receiver name on two lines (BREW의 / iPhone) started its second line at
        // the left of the 72 px tile while the caption under it was centred.
        // Review r6 again: names wrapped to two lines; the mockup keeps one with an ellipsis.
        let (model, _) = sample_model();
        let names: Vec<String> = share_devices(&model.devices)
            .iter()
            .map(|d| format!("Text=String({:?})", fit_label(&d.name, 72.0, Fs::Xs2.size())))
            .collect();
        assert!(!names.is_empty());
        assert!(names.iter().any(|n| n.contains('\u{2026}')), "a long sample name is cut: {names:?}");
        for size in [(1440.0, 900.0), (390.0, 844.0)] {
            let nodes = share_nodes(size);
            for name in &names {
                let node = nodes.iter().find(|n| n.1.iter().any(|p| p == name)).unwrap_or_else(|| panic!("{size:?}: no {name}"));
                assert!(node.1.iter().any(|p| p.starts_with("TextAlign=")), "{size:?}: {name} is centred: {:?}", node.1);
                assert!(node.1.iter().any(|p| p == "MaxLines=Integer(1)"), "{size:?}: {name} on one line: {:?}", node.1);
            }
            // `.fl-sh-av i`: a 12 px dot with a 2 px `surface-2` ring on each online device.
            let p = ember_theme().palette;
            let ring = format!("{:?}", compose_rust::schema::Modifier::Border { width: 2.0, paint: paint(p.surface_2) });
            let dots = nodes.iter().filter(|n| n.2.contains(&ring) && n.2.windows(2).any(|w| w[0] == "Width(12.0)" && w[1] == "Height(12.0)")).count();
            let online = share_devices(&model.devices).iter().filter(|d| d.online).count();
            assert_eq!(dots, online, "{size:?}");
            let green = format!("{:?}", compose_rust::schema::Modifier::Background(paint(p.green.strong)));
            assert!(nodes.iter().any(|n| n.2.contains(&green) && n.2.contains(&ring)), "a nearby device is green");
            let texts: Vec<&String> = nodes.iter().flat_map(|n| n.1.iter()).filter(|p| p.starts_with("Text=")).collect();
            assert!(texts.iter().any(|t| t.contains("\"팀원에게\"")), "{size:?}: {texts:?}");
            assert!(!texts.iter().any(|t| t.contains("에이전트에게")), "{size:?}");
        }
    }

    use compose_rust::protocol::{decode_batch, HostEvent, Mutation, PropertyValue};
    use compose_rust::{Host, Recomposer};

    #[test]
    fn fr_l27_the_device_grid_and_columns_follow_the_mockup_breakpoints() {
        assert_eq!((device_cols(1440.0), device_cols(768.0), device_cols(390.0)), (4, 4, 2));
        assert_eq!((page_pad(1440.0), page_pad(1024.0), page_pad(768.0), page_pad(390.0)), (32.0, 24.0, 24.0, 16.0));
        // Seven tiles in four columns: the last tile of the second row takes two columns.
        assert_eq!(grid_weights(7, 4), vec![vec![1.0; 4], vec![1.0, 1.0, 2.0]]);
        assert_eq!(grid_weights(6, 4), vec![vec![1.0; 4], vec![1.0, 3.0]]);
        assert_eq!(grid_weights(5, 2), vec![vec![1.0, 1.0], vec![1.0, 1.0], vec![2.0]]);
        assert_eq!(grid_weights(4, 4), vec![vec![1.0; 4]]);
        assert!(grid_weights(0, 4).is_empty());
        assert!(side_by_side(1440.0) && !side_by_side(1024.0));
    }

    /// The inner width of the stage card at `w`, as the screen computes it.
    fn stage_avail(w: f32) -> f32 {
        use crate::app::ui::shell::{nav_mode, ShellMode};
        let nav = match nav_mode(w, false) {
            ShellMode::BottomTabs => 0.0,
            ShellMode::Rail => RAIL_W,
            ShellMode::Sidebar => SIDE_W,
        };
        (w - nav - 2.0 * page_pad(w)).max(280.0) - 2.0 * PAD_CARD_H
    }

    #[test]
    fn fr_l27_the_agent_grid_uses_the_mockup_device_columns() {
        let cols: Vec<_> = [1440.0, 1024.0, 768.0, 390.0].into_iter().map(device_cols).collect();
        assert_eq!(cols, vec![4, 4, 4, 2]);
    }

    #[test]
    fn fr_l27_device_tiles_have_equal_widths_and_a_short_row_keeps_the_column() {
        assert_eq!(equal_rows(2, 4), vec![(2, 2)]);
        assert_eq!(equal_rows(5, 4), vec![(4, 0), (1, 3)]);
        assert_eq!(equal_rows(4, 2), vec![(2, 0), (2, 0)]);
        assert!(equal_rows(0, 4).is_empty());
        // Four device columns at 768 as in the mockup: 4 tiles of the same width.
        let w = tile_width(stage_avail(768.0), device_cols(768.0), SP[2]);
        assert!(w > 130.0 && (w * 4.0 + 3.0 * SP[2] - stage_avail(768.0)).abs() < 0.01);
    }

    #[test]
    fn fr_l27_the_history_filter_separates_sent_received_and_problems() {
        let (m, _) = sample_model();
        let n = |f: HistoryFilter| m.history.iter().filter(|h| f.matches(h)).count();
        assert_eq!((n(HistoryFilter::All), n(HistoryFilter::Sent), n(HistoryFilter::Received), n(HistoryFilter::Problems)), (3, 1, 0, 2));
    }

    #[test]
    fn fr_l27_the_kpis_carry_pills_units_and_the_meter() {
        let (m, _) = sample_model();
        let k = kpi_cells(&m);
        assert_eq!((k[0].value.as_str(), k[0].pill.clone()), ("4", Some(("전체 7".to_string(), PillTone::Green))));
        assert_eq!(k[1].pill.as_ref().map(|p| p.0.as_str()), Some("멈춤 1"));
        assert!(k[2].available);
        assert_eq!(k[2].value, "12 KB");
        assert_eq!((k[3].unit, k[3].meter), ("%", Some(75)));
        // No service data: only the connected count is known.
        let none = FilesModel { ready: false, ..m };
        let k = kpi_cells(&none);
        assert!(k[0].available && !k[1].available && !k[2].available && !k[3].available);
        assert_eq!(k[2].value, UNAVAILABLE);
    }

    #[test]
    fn fr_l27_kpi_cells_sent_week_shows_zero_bytes_when_ready_and_unavailable_when_not() {
        const NOW: i64 = 1_800_000_000_000;
        let (mut m, _) = sample_model();
        m.history.clear();
        let k_ready = kpi_cells_at(&m, NOW);
        assert!(k_ready[2].available);
        assert_eq!(k_ready[2].value, "0 B");

        m.ready = false;
        let k_not_ready = kpi_cells_at(&m, NOW);
        assert!(!k_not_ready[2].available);
        assert_eq!(k_not_ready[2].value, UNAVAILABLE);
    }

    #[test]
    fn capture_scroll_names_a_start_and_composes_every_block() {
        // compose-rust#385: the review start scrolls the page; no block is left out.
        assert_eq!(capture_scroll(None), None);
        assert_eq!(capture_scroll(Some("bottom")), Some(CaptureScroll::End));
        assert_eq!(capture_scroll(Some("agents")), Some(CaptureScroll::To(EST_HEAD + EST_DEVICES)));
        assert_eq!(capture_scroll(Some("history")), Some(CaptureScroll::To(EST_HEAD + EST_DEVICES + EST_AGENTS + EST_TRAY + EST_TRANSFERS)));
        assert_eq!(capture_scroll(Some("700")), Some(CaptureScroll::To(700.0)));
        assert_eq!(capture_scroll(Some("junk")), None);
        let production = include_str!("files.rs").split("#[cfg(test)]").next().unwrap();
        assert!(!production.contains(concat!("skip", ".show(")));
        assert!(production.contains("LazyColumn!(state = page_list, modifier = Modifier::new().fill_max_width().fill_max_height(),"));
    }

    #[test]
    fn fr_l27_spanning_tiles_line_up_with_the_columns_above() {
        // 4 columns, 12 gap, 1000 wide: a column is 241; two columns are 494 (= 2 * 241 + 12).
        let w = grid_widths(7, 4, 1000.0, 12.0);
        assert_eq!(w[0].len(), 4);
        assert!((w[0].iter().sum::<f32>() + 3.0 * 12.0 - 1000.0).abs() < 0.01);
        assert!((w[1].iter().sum::<f32>() + 2.0 * 12.0 - 1000.0).abs() < 0.01);
        assert!((w[1][2] - (2.0 * w[0][0] + 12.0)).abs() < 0.01);
    }

    #[test]
    fn fr_l27_files_are_typed_by_extension_and_history_groups_by_day() {
        assert_eq!(FileKind::of("IMG_2041.MOV"), FileKind::Video);
        assert_eq!(FileKind::of("a.tar"), FileKind::Zip);
        assert_eq!(FileKind::of("noext"), FileKind::Doc);
        assert_eq!(split_when("어제 22:10"), ("어제", "22:10"));
        let (m, _) = sample_model();
        let days = history_days(&m.history, &[0, 1, 2]);
        assert_eq!(days.iter().map(|(d, v)| (*d, v.len())).collect::<Vec<_>>(), vec![("오늘", 1), ("어제", 2)]);
        assert_eq!(history_devices(&m.history).len(), 3);
        assert_eq!(route_line(Some(PathKind::Direct)), "종단 간 암호화 \u{b7} P2P 직접 연결");
    }

    #[test]
    fn fr_l27_a_target_chip_grows_with_its_label() {
        assert!(target_chip_width("macbook-pro", 16.0) > target_chip_width("gpu", 16.0));
        assert!(target_chip_width("gpu", 22.0) > target_chip_width("gpu", 16.0));
    }

    #[test]
    fn fr_l27_5_a_phone_chip_keeps_a_name_that_fits_the_mockup_cap() {
        let inner = chip_avail(390.0);
        assert_eq!(shown_label("win-desktop", true, 16.0, inner), "win-desktop 오프라인");
        assert_eq!(shown_label("studio-workstation", false, 16.0, inner), "studio-workstation");
    }

    #[test]
    fn fr_l27_5_a_real_send_sheet_offers_the_native_picker() {
        if !file_picker_available() {
            return; // the Renderer answered that this platform has no dialog (compose-rust#483)
        }
        let _guard = crate::app::services::test_guard();
        // With a main server chosen: on demo data the sheet stages demo files instead.
        let _server = crate::app::demo::test_state::with_server();
        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                let st = remember(|| State {
                    sheet: mutable_state_of(Some(SendDraft::default())),
                    ..State::new()
                });
                SendSheet(&st, &[], &[], true, false, 768.0);
            }))
        });
        let raw = host.rebuild().expect("rebuild");
        let all = texts(&decode_batch(raw).expect("decode"));
        assert!(all.iter().any(|value| value == "파일 고르기"), "picker missing: {all:?}");
    }

    #[test]
    fn fr_l27_the_sample_fills_every_section() {
        let (m, offers) = sample_model();
        assert!(m.ready && !m.devices.is_empty() && !m.transfers.is_empty() && !m.received.is_empty());
        assert_eq!(offers.len(), 1);
        assert_eq!(connected_count(&m.devices), 4);
    }

    fn texts(batch: &[Mutation<'_>]) -> Vec<String> {
        batch
            .iter()
            .filter_map(|m| match m {
                Mutation::SetProp { value: PropertyValue::String(s), .. } => Some(s.to_string()),
                _ => None,
            })
            .collect()
    }

    /// The texts of the rows the renderer asks the screen's lists for (NFR-L8), after `batches`.
    fn asked_rows(host: &mut Host, batches: &[&Vec<Mutation<'_>>]) -> Vec<String> {
        use super::super::transcript_list::tests::range_handler;
        use compose_rust::EventPayload;
        let lists: std::collections::HashMap<u32, u64> = batches.iter().flat_map(|b| b.iter()).filter_map(range_handler).collect();
        let mut all = Vec::new();
        for (list, handler) in lists {
            let ask = HostEvent::new(list, handler, EventPayload::RangeRequested { start: 0, count: 40, first_visible: 0, focused: None });
            let (bytes, _) = host.dispatch(ask).expect("the rows");
            all.extend(texts(&decode_batch(bytes).expect("decode")));
        }
        all
    }

    /// The history as `n` transfers, a hundred a day.
    fn long_history(n: usize) -> FilesModel {
        let (model, _) = sample_model();
        let base = model.history[0].clone();
        let history = (0..n)
            .map(|i| HistoryEntry { name: format!("file-{i}.pdf"), when: format!("{}일전 10:{:02}", i / 100, i % 60), ..base.clone() })
            .collect();
        FilesModel { history, ..model }
    }

    #[test]
    fn nfr_l8_ten_times_the_transfer_history_makes_no_more_nodes() {
        let _guard = crate::app::services::test_guard();
        // The screen takes its model by reference and keeps its own copy for the rows, so an entry
        // that is not drawn holds its names and times, and its place in a line.
        super::super::bounded::assert_bounded("transfer history", 200, 640, |n| {
            let model = Rc::new(long_history(n));
            move || FilesScreenWith(&model, Vec::new(), Vec::new(), &Extras::default())
        });
    }

    #[test]
    fn nfr_l8_a_history_line_names_its_transfers_and_the_filters_still_hold() {
        let model = long_history(150);
        let wide = HistoryView::new(&model.history, HistoryFilter::All, 0, 1440.0);
        assert_eq!(wide.lines.len(), 75, "two transfers a line");
        assert_eq!(wide.lines[0], HistoryLine { first: 0, second: Some(1), new_day: true, rule: false });
        assert_eq!(wide.lines[50], HistoryLine { first: 100, second: Some(101), new_day: true, rule: true });
        let phone = HistoryView::new(&model.history, HistoryFilter::All, 0, 390.0);
        assert_eq!(phone.lines.len(), 150);
        // A device that left the history falls back to the last one there is, as before.
        let peer = HistoryView::new(&model.history, HistoryFilter::All, 9, 390.0);
        assert_eq!((peer.peer, peer.lines.len()), (1, 150));
        assert!(HistoryView::new(&[], HistoryFilter::All, 3, 390.0).lines.is_empty());
    }

    #[test]
    fn fr_l27_the_files_screen_shows_the_sections_and_says_what_is_not_ready() {
        use compose_rust::{EventPayload, WindowHeightClass, WindowSizeClass};
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let mut host = Host::new(|| Box::new(Recomposer::new(FilesScreen)));
        let built = host.rebuild().expect("rebuild").to_vec();
        let built = decode_batch(&built).expect("decode");
        let mut all = texts(&built);
        let event = HostEvent::new(0, 0, EventPayload::WindowSizeChanged {
                width_dp: 1440.0,
                height_dp: 900.0,
                class: WindowSizeClass::Expanded,
                height_class: WindowHeightClass::Medium,
                safe_area_top: 0.0,
                safe_area_leading: 0.0,
                safe_area_trailing: 0.0,
                safe_area_bottom: 0.0,
            });
        let sized = host.dispatch(event).expect("dispatch").0.to_vec();
        let sized = decode_batch(&sized).expect("decode");
        all.extend(texts(&sized));
        all.extend(asked_rows(&mut host, &[&built, &sized]));
        let has = |want: &str| all.iter().any(|t| t.contains(want));
        for want in ["파일", "장비", "에이전트에게 보내기", "전송 중", "받은 파일", "전송 기록", UNAVAILABLE] {
            assert!(has(want), "missing {want}: {all:?}");
        }
        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_l27_agent_tile_opens_conversation_on_card_click_without_buttons() {
        use compose_rust::{EventPayload, PropertyKind};
        let _guard = crate::app::services::test_guard();
        let ui = shared_ui();
        ui.go(crate::app::ui::Route::Projects);
        let mut host = Host::new(|| {
            Box::new(Recomposer::new(|| {
                let member = CrewMember {
                    id: "demo-s1".into(),
                    title: "프록시 리팩토링".into(),
                    project: "demo-project".into(),
                    agent: "claude".into(),
                    waiting: false,
                };
                AgentTile(&member, shared_ui(), 200.0);
            }))
        });
        let raw = host.rebuild().expect("rebuild").to_vec();
        let batch = decode_batch(&raw).expect("decode");
        let all = texts(&batch);
        assert!(!all.iter().any(|t| t == "대화 열기"), "unexpected 대화 열기 button: {all:?}");
        assert!(!all.iter().any(|t| t == "보내기"), "unexpected 보내기 button: {all:?}");

        // The card itself is the sole OnClick target and opens the conversation.
        let click_targets: Vec<(u32, u64)> = batch
            .iter()
            .filter_map(|m| match m {
                Mutation::SetProp {
                    node_id,
                    property: PropertyKind::OnClick,
                    value: PropertyValue::Integer(h),
                } => Some((*node_id, *h as u64)),
                _ => None,
            })
            .collect();
        assert_eq!(click_targets.len(), 1, "expected only the card click handler: {click_targets:?}");
        let (card_node, card_handler) = click_targets[0];
        host.dispatch(HostEvent::new(card_node, card_handler, EventPayload::Clicked))
            .expect("dispatch card click");
        assert_eq!(
            ui.route.get_untracked(),
            crate::app::ui::Route::Conversation("demo-s1".into())
        );
    }

    /// The screen's texts for a model, rendered once at the default window size.
    fn screen_texts(model: FilesModel) -> Vec<String> {
        let mut host = Host::new(move || {
            let model = model.clone();
            Box::new(Recomposer::new(move || {
                FilesScreenWith(&model, Vec::new(), Vec::new(), &Extras::default());
            }))
        });
        let built = host.rebuild().expect("rebuild").to_vec();
        let built = decode_batch(&built).expect("decode");
        let mut all = texts(&built);
        all.extend(asked_rows(&mut host, &[&built]));
        all
    }

    #[test]
    fn fr_l27_2_the_devices_card_names_the_sending_device() {
        let _guard = crate::app::services::test_guard();
        let (model, _) = sample_model();
        let sender = if is_demo() { "mac-mini".to_string() } else { crate::app::terminal_stream::device_name() };
        let all = screen_texts(model);
        assert!(all.iter().any(|t| t == "보내는 장비"), "sending-device label: {all:?}");
        assert!(all.contains(&sender), "missing sending device {sender}: {all:?}");
    }

    // FR-L27.9 (#786)
    #[test]
    fn fr_l27_9_the_screen_shows_a_lost_server_without_the_send_sheet() {
        let _guard = crate::app::services::test_guard();
        compose_rust::window::reset_window_size();
        let (model, _) = sample_model();
        let line = format!("{}. {}", crate::app::ui::files::SERVER_LOST, crate::app::ui::files::SERVER_LOST_KEPT);

        let lost = FilesModel { lost: true, ..model.clone() };
        assert_eq!(crate::app::ui::files::server_status(&lost).as_deref(), Some(line.as_str()));
        let all = screen_texts(lost);
        assert!(all.iter().any(|t| t == &line), "missing the status line: {all:?}");
        // The kept lists are still drawn under it (FR-L27.8).
        assert!(all.iter().any(|t| t.contains("design-assets")), "the kept transfer: {all:?}");

        // The server answers again: the line is gone.
        let up = FilesModel { lost: false, ..model };
        let all = screen_texts(up);
        assert!(!all.iter().any(|t| t.contains(crate::app::ui::files::SERVER_LOST)), "a stale status line: {all:?}");
        compose_rust::window::reset_window_size();
    }

    #[test]
    fn fr_l27_7_the_share_sheet_is_400_wide_like_the_mockup() {
        assert_eq!(SHARE_SHEET_WIDTH, 400.0);
        assert_eq!(super::super::components::sheet_width(1440.0, SHARE_SHEET_WIDTH), 400.0);
        assert_eq!(super::super::components::sheet_width(390.0, SHARE_SHEET_WIDTH), 390.0);
    }

    #[test]
    fn fr_l27_5_the_tray_button_opens_the_platform_file_dialog() {
        // compose-rust#483 (#673): outside the demo 파일 고르기 asks for the platform's dialog and
        // its one answer goes through `pick_outcome` (tested in `ui/files.rs`).
        let production = include_str!("files.rs").split("#[cfg(test)]").next().unwrap();
        let (stage, rest) = production.split_once("\nfn pick_send_files(").unwrap();
        let stage = stage.split_once("\nfn Stage(").unwrap().1;
        let picker = rest.split_once("\n}\n").unwrap().0;
        assert!(stage.contains("pick_send_files(move |draft| s.set(Some(draft)), move || version.set(version.get_untracked() + 1));"));
        assert!(picker.contains("compose_rust::FileDialog::open_files().title(FILE_DIALOG_TITLE).show(move |result| {"));
        for arm in [
            "compose_rust::FileDialogResult::Chosen { paths, .. } => pick_outcome(Some(paths), true),",
            "compose_rust::FileDialogResult::Cancelled => pick_outcome(None, true),",
            "compose_rust::FileDialogResult::Unavailable => pick_outcome(None, false),",
            "PickOutcome::Draft(draft) => on_pick(draft),",
            "note_file_picker_unavailable();",
            "notice::post(why);",
        ] {
            assert!(picker.contains(arm), "{arm}");
        }
        // The platform answers whether it has a dialog (macOS and Windows do); the button turns
        // off only after an "unavailable" answer, never by a `cfg` on the platform.
        assert!(stage.contains("let can_pick = file_picker_available() || demo;"), "the button is off where there is no dialog");
    }

    #[test]
    fn fr_l27_5_files_dropped_on_a_device_open_the_send_sheet_for_it() {
        // `files.js` drop on `.fl-dev`: the dropped files go to that device (compose-rust#485).
        let paths = vec!["/tmp/a.txt".to_string(), "/tmp/b.png".to_string()];
        assert_eq!(
            drop_draft("d1", &paths),
            Some(SendDraft { target: Some(SendTarget::Device("d1".into())), files: paths })
        );
        assert_eq!(drop_draft("d1", &[]), None, "a drop with no path is a tap");
        // Each device tile is a drop target around the clickable card.
        let _guard = crate::app::services::test_guard();
        fn tile() {
            let (model, _) = sample_model();
            let extras = sample_extras();
            DeviceTile(&model.devices[0], extras.devices.get(&model.devices[0].id), |_| {});
        }
        let mut host = compose_rust::Host::new(|| Box::new(compose_rust::Recomposer::new(tile)));
        let batch = compose_rust::protocol::decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let widgets: Vec<String> = batch
            .iter()
            .filter_map(|m| match m {
                compose_rust::protocol::Mutation::Create { widget, .. } => Some(format!("{widget:?}")),
                _ => None,
            })
            .collect();
        assert!(widgets.iter().any(|w| w == "FileDropTarget"), "{widgets:?}");
        assert!(batch.iter().any(|m| matches!(m, compose_rust::protocol::Mutation::SetProp { property: compose_rust::PropertyKind::OnFilesDropped, .. })));
    }

    #[test]
    fn fr_l27_7_share_sheet_file_card_opens_file_dialog_when_available() {
        let _guard = crate::app::services::test_guard();
        let production = include_str!("files.rs").split("#[cfg(test)]").next().unwrap();
        let sheet = &production[production.find("fn ShareSheet(").unwrap()..];
        assert!(sheet.contains("share_file_card(&files, picker)"));
        assert!(sheet.contains("pick_send_files(move |draft| picked.set(draft.files), move || answer.set(answer.get_untracked() + 1));"));
        let nodes = share_nodes((1440.0, 900.0));
        let has_picker = nodes.iter().any(|n| {
            n.0 == "Box"
                && n.1.iter().any(|p| p == "AccessibleName=String(\"파일 고르기\")")
                && n.1.iter().any(|p| p.starts_with("OnClick="))
        });
        assert_eq!(has_picker, file_picker_available());
    }

    #[test]
    fn fr_l27_5_offline_device_target_selection_is_prevented_and_notified() {
        let (model, _) = sample_model();
        let draft = SendDraft::default();
        // Online device can be chosen.
        let ok = choose_target(&draft, &model.devices, SendTarget::Device("d1".into()));
        assert!(ok.is_ok());
        assert_eq!(ok.unwrap().target, Some(SendTarget::Device("d1".into())));

        // Offline device is rejected with honest reason.
        let err = choose_target(&draft, &model.devices, SendTarget::Device("d6".into()));
        assert!(err.is_err());
        assert_eq!(err.unwrap_err(), "win-desktop은(는) 지금 연결되어 있지 않습니다");

        // Sleeping device is also rejected as send target.
        let err_sleep = choose_target(&draft, &model.devices, SendTarget::Device("d5".into()));
        assert!(err_sleep.is_err());
        assert_eq!(err_sleep.unwrap_err(), "Pixel 10은(는) 지금 연결되어 있지 않습니다");
    }

    #[test]
    fn fr_l27_5_demo_mode_allows_picking_demo_files_and_sending_updates_transfers_and_kpis() {
        let _guard = crate::app::services::test_guard();
        let svc = crate::app::ui::files::DemoTransferService::new();
        let initial_transfers = svc.transfers().len();
        let (model_before, _) = sample_model();
        let kpis_before = kpi_cells(&model_before);

        // Stage demo files and send to online device "d1".
        let demo_fls = demo_files();
        assert!(!demo_fls.is_empty());
        let send_res = svc.send("d1", vec![demo_fls[0].to_string()]);
        assert!(send_res.is_ok());

        // Transfers increased by 1 (inserted at index 0).
        let transfers_after = svc.transfers();
        assert_eq!(transfers_after.len(), initial_transfers + 1);
        let first = transfers_after.first().unwrap();
        assert_eq!(first.name, demo_fls[0]);
        assert_eq!(first.device, "macbook-pro");
        assert_eq!(first.direction, Direction::Send);

        // Model built with updated service reflects the new transfer and KPI count.
        let model_after = FilesModel {
            transfers: transfers_after,
            ..model_before
        };
        let kpis_after = kpi_cells(&model_after);
        let before_active: usize = kpis_before[1].value.parse().unwrap();
        let after_active: usize = kpis_after[1].value.parse().unwrap();
        assert_eq!(after_active, before_active + 1);
    }

    #[test]
    fn fr_l27_4_demo_mode_offers_accept_and_decline_interactively() {
        let _guard = crate::app::services::test_guard();
        let svc = crate::app::ui::files::DemoTransferService::new();
        let pending = svc.pending_offers();
        assert!(!pending.is_empty());
        let target_id = pending[0].id.clone();
        let expected_files = pending[0].files.len().max(1);
        let mut answered = Vec::new();

        // Accept offer adds active receiving transfers and removes the offer.
        let trs_before = svc.transfers().len();
        let ok = answer_offer(&svc, &pending, &mut answered, &target_id, Answer::Accept);
        assert!(ok);
        assert_eq!(svc.transfers().len(), trs_before + expected_files);
        assert!(answered.contains(&target_id));

        // Visible offers now excludes answered
        let visible = visible_offers(&pending, &answered);
        assert!(!visible.iter().any(|o| o.id == target_id));
    }

    #[test]
    fn fr_l27_2_clean_member_names_prevent_awkward_agent_tile_ellipsis() {
        assert_eq!(
            clean_member_name("demo-project", "claude-code", "개발"),
            "demo-claude"
        );
        assert_eq!(
            clean_member_name("darkpyonix-ember", "gemini-cli", "기획"),
            "ember-gemini"
        );
        assert_eq!(
            clean_member_name("core-repo", "codex", "테스트"),
            "core-codex"
        );
    }

    fn phone_kpi() {
        let cell = KpiCell { label: "연결된 장비", value: "4".into(), unit: "", pill: None, meter: None, available: true };
        KpiView(&cell, true);
    }

    fn wide_kpi() {
        let cell = KpiCell { label: "연결된 장비", value: "4".into(), unit: "", pill: None, meter: None, available: true };
        KpiView(&cell, false);
    }

    /// The size the KPI's value text is sent with.
    fn value_size(content: fn()) -> f32 {
        use compose_rust::protocol::{decode_batch, Mutation, PropertyValue};
        use compose_rust::{Host, PropertyKind, Recomposer};
        let mut host = Host::new(move || Box::new(Recomposer::new(content)));
        let batch = decode_batch(host.rebuild().expect("rebuild")).expect("decode");
        let node = batch
            .iter()
            .find_map(|m| match m {
                Mutation::SetProp { node_id, property: PropertyKind::Text, value: PropertyValue::String(s) } if *s == "4" => Some(*node_id),
                _ => None,
            })
            .expect("the value text");
        batch
            .iter()
            .find_map(|m| match m {
                Mutation::SetProp { node_id, property: PropertyKind::FontSize, value: PropertyValue::Float(f) } if *node_id == node => Some(*f),
                _ => None,
            })
            .expect("the value's size")
    }

    /// Review F5: a KPI value is 18 on a phone (`.kpi .v` at 560 px and below), 28 above.
    #[test]
    fn f5_phone_kpi_values_are_18() {
        let _guard = crate::app::services::test_guard();
        assert_eq!(value_size(phone_kpi), 18.0);
        assert_eq!(value_size(wide_kpi), 28.0);
    }

    /// Review F8: the offer card is left out while the send or the share sheet is open, so it
    /// is not drawn bright above the scrim.
    #[test]
    fn f8_offer_card_waits_under_a_sheet() {
        let src = include_str!("files.rs");
        let screen = src.split("pub fn FilesScreenWith(").nth(1).unwrap().split("\n}\n").next().unwrap();
        assert!(screen.contains("offers.first().filter(|_| offer_card_shown(true, sheet_open, share_open.get()))"));
        assert!(!screen.contains("if let Some(offer) = offers.first() {"));
    }

    /// #487 / #786: devices card uses "보내는 장비" with scanning/offline pill, 768 header puts
    /// actions beside the title, and a lost server marks device tiles offline while keeping lists.
    #[test]
    fn fr_l27_lost_server_marks_device_tiles_offline_and_keeps_lists() {
        let (model, _) = sample_model();
        let lost = FilesModel { lost: true, ..model };
        let all = screen_texts(lost);
        assert!(all.iter().any(|t| t == "보내는 장비"), "devices card header: {all:?}");
        assert!(all.iter().any(|t| t == "오프라인"), "offline status shown when server is lost: {all:?}");
        assert!(all.iter().any(|t| t == "전송 중"), "transfer list kept when server is lost");
        assert!(all.iter().any(|t| t == "전송 기록"), "history list kept when server is lost");
        let src = include_str!("files.rs");
        assert!(src.contains("HeaderGap(\"파일\""), "header exists");
        assert!(src.contains("if compact || w > 900.0"), "768 uses the tablet header");
    }
}
