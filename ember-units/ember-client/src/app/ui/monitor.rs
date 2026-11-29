//! The computer monitor sheet (FR-L21; `docs/DESIGN.md` section 6.9).
//!
//! The server serves one metrics sample per request (FR-X7, `GET /api/computers/{id}/metrics`).
//! The sheet polls it while open and keeps a [`MonitorFeed`]: the last two samples (network
//! counters become rates by differencing them) and a short rolling series per card. A card
//! the node cannot fill says why; fans are not collected yet and say "준비 중입니다". The
//! functions below are pure so that rates, formats, sort and empty states are tested without a
//! window. The temperature meter shows the hottest sensor on a fixed 0 to 100 degree Celsius
//! scale (memory and disk meters use their percent).

use crate::core::api::{MemoryMetrics, MetricsSample, SessionProcess};
use crate::core::state::Reachability;

use crate::app::ui::project::{Member, ProjectBox};

/// The metric cards of the monitor, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    Cpu,
    Gpu,
    Memory,
    Temperature,
    Disk,
    Network,
    Fans,
}

impl Metric {
    pub const ALL: [Metric; 7] = [
        Metric::Cpu,
        Metric::Gpu,
        Metric::Memory,
        Metric::Temperature,
        Metric::Disk,
        Metric::Network,
        Metric::Fans,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Metric::Cpu => "CPU",
            Metric::Gpu => "GPU",
            Metric::Memory => "메모리",
            Metric::Temperature => "온도",
            Metric::Disk => "디스크",
            Metric::Network => "네트워크",
            Metric::Fans => "팬",
        }
    }
}

/// Where the live values come from. Nothing implements it with real data until ember node
/// reports them (FR-X7). `None` means "not reported", never an estimate.
pub trait ComputerMetrics {
    /// The latest samples of one metric, oldest first.
    fn series(&self, metric: Metric) -> Option<Vec<f32>>;
    /// The computer's process list.
    fn processes(&self) -> Option<Vec<ProcessRow>>;
}

/// The source used today: reports nothing.
pub struct NoMetrics;

impl ComputerMetrics for NoMetrics {
    fn series(&self, _metric: Metric) -> Option<Vec<f32>> {
        None
    }
    fn processes(&self) -> Option<Vec<ProcessRow>> {
        None
    }
}

/// Samples kept per graph: one minute at one sample a second.
pub const SERIES_CAP: usize = 60;

/// Fold new samples into a rolling series: append, drop non-finite values, keep the newest `cap`.
pub fn fold_samples(prev: &[f32], incoming: &[f32], cap: usize) -> Vec<f32> {
    let mut out: Vec<f32> = prev
        .iter()
        .chain(incoming.iter())
        .copied()
        .filter(|v| v.is_finite())
        .collect();
    if out.len() > cap {
        out.drain(..out.len() - cap);
    }
    out
}

/// One row of the process table.
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessRow {
    pub pid: Option<u32>,
    pub name: String,
    /// CPU percent, when reported.
    pub cpu: Option<f32>,
    /// Resident memory in bytes, when reported.
    pub mem: Option<u64>,
    /// The session of a member's agent process (FR-L21: the row opens it).
    pub session: Option<String>,
    pub agent: String,
    pub leader: bool,
    /// Watts drawn by the process, when reported (#389).
    pub power: Option<f32>,
    /// The OS process name of a member row matched by its pid; `name` is then the member's.
    pub process: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Pid,
    Cpu,
    Power,
    Memory,
}

/// The table's sort, kept by the sheet across updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SortState {
    pub key: SortKey,
    pub descending: bool,
}

impl Default for SortState {
    fn default() -> Self {
        SortState {
            key: SortKey::Cpu,
            descending: true,
        }
    }
}

/// A click on a header: the same key flips the direction; a new key starts descending for CPU,
/// power and memory and ascending for name and PID.
pub fn toggle_sort(state: SortState, key: SortKey) -> SortState {
    if state.key == key {
        SortState {
            key,
            descending: !state.descending,
        }
    } else {
        SortState {
            key,
            descending: matches!(key, SortKey::Cpu | SortKey::Power | SortKey::Memory),
        }
    }
}

/// Sort rows by the state. Rows without the value go last in either direction; ties break by
/// name, then PID, so rows do not jump between updates.
pub fn sort_rows(rows: &mut [ProcessRow], state: SortState) {
    use std::cmp::Ordering;
    // `None` goes last in both directions, so the direction applies to known values only.
    fn known<T: PartialOrd>(a: &Option<T>, b: &Option<T>, desc: bool) -> Ordering {
        match (a, b) {
            (Some(x), Some(y)) => {
                let o = x.partial_cmp(y).unwrap_or(Ordering::Equal);
                if desc {
                    o.reverse()
                } else {
                    o
                }
            }
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
    }
    let desc = state.descending;
    rows.sort_by(|a, b| {
        let primary = match state.key {
            SortKey::Name => {
                let o = a.name.cmp(&b.name);
                if desc {
                    o.reverse()
                } else {
                    o
                }
            }
            SortKey::Pid => known(&a.pid, &b.pid, desc),
            SortKey::Cpu => known(&a.cpu, &b.cpu, desc),
            SortKey::Power => known(&a.power, &b.power, desc),
            SortKey::Memory => known(&a.mem, &b.mem, desc),
        };
        primary
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.pid.cmp(&b.pid))
    });
}

/// Members of the projects assigned to a computer, once each: every member of the assigned
/// projects. Which of them has a process here comes from the sample's `sessions` ([`member_rows`]).
pub fn computer_members(projects: &[String], boxes: &[ProjectBox]) -> Vec<Member> {
    let mut out: Vec<Member> = Vec::new();
    for b in boxes.iter().filter(|b| projects.contains(&b.id)) {
        for m in &b.members {
            if !out.iter().any(|o| o.session_id == m.session_id) {
                out.push(m.clone());
            }
        }
    }
    out
}

/// Agent process rows for members; CPU, memory and PID are unknown until FR-X7.
pub fn agent_rows(members: &[Member]) -> Vec<ProcessRow> {
    members
        .iter()
        .map(|m| ProcessRow {
            pid: None,
            name: m.name.clone(),
            cpu: None,
            mem: None,
            session: Some(m.session_id.clone()),
            agent: m.agent.clone(),
            leader: m.leader,
            power: None,
            process: None,
        })
        .collect()
}

/// Mark the rows of members' agent processes (FR-L21, FR-X7): a row whose pid is a member's
/// session in `sessions` (the server's report) takes the member's name, character and session,
/// and keeps its process name in `process`. A member whose reported pid is not among the rows
/// (not in the listed top) is added after them with its pid and unknown values. A session that
/// is not a member of this computer's projects marks nothing.
pub fn member_rows(mut rows: Vec<ProcessRow>, sessions: &[SessionProcess], members: &[Member]) -> Vec<ProcessRow> {
    for m in members {
        let Some(sp) = sessions.iter().find(|s| s.session == m.session_id) else { continue };
        if let Some(r) = rows.iter_mut().find(|r| r.pid == Some(sp.pid) && r.session.is_none()) {
            r.process = Some(std::mem::replace(&mut r.name, m.name.clone()));
            r.session = Some(m.session_id.clone());
            r.agent = m.agent.clone();
            r.leader = m.leader;
        } else if !rows.iter().any(|r| r.session.as_deref() == Some(m.session_id.as_str())) {
            rows.push(ProcessRow {
                pid: Some(sp.pid),
                name: m.name.clone(),
                cpu: None,
                mem: None,
                session: Some(m.session_id.clone()),
                agent: m.agent.clone(),
                leader: m.leader,
                power: None,
                process: None,
            });
        }
    }
    rows
}

/// The note under the table when a row opens a member's session (mockup `.mon-note`).
pub const MEMBER_NOTE: &str = "팀원 행을 누르면 그 팀원의 세션으로 이동합니다.";

/// [`MEMBER_NOTE`] when one of the rows is a member's.
pub fn member_note(rows: &[ProcessRow]) -> Option<&'static str> {
    rows.iter().any(|r| r.session.is_some()).then_some(MEMBER_NOTE)
}

/// The line under the title: the online state, and for a computer that is not online the notice
/// and what is not known (the client keeps no last connection time yet).
pub fn offline_notice(r: Reachability) -> Option<&'static str> {
    match r {
        Reachability::Online => None,
        Reachability::Offline => Some("연결이 끊겼습니다"),
        Reachability::Unknown => Some("연결 상태를 알 수 없습니다"),
    }
}

/// Cards per row: 2 wide or medium, 1 on a phone. TODO(GAPS: 창 폭 레이아웃): 4 at 1280 and up.
pub fn card_columns(compact: bool) -> usize {
    if compact {
        1
    } else {
        2
    }
}

/// CPU percent text for a reported value; a missing one is a dash.
pub fn cpu_text(v: Option<f32>) -> String {
    v.map_or_else(|| "-".to_string(), |v| format!("{v:.1}%"))
}

/// Memory text in MB or GB for a reported value; a missing one is a dash.
pub fn mem_text(v: Option<u64>) -> String {
    match v {
        None => "-".to_string(),
        Some(b) if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64),
        Some(b) => format!("{} MB", b >> 20),
    }
}

// ---------------------------------------------------------------------------------------------
// Live feed (FR-X7, FR-L21)
// ---------------------------------------------------------------------------------------------

/// Seconds between two requests while the sheet is open.
pub const POLL_SECS: u64 = 3;
/// Processes asked for (`?top=`).
pub const TOP_PROCESSES: u32 = 30;
/// Samples kept per card graph: three minutes at one request every [`POLL_SECS`].
pub const FEED_CAP: usize = 60;

/// Bytes per second from two cumulative counters `dt_ms` apart. A counter that went down (the
/// interface was reset or the node restarted) gives 0, never a huge wrapped number.
pub fn rate_per_sec(prev: u64, cur: u64, dt_ms: u64) -> u64 {
    if dt_ms == 0 || cur < prev {
        return 0;
    }
    ((cur - prev) as u128 * 1000 / dt_ms as u128) as u64
}

/// Receive and send bytes per second over all interfaces present in both samples. `None` when
/// the samples are not in time order, so there is nothing to difference.
pub fn net_rates(prev: &MetricsSample, cur: &MetricsSample) -> Option<(u64, u64)> {
    if cur.at_ms <= prev.at_ms {
        return None;
    }
    let dt = cur.at_ms - prev.at_ms;
    let (mut rx, mut tx) = (0u64, 0u64);
    for n in &cur.network {
        if let Some(p) = prev.network.iter().find(|p| p.interface == n.interface) {
            rx = rx.saturating_add(rate_per_sec(p.rx_bytes, n.rx_bytes, dt));
            tx = tx.saturating_add(rate_per_sec(p.tx_bytes, n.tx_bytes, dt));
        }
    }
    Some((rx, tx))
}

/// A percent for display: one decimal and `%`; a missing or non-finite one is a dash.
pub fn percent_text(v: Option<f32>) -> String {
    match v {
        Some(v) if v.is_finite() => format!("{v:.1}%"),
        _ => "-".to_string(),
    }
}

/// A byte count with a binary unit (1024), one decimal from KB up.
pub fn bytes_text(b: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if b < 1024 {
        return format!("{b} B");
    }
    let mut v = b as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    format!("{v:.1} {}", UNITS[u])
}

/// A byte rate: [`bytes_text`] and `/s`.
pub fn rate_text(bytes_per_sec: u64) -> String {
    format!("{}/s", bytes_text(bytes_per_sec))
}

/// `part` of `whole` as a percent; 0 when `whole` is 0.
pub fn ratio_percent(part: u64, whole: u64) -> f32 {
    if whole == 0 {
        0.0
    } else {
        (part as f64 * 100.0 / whole as f64).min(100.0) as f32
    }
}

/// Used percent of a disk, from total and available bytes.
pub fn disk_used_percent(total: u64, available: u64) -> f32 {
    ratio_percent(total.saturating_sub(available), total)
}

/// Where the feed is, for the cards' empty text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedStatus {
    /// Nothing asked or answered yet.
    Waiting,
    /// The latest request succeeded.
    Live,
    /// The latest request failed; the last values (if any) are kept.
    Failed,
}

/// The last two samples, a rolling series per card and the last error.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MonitorFeed {
    latest: Option<MetricsSample>,
    prev: Option<MetricsSample>,
    error: Option<String>,
    cpu: Vec<f32>,
    gpu: Vec<f32>,
    memory: Vec<f32>,
    temperature: Vec<f32>,
    net_rx: Vec<f32>,
    net_tx: Vec<f32>,
}

impl MonitorFeed {
    /// Take a sample. One that is not newer than the latest is dropped (a late answer).
    pub fn push(&mut self, sample: MetricsSample) {
        if self.latest.as_ref().is_some_and(|l| sample.at_ms <= l.at_ms) {
            self.error = None;
            return;
        }
        let rates = self.latest.as_ref().and_then(|l| net_rates(l, &sample));
        let cpu = sample.cpu.total_percent.into_iter().collect::<Vec<_>>();
        let gpu = sample
            .gpu
            .devices
            .first()
            .and_then(|d| d.utilization_percent)
            .into_iter()
            .collect::<Vec<_>>();
        let mem = sample.memory.iter().map(|m| ratio_percent(m.used_bytes, m.total_bytes)).collect::<Vec<_>>();
        let temp = hottest(&sample).map(|t| t.celsius).into_iter().collect::<Vec<_>>();
        self.cpu = fold_samples(&self.cpu, &cpu, FEED_CAP);
        self.gpu = fold_samples(&self.gpu, &gpu, FEED_CAP);
        self.memory = fold_samples(&self.memory, &mem, FEED_CAP);
        self.temperature = fold_samples(&self.temperature, &temp, FEED_CAP);
        if let Some((rx, tx)) = rates {
            self.net_rx = fold_samples(&self.net_rx, &[rx as f32], FEED_CAP);
            self.net_tx = fold_samples(&self.net_tx, &[tx as f32], FEED_CAP);
        }
        self.prev = self.latest.take();
        self.latest = Some(sample);
        self.error = None;
    }

    /// Rolling download rate samples in bytes per second, oldest first.
    pub fn net_rx_series(&self) -> &[f32] {
        &self.net_rx
    }

    /// Rolling upload rate samples in bytes per second, oldest first.
    pub fn net_tx_series(&self) -> &[f32] {
        &self.net_tx
    }

    /// A request failed. The last values stay so the sheet can show them dimmed.
    pub fn fail(&mut self, message: impl Into<String>) {
        self.error = Some(message.into());
    }

    pub fn status(&self) -> FeedStatus {
        if self.error.is_some() {
            FeedStatus::Failed
        } else if self.latest.is_some() {
            FeedStatus::Live
        } else {
            FeedStatus::Waiting
        }
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn latest(&self) -> Option<&MetricsSample> {
        self.latest.as_ref()
    }

    /// Network rates between the last two samples; `None` until there are two.
    pub fn rates(&self) -> Option<(u64, u64)> {
        net_rates(self.prev.as_ref()?, self.latest.as_ref()?)
    }
}

impl ComputerMetrics for MonitorFeed {
    fn series(&self, metric: Metric) -> Option<Vec<f32>> {
        let v = match metric {
            Metric::Cpu => &self.cpu,
            Metric::Gpu => &self.gpu,
            Metric::Memory => &self.memory,
            Metric::Temperature => &self.temperature,
            Metric::Network => &self.net_rx,
            _ => return None,
        };
        (!v.is_empty()).then(|| v.clone())
    }

    fn processes(&self) -> Option<Vec<ProcessRow>> {
        self.latest.as_ref().map(process_rows)
    }
}

fn hottest(s: &MetricsSample) -> Option<&crate::core::api::TempMetrics> {
    s.temperatures
        .iter()
        .filter(|t| t.celsius.is_finite())
        .max_by(|a, b| a.celsius.partial_cmp(&b.celsius).unwrap_or(std::cmp::Ordering::Equal))
}

/// The sample's processes as table rows, none linked to a session yet ([`member_rows`] marks
/// the members'). A power value that is not finite is unknown.
pub fn process_rows(s: &MetricsSample) -> Vec<ProcessRow> {
    s.processes
        .iter()
        .map(|p| ProcessRow {
            pid: Some(p.pid),
            name: p.name.clone(),
            cpu: Some(p.cpu_percent),
            mem: Some(p.memory_bytes),
            session: None,
            agent: String::new(),
            leader: false,
            power: p.power_watts.filter(|w| w.is_finite()),
            process: None,
        })
        .collect()
}

/// What one card shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CardView {
    /// The big value; a dash when nothing is known.
    pub headline: String,
    pub lines: Vec<String>,
    /// Bars, 0 to 100 each: the cores for CPU, the recent series for the others.
    pub bars: Vec<f32>,
}

fn memory_lines(m: &MemoryMetrics) -> Vec<String> {
    let mut lines = vec![format!("{} / {}", bytes_text(m.used_bytes), bytes_text(m.total_bytes))];
    if m.swap_total_bytes > 0 {
        lines.push(format!(
            "스왑 {} / {}",
            bytes_text(m.swap_used_bytes),
            bytes_text(m.swap_total_bytes)
        ));
    } else {
        lines.push("스왑 없음".to_string());
    }
    lines
}

/// The values of one card from the feed, or `None` when the feed has no sample (the card then
/// shows [`empty_text`]).
pub fn card_view(metric: Metric, feed: &MonitorFeed) -> Option<CardView> {
    if metric == Metric::Fans {
        return None;
    }
    let s = feed.latest()?;
    Some(match metric {
        Metric::Cpu => CardView {
            headline: percent_text(s.cpu.total_percent),
            lines: vec![format!("코어 {}개", s.cpu.cores.len())],
            bars: s.cpu.cores.clone(),
        },
        Metric::Memory => match &s.memory {
            Some(m) => CardView {
                headline: percent_text(Some(ratio_percent(m.used_bytes, m.total_bytes))),
                lines: memory_lines(m),
                bars: feed.series(Metric::Memory).filter(|b| b.len() >= 2).unwrap_or_default(),
            },
            None => CardView {
                headline: "-".into(),
                lines: vec!["이 컴퓨터가 메모리 값을 알려주지 않습니다".into()],
                bars: vec![],
            },
        },
        Metric::Disk => {
            let headline = match main_disk(s) {
                Some(main) => format!("{} 여유", bytes_text(main.available_bytes)),
                None => "-".into(),
            };
            let mut lines: Vec<String> = s
                .disks
                .iter()
                .take(3)
                .map(|d| {
                    let used = d.total_bytes.saturating_sub(d.available_bytes);
                    let pct = disk_used_percent(d.total_bytes, d.available_bytes);
                    if s.disks.len() == 1 {
                        format!("{} 사용 \u{00B7} {:.0}%", bytes_text(used), pct)
                    } else {
                        format!(
                            "{} {} ({} / {})",
                            d.mount,
                            percent_text(Some(pct)),
                            bytes_text(used),
                            bytes_text(d.total_bytes)
                        )
                    }
                })
                .collect();
            if s.disks.len() > 3 {
                lines.push(format!("외 {}개", s.disks.len() - 3));
            }
            if s.disks.is_empty() {
                lines.push("디스크를 찾지 못했습니다".into());
            }
            CardView { headline, lines, bars: vec![] }
        }
        Metric::Network => match feed.rates() {
            Some((rx, tx)) => CardView {
                headline: format!("\u{2193} {}", rate_text(rx)),
                lines: vec![format!("\u{2191} {}", rate_text(tx))],
                bars: feed.series(Metric::Network).filter(|b| b.len() >= 2).unwrap_or_default(),
            },
            None => CardView {
                headline: "-".into(),
                lines: vec!["속도를 계산하는 중입니다".into()],
                bars: vec![],
            },
        },
        Metric::Temperature => match hottest(s) {
            Some(t) => CardView {
                headline: format!("{:.1} \u{00B0}C", t.celsius),
                lines: s
                    .temperatures
                    .iter()
                    .take(3)
                    .map(|t| format!("{} {:.1} \u{00B0}C", t.label, t.celsius))
                    .collect(),
                bars: vec![],
            },
            None => CardView {
                headline: "-".into(),
                lines: vec!["이 컴퓨터가 온도를 알려주지 않습니다".into()],
                bars: vec![],
            },
        },
        Metric::Gpu => {
            if s.gpu.devices.is_empty() {
                CardView {
                    headline: "-".into(),
                    lines: vec![s
                        .gpu
                        .reason
                        .clone()
                        .filter(|r| !r.is_empty())
                        .unwrap_or_else(|| "GPU 값을 읽지 못했습니다".into())],
                    bars: vec![],
                }
            } else {
                let d = &s.gpu.devices[0];
                let mut lines = vec![d.name.clone()];
                if let (Some(u), Some(t)) = (d.memory_used_bytes, d.memory_total_bytes) {
                    lines.push(format!("{} / {}", bytes_text(u), bytes_text(t)));
                }
                CardView {
                    headline: percent_text(d.utilization_percent),
                    lines,
                    bars: feed.series(Metric::Gpu).filter(|b| b.len() >= 2).unwrap_or_default(),
                }
            }
        }
        Metric::Fans => return None,
    })
}

/// What a card says when [`card_view`] has nothing: the computer is offline, the first answer
/// is pending, or the request failed.
pub fn empty_text(_metric: Metric, online: bool, status: FeedStatus) -> &'static str {
    if !online {
        "연결이 끊겨 값을 읽을 수 없습니다"
    } else if status == FeedStatus::Failed {
        "지표를 읽지 못했습니다"
    } else {
        "불러오는 중입니다"
    }
}

/// The status card's line: the process count, or the reason there is none.
pub fn status_line(feed: &MonitorFeed, online: bool) -> String {
    match (feed.latest(), online) {
        (Some(s), true) => format!("프로세스 {}개 실행 중입니다", s.process_count),
        (_, false) => "연결이 끊겨 값을 읽을 수 없습니다".to_string(),
        (None, true) if feed.status() == FeedStatus::Failed => "지표를 읽지 못했습니다".to_string(),
        (None, true) => "불러오는 중입니다".to_string(),
    }
}

/// The note under the process table.
pub fn process_footer(feed: &MonitorFeed) -> String {
    match feed.latest() {
        Some(s) if !s.processes.is_empty() => format!(
            "CPU 사용량이 높은 상위 {}개 프로세스를 표시합니다. 전체는 {}개입니다.",
            s.processes.len(),
            s.process_count
        ),
        _ => "프로세스 목록은 팀원의 세션만 표시합니다.".to_string(),
    }
}

/// Bar height as a share of the card: 0 to 100 clamped; non-finite is 0. A series without a
/// natural 0 to 100 range (network) is scaled by its own maximum.
pub fn bar_fraction(v: f32, max: f32) -> f32 {
    if !v.is_finite() || max <= 0.0 {
        0.0
    } else {
        (v / max).clamp(0.0, 1.0)
    }
}

/// The fill of a card's meter, 0 to 1, for the cards that show one value against a track:
/// memory and disk by their percent, temperature on a 0 to 100 degree scale. `None` for the others.
pub fn meter_fraction(metric: Metric, feed: &MonitorFeed) -> Option<f32> {
    let s = feed.latest()?;
    let pct = match metric {
        Metric::Memory => s.memory.as_ref().map(|m| ratio_percent(m.used_bytes, m.total_bytes))?,
        Metric::Disk => s
            .disks
            .iter()
            .map(|d| disk_used_percent(d.total_bytes, d.available_bytes))
            .fold(None, |a: Option<f32>, v| Some(a.map_or(v, |a| a.max(v))))?,
        Metric::Temperature => hottest(s)?.celsius,
        _ => return None,
    };
    Some(bar_fraction(pct, 100.0))
}

/// The scale of a card's bars: 100 for percents, the series maximum for the network card.
/// A card's big value split as the mockup draws it (`.mon-big`, review M1): the number at
/// 40/600 and the unit beside it at 15/500 `muted`. A percent or a temperature is a whole number
/// ("23%", "62 °C"), a rate keeps its one decimal ("2.3", "MB/s 받기", the mockup's received
/// rate); a dash stays a dash with no unit.
pub fn hero_parts(headline: &str) -> (String, String) {
    let (text, received) = match headline.strip_prefix("\u{2193} ") {
        Some(rest) => (rest.trim(), true),
        None => (headline.trim(), false),
    };
    let split = text
        .char_indices()
        .find(|(_, c)| !(c.is_ascii_digit() || *c == '.' || *c == ',' || *c == '-'))
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    let (number, unit) = (text[..split].trim(), text[split..].trim());
    if number.is_empty() {
        return (text.to_string(), String::new());
    }
    let whole = matches!(unit, "%" | "\u{00B0}C");
    let number = match number.replace(',', "").parse::<f32>() {
        Ok(v) if whole && v.is_finite() => format!("{}", v.round() as i64),
        _ => number.to_string(),
    };
    let unit = if received && !unit.is_empty() { format!("{unit} 받기") } else { unit.to_string() };
    (number, unit)
}

/// Split a card headline into `(number, unit, sub)` so a trailing qualifier like `"여유"` or
/// `"받기"` renders in the smaller muted style beside the unit. Whole-number free storage drops
/// a redundant `.0` (e.g. `"210.0 GB 여유"` becomes `("210", "GB", "여유")`).
pub fn hero_triple(headline: &str) -> (String, String, String) {
    let (mut number, unit_and_sub) = hero_parts(headline);
    let (unit, sub) = if let Some(u) = unit_and_sub.strip_suffix(" 여유") {
        (u.to_string(), "여유".to_string())
    } else if let Some(u) = unit_and_sub.strip_suffix(" 받기") {
        (u.to_string(), "받기".to_string())
    } else {
        (unit_and_sub, String::new())
    };
    if sub == "여유"
        && let Some(whole) = number.strip_suffix(".0")
    {
        number = whole.to_string();
    }
    (number, unit, sub)
}

/// Replace ASCII spaces before byte and temperature units with a non-breaking space so multi-line
/// labels never orphan `"GB"` or `"TB"` on a line by itself.
pub fn no_unit_wrap(text: &str) -> String {
    text.replace(" TB", "\u{00A0}TB")
        .replace(" GB", "\u{00A0}GB")
        .replace(" MB", "\u{00A0}MB")
        .replace(" KB", "\u{00A0}KB")
        .replace(" B", "\u{00A0}B")
        .replace(" \u{00B0}C", "\u{00A0}\u{00B0}C")
}

/// Number of historical samples seeded into the monitor feed in demo mode so the SVG graphs
/// render full curves on the first frame.
pub const DEMO_SEED_SAMPLES: usize = 20;

/// Enrich a demo metrics sample with varied memory, GPU, and monotonically increasing network
/// wave counters so the monitor's SVG graphs render visible curves instead of flat lines.
pub fn demo_varied_sample(mut base: MetricsSample) -> MetricsSample {
    let t = (base.at_ms / 1000) as f64;
    if let Some(m) = base.memory.as_mut()
        && m.total_bytes > 0
    {
        let frac = (0.58 + 0.11 * (t / 7.0).sin() + 0.05 * (t / 3.1 + 1.3).cos()).clamp(0.25, 0.88);
        m.used_bytes = ((m.total_bytes as f64) * frac) as u64;
    }
    if base.gpu.devices.is_empty() {
        let util = (34.0 + 18.0 * (t / 6.0 + 0.7).sin() + 8.0 * (t / 2.7).cos()).clamp(4.0, 92.0) as f32;
        base.gpu = crate::core::api::GpuReport {
            devices: vec![crate::core::api::GpuMetrics {
                name: base.chip.clone().unwrap_or_else(|| "내장 GPU".to_string()),
                utilization_percent: Some(util),
                memory_total_bytes: None,
                memory_used_bytes: None,
            }],
            reason: None,
        };
    }
    for (idx, net) in base.network.iter_mut().enumerate() {
        let phase = idx as f64 * 0.9;
        // Derivatives stay strictly positive:
        // d(rx)/dt >= 2_400_000 - 1_125_000 - 521_739 > 750_000 B/s
        // d(tx)/dt >= 520_000 - 200_000 - 120_000 = 200_000 B/s
        let rx = t * 2_400_000.0
            + 4_500_000.0 * (1.0 + (t / 4.0 + phase).sin())
            + 1_200_000.0 * (1.0 + (t / 2.3 + 0.8 + phase).cos());
        let tx = t * 520_000.0
            + 900_000.0 * (1.0 + (t / 4.5 + 1.2 + phase).sin())
            + 300_000.0 * (1.0 + (t / 2.5 + 2.1 + phase).cos());
        net.rx_bytes = rx.max(0.0) as u64;
        net.tx_bytes = tx.max(0.0) as u64;
    }
    base
}

/// Seed `DEMO_SEED_SAMPLES` varied history samples ending one poll interval before `now_ms`.
pub fn seed_demo_feed(feed: &mut MonitorFeed, now_ms: u64, sample_at: impl Fn(u64) -> MetricsSample) {
    let step_ms = POLL_SECS * 1000;
    for step in (1..=DEMO_SEED_SAMPLES as u64).rev() {
        let at = now_ms.saturating_sub(step * step_ms);
        feed.push(demo_varied_sample(sample_at(at)));
    }
}

/// The CPU card's core bars (`.mon-cores`): 44 high, 3 apart, green with 2 dp top corners at
/// 85 percent (review M2; they were blue square bars 32 high).
pub const CORE_BARS_H: f32 = 44.0;
pub const CORE_BARS_GAP: f32 = 3.0;
pub const CORE_BAR_RADIUS: f32 = 2.0;
pub const CORE_BAR_ALPHA: f32 = 0.85;

pub fn bar_max(metric: Metric, bars: &[f32]) -> f32 {
    if metric == Metric::Network {
        bars.iter().copied().filter(|v| v.is_finite()).fold(1.0, f32::max)
    } else {
        100.0
    }
}

// ---------------------------------------------------------------------------------------------
// Status score and fan mode (FR-L21, #389; mockup monitor.js `score`, `scoreWord`, fan card)
// ---------------------------------------------------------------------------------------------

/// The main disk: the `/` mount, else the largest one. `None` without disks.
pub fn main_disk(s: &MetricsSample) -> Option<&crate::core::api::DiskMetrics> {
    s.disks
        .iter()
        .find(|d| d.mount == "/")
        .or_else(|| s.disks.iter().filter(|d| d.total_bytes > 0).max_by_key(|d| d.total_bytes))
}

/// The health score, 0 to 100, from one sample with the mockup's formula: 100, minus 0.25 per
/// CPU percent, minus 0.6 per memory percent above 60, minus 0.8 per degree above 70 on the
/// hottest sensor, minus 12 when the main disk has less than 15 percent free. A value the node
/// did not report takes nothing off; without a CPU total there is no score.
pub fn health_score(s: &MetricsSample) -> Option<u8> {
    let cpu = s.cpu.total_percent.filter(|v| v.is_finite())?;
    let mem = s.memory.as_ref().filter(|m| m.total_bytes > 0).map(|m| ratio_percent(m.used_bytes, m.total_bytes));
    let temp = hottest(s).map(|t| t.celsius);
    let low_disk = main_disk(s)
        .filter(|d| d.total_bytes > 0)
        .is_some_and(|d| (d.available_bytes as f64 / d.total_bytes as f64) < 0.15);
    let mut v = 100.0 - cpu.clamp(0.0, 100.0) * 0.25;
    if let Some(m) = mem {
        v -= (m - 60.0).max(0.0) * 0.6;
    }
    if let Some(t) = temp {
        v -= (t - 70.0).max(0.0) * 0.8;
    }
    if low_disk {
        v -= 12.0;
    }
    Some(v.clamp(0.0, 100.0).round() as u8)
}

/// The word beside the score (mockup `scoreWord`).
pub fn score_word(n: u8) -> &'static str {
    match n {
        85.. => "아주 좋습니다",
        70..=84 => "좋습니다",
        50..=69 => "바쁩니다",
        _ => "점검이 필요합니다",
    }
}

/// The ring's tone: green from 70, orange from 50, red below.
pub fn score_tone(n: u8) -> crate::app::ui::components::PillTone {
    use crate::app::ui::components::PillTone;
    match n {
        70.. => PillTone::Green,
        50..=69 => PillTone::Orange,
        _ => PillTone::Red,
    }
}

/// The line under the score: whether the main disk has room, and how much is free.
pub fn storage_line(s: &MetricsSample) -> Option<String> {
    let d = main_disk(s).filter(|d| d.total_bytes > 0)?;
    let low = (d.available_bytes as f64 / d.total_bytes as f64) < 0.15;
    let word = if low { "저장 공간이 부족합니다" } else { "저장 공간이 넉넉합니다" };
    Some(format!("{word} \u{00B7} 여유 {}", bytes_text(d.available_bytes)))
}

/// The badge shown in the top-right corner of a metric card header (`.mon-badge`, FR-L21, #389):
/// - CPU / GPU: the sensor's rounded degree Celsius when a matching temperature is reported;
/// - Memory: memory usage pressure percentage (`압력 N%`) with green/orange/red tone;
/// - Temperature: `정상입니다` (< 70 °C), `따뜻합니다` (< 85 °C), or `높습니다` (>= 85 °C);
/// - Disk: total capacity of the largest disk (`2 TB`, etc.);
/// - Network: the primary interface name (`en0`, `eth0`, etc.).
pub fn metric_badge(metric: Metric, s: &MetricsSample) -> Option<(String, crate::app::ui::components::PillTone)> {
    use crate::app::ui::components::PillTone;
    match metric {
        Metric::Cpu => {
            let t = s
                .temperatures
                .iter()
                .find(|t| t.celsius.is_finite() && t.label.to_ascii_lowercase().contains("cpu"))
                .or_else(|| hottest(s))?;
            let tone = if t.celsius >= 85.0 {
                PillTone::Red
            } else if t.celsius >= 70.0 {
                PillTone::Orange
            } else {
                PillTone::Green
            };
            Some((format!("{:.0}\u{00B0}C", t.celsius), tone))
        }
        Metric::Gpu => {
            let t = s
                .temperatures
                .iter()
                .find(|t| t.celsius.is_finite() && t.label.to_ascii_lowercase().contains("gpu"))?;
            let tone = if t.celsius >= 85.0 {
                PillTone::Red
            } else if t.celsius >= 70.0 {
                PillTone::Orange
            } else {
                PillTone::Green
            };
            Some((format!("{:.0}\u{00B0}C", t.celsius), tone))
        }
        Metric::Memory => {
            let m = s.memory.as_ref().filter(|m| m.total_bytes > 0)?;
            let pct = ratio_percent(m.used_bytes, m.total_bytes);
            let tone = if pct >= 85.0 {
                PillTone::Red
            } else if pct >= 70.0 {
                PillTone::Orange
            } else {
                PillTone::Green
            };
            Some((format!("압력 {:.0}%", pct), tone))
        }
        Metric::Temperature => {
            let t = hottest(s)?;
            let (word, tone) = if t.celsius >= 85.0 {
                ("높습니다", PillTone::Red)
            } else if t.celsius >= 70.0 {
                ("따뜻합니다", PillTone::Orange)
            } else {
                ("정상입니다", PillTone::Green)
            };
            Some((word.to_string(), tone))
        }
        Metric::Disk => {
            let total = s.disks.iter().map(|d| d.total_bytes).max().filter(|&b| b > 0)?;
            Some((bytes_text(total), PillTone::Blue))
        }
        Metric::Network => {
            let iface = s.network.iter().find(|n| !n.interface.is_empty())?;
            Some((iface.interface.clone(), PillTone::Blue))
        }
        Metric::Fans => {
            let cpu = s.cpu.total_percent.filter(|v| v.is_finite())?;
            let tone = if cpu > 60.0 { PillTone::Orange } else { PillTone::Grey };
            Some((format!("부하 {:.0}%", cpu), tone))
        }
    }
}

/// The badge shown in the status card header: total RAM (e.g. `64.0 GB`), when reported.
pub fn ram_badge(s: &MetricsSample) -> Option<String> {
    s.memory.as_ref().filter(|m| m.total_bytes > 0).map(|m| bytes_text(m.total_bytes))
}

fn non_empty(v: &Option<String>) -> Option<&str> {
    v.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

/// The chip badge: the processor name the node reports (#389).
pub fn chip_badge(s: &MetricsSample) -> Option<String> {
    non_empty(&s.chip).map(str::to_string)
}

/// The OS as the node reports it, name and version (`macOS 15.2`); either alone when the other
/// is missing (#389).
pub fn os_text(s: &MetricsSample) -> Option<String> {
    match (non_empty(&s.os_name), non_empty(&s.os_version)) {
        (Some(n), Some(v)) => Some(format!("{n} {v}")),
        (Some(one), None) | (None, Some(one)) => Some(one.to_string()),
        (None, None) => None,
    }
}

/// The status card's header badges in the mockup's order (chip, RAM, OS), each only when
/// reported.
pub fn status_badges(s: &MetricsSample) -> Vec<String> {
    [chip_badge(s), ram_badge(s), os_text(s)].into_iter().flatten().collect()
}

/// The OS text beside the sheet title (`.mon-os`), not shown at 560 and below
/// (`.mon-os{display:none}`).
pub fn title_os(feed: &MonitorFeed, width_dp: f32) -> Option<String> {
    if width_dp <= 560.0 {
        return None;
    }
    feed.latest().and_then(os_text)
}

/// A process's power: watts with one decimal (mockup `f1`), a dash when not reported.
pub fn power_text(v: Option<f32>) -> String {
    match v.filter(|w| w.is_finite()) {
        Some(w) => format!("{w:.1}"),
        None => "-".to_string(),
    }
}

/// What the fan card shows (FR-X7c): the fastest fan's RPM and the other fans as lines, or the
/// reason the node reads none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FanView {
    Fans { fastest_rpm: u32, fastest_label: String, others: Vec<String> },
    /// The node reads no fan on this computer.
    None,
}

/// Why the fan card is empty: the node reads no fan on this OS (macOS, Windows) or found none.
pub const FANS_NONE: &str = "이 컴퓨터는 팬 속도를 알려주지 않습니다";

/// The fan card's view of one sample: fastest fan first, then the others in the node's order.
pub fn fan_view(s: &crate::core::api::MetricsSample) -> FanView {
    let Some(i) = s.fans.iter().enumerate().max_by_key(|(i, f)| (f.rpm, std::cmp::Reverse(*i))).map(|(i, _)| i) else {
        return FanView::None;
    };
    let fastest = &s.fans[i];
    let others = s
        .fans
        .iter()
        .enumerate()
        .filter(|(j, _)| *j != i)
        .map(|(_, f)| format!("{} \u{00B7} {} RPM", f.label, f.rpm))
        .collect();
    FanView::Fans { fastest_rpm: fastest.rpm, fastest_label: fastest.label.clone(), others }
}

/// Height of the card sparkline and area graphs in dp.
pub const GRAPH_HEIGHT: f32 = 44.0;

/// One sensor reading shown in the temperature card, with its severity tone.
#[derive(Debug, Clone, PartialEq)]
pub struct TempReading {
    pub label: String,
    pub celsius: f32,
    pub tone: crate::app::ui::components::PillTone,
}

fn temp_tone(celsius: f32) -> crate::app::ui::components::PillTone {
    use crate::app::ui::components::PillTone;
    if celsius >= 85.0 {
        PillTone::Red
    } else if celsius >= 70.0 {
        PillTone::Orange
    } else {
        PillTone::Green
    }
}

/// Up to two sensor readings for the temperature card: CPU and GPU side by side when reported,
/// otherwise the hottest reported sensors. Never invents a sensor that was not reported.
pub fn temperature_readings(s: &MetricsSample) -> Vec<TempReading> {
    let finite: Vec<(usize, &crate::core::api::TempMetrics)> = s
        .temperatures
        .iter()
        .enumerate()
        .filter(|(_, t)| t.celsius.is_finite())
        .collect();
    if finite.is_empty() {
        return Vec::new();
    }
    let hottest_matching = |needle: &str| {
        finite
            .iter()
            .filter(|(_, t)| t.label.to_ascii_lowercase().contains(needle))
            .max_by(|a, b| a.1.celsius.partial_cmp(&b.1.celsius).unwrap_or(std::cmp::Ordering::Equal))
            .copied()
    };
    let mut picked: Vec<(usize, String, f32)> = Vec::new();
    if let Some((idx, t)) = hottest_matching("cpu") {
        picked.push((idx, "CPU".to_string(), t.celsius));
    }
    if let Some((idx, t)) = hottest_matching("gpu")
        && !picked.iter().any(|(i, _, _)| *i == idx)
    {
        picked.push((idx, "GPU".to_string(), t.celsius));
    }
    if picked.len() < 2 {
        let mut rest: Vec<(usize, &crate::core::api::TempMetrics)> = finite
            .into_iter()
            .filter(|(idx, _)| !picked.iter().any(|(i, _, _)| i == idx))
            .collect();
        rest.sort_by(|a, b| b.1.celsius.partial_cmp(&a.1.celsius).unwrap_or(std::cmp::Ordering::Equal));
        for (idx, t) in rest.into_iter().take(2 - picked.len()) {
            let label = t.label.trim();
            let name = if label.is_empty() { "센서".to_string() } else { label.to_string() };
            picked.push((idx, name, t.celsius));
        }
    }
    picked
        .into_iter()
        .map(|(_, label, celsius)| TempReading { label, celsius, tone: temp_tone(celsius) })
        .collect()
}

fn rgb_hex(argb: u32) -> String {
    format!("#{:06x}", argb & 0x00ff_ffff)
}

/// An SVG sparkline (line only, or line with a 16 percent area fill) over a 200 x 44 viewBox.
/// Returns an empty string when `values` is empty.
pub fn sparkline_svg(values: &[f32], max: f32, stroke_argb: u32, area: bool) -> String {
    if values.is_empty() {
        return String::new();
    }
    let w = 200.0_f32;
    let h = GRAPH_HEIGHT;
    let scale = if max.is_finite() && max > 0.0 { max } else { 100.0 };
    let y_of = |v: f32| {
        let frac = bar_fraction(v, scale);
        h - 3.0 - frac * (h - 6.0)
    };
    let pts = if values.len() == 1 {
        let y = y_of(values[0]);
        format!("0.0,{y:.1} {w:.1},{y:.1}")
    } else {
        let n = (values.len() - 1) as f32;
        values
            .iter()
            .enumerate()
            .map(|(i, &v)| format!("{:.1},{:.1}", i as f32 * w / n, y_of(v)))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let color = rgb_hex(stroke_argb);
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100%\" height=\"100%\" viewBox=\"0 0 200 {h:.0}\" preserveAspectRatio=\"none\">"
    );
    if area {
        svg.push_str(&format!(
            "<polygon fill=\"{color}\" fill-opacity=\"0.16\" points=\"0,{h:.0} {pts} {w:.0},{h:.0}\"/>"
        ));
    }
    svg.push_str(&format!(
        "<polyline fill=\"none\" stroke=\"{color}\" stroke-width=\"1.5\" stroke-linejoin=\"round\" points=\"{pts}\"/>"
    ));
    svg.push_str("</svg>");
    svg
}

/// A dual-area SVG graph for the network card: upload rises above the center line (`y=22`) in
/// `up_argb` and download drops below it in `down_argb`, over a 200 x 44 viewBox.
pub fn net_graph_svg(up: &[f32], down: &[f32], up_argb: u32, down_argb: u32, mid_argb: u32) -> String {
    let len = up.len().min(down.len());
    if len == 0 {
        return String::new();
    }
    let w = 200.0_f32;
    let mid = GRAPH_HEIGHT / 2.0;
    let span = mid - 3.0;
    let max_up = up[..len].iter().copied().filter(|v| v.is_finite()).fold(1.0_f32, f32::max);
    let max_down = down[..len].iter().copied().filter(|v| v.is_finite()).fold(1.0_f32, f32::max);
    let series_pts = |arr: &[f32], max_v: f32, dir: f32| -> String {
        if arr.len() == 1 {
            let y = mid + dir * bar_fraction(arr[0], max_v) * span;
            format!("0.0,{y:.1} {w:.1},{y:.1}")
        } else {
            let n = (arr.len() - 1) as f32;
            arr.iter()
                .enumerate()
                .map(|(i, &v)| {
                    let y = mid + dir * bar_fraction(v, max_v) * span;
                    format!("{:.1},{:.1}", i as f32 * w / n, y)
                })
                .collect::<Vec<_>>()
                .join(" ")
        }
    };
    let u = series_pts(&up[..len], max_up, -1.0);
    let d = series_pts(&down[..len], max_down, 1.0);
    let up_c = rgb_hex(up_argb);
    let down_c = rgb_hex(down_argb);
    let mid_c = rgb_hex(mid_argb);
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"100%\" height=\"100%\" viewBox=\"0 0 200 {h:.0}\" preserveAspectRatio=\"none\">\
<line x1=\"0\" y1=\"{mid:.0}\" x2=\"200\" y2=\"{mid:.0}\" stroke=\"{mid_c}\" stroke-width=\"1\"/>\
<polygon fill=\"{up_c}\" fill-opacity=\"0.16\" points=\"0,{mid:.0} {u} 200,{mid:.0}\"/>\
<polyline fill=\"none\" stroke=\"{up_c}\" stroke-width=\"1.5\" stroke-linejoin=\"round\" points=\"{u}\"/>\
<polygon fill=\"{down_c}\" fill-opacity=\"0.16\" points=\"0,{mid:.0} {d} 200,{mid:.0}\"/>\
<polyline fill=\"none\" stroke=\"{down_c}\" stroke-width=\"1.5\" stroke-linejoin=\"round\" points=\"{d}\"/>\
</svg>",
        h = GRAPH_HEIGHT
    )
}

/// Column widths and in-cell CPU bar geometry for the process table at a given window width.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TableLayout {
    pub pid_w: f32,
    pub cpu_w: f32,
    pub pwr_w: f32,
    pub mem_w: f32,
    pub cpu_bar_w: Option<f32>,
    pub cpu_bar_h: f32,
}

/// Responsive column widths for the process table: desktop/tablet keeps the 64 x 6 in-cell CPU
/// bar; phones at 560 dp and below use compact widths without the bar so the name column stays
/// readable on a 390 dp screen.
pub fn table_layout(width_dp: f32) -> TableLayout {
    if width_dp <= 560.0 {
        TableLayout {
            pid_w: 44.0,
            cpu_w: 52.0,
            pwr_w: 40.0,
            mem_w: 60.0,
            cpu_bar_w: None,
            cpu_bar_h: 6.0,
        }
    } else {
        TableLayout {
            pid_w: 72.0,
            cpu_w: 124.0,
            pwr_w: 72.0,
            mem_w: 96.0,
            cpu_bar_w: Some(64.0),
            cpu_bar_h: 6.0,
        }
    }
}

/// Scale ceiling for in-cell CPU bars: the highest reported process CPU, at least 1.0.
pub fn max_process_cpu(rows: &[ProcessRow]) -> f32 {
    rows.iter()
        .filter_map(|r| r.cpu)
        .filter(|v| v.is_finite())
        .fold(1.0_f32, f32::max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::LauncherStatus;

    #[test]
    fn fr_l21_metric_badges_and_gpu_series_follow_the_sample() {
        use crate::app::ui::components::PillTone;
        use crate::core::api::{DiskMetrics, GpuMetrics, GpuReport, NetMetrics, TempMetrics};
        let mut s1 = MetricsSample {
            at_ms: 1000,
            memory: Some(MemoryMetrics {
                total_bytes: 64 * (1u64 << 30),
                used_bytes: 32 * (1u64 << 30),
                swap_total_bytes: 0,
                swap_used_bytes: 0,
            }),
            disks: vec![DiskMetrics {
                name: "disk0".into(),
                mount: "/".into(),
                total_bytes: 2 * (1u64 << 40),
                available_bytes: 1u64 << 40,
            }],
            network: vec![NetMetrics { interface: "en0".into(), rx_bytes: 0, tx_bytes: 0 }],
            temperatures: vec![
                TempMetrics { label: "CPU die".into(), celsius: 56.0 },
                TempMetrics { label: "GPU die".into(), celsius: 74.0 },
            ],
            gpu: GpuReport {
                devices: vec![GpuMetrics {
                    name: "Apple M4".into(),
                    utilization_percent: Some(12.0),
                    memory_total_bytes: None,
                    memory_used_bytes: None,
                }],
                reason: None,
            },
            ..MetricsSample::default()
        };
        assert_eq!(metric_badge(Metric::Cpu, &s1), Some(("56\u{00B0}C".into(), PillTone::Green)));
        assert_eq!(metric_badge(Metric::Gpu, &s1), Some(("74\u{00B0}C".into(), PillTone::Orange)));
        assert_eq!(metric_badge(Metric::Memory, &s1), Some(("압력 50%".into(), PillTone::Green)));
        assert_eq!(metric_badge(Metric::Temperature, &s1), Some(("따뜻합니다".into(), PillTone::Orange)));
        assert_eq!(metric_badge(Metric::Disk, &s1), Some(("2.0 TB".into(), PillTone::Blue)));
        assert_eq!(metric_badge(Metric::Network, &s1), Some(("en0".into(), PillTone::Blue)));
        assert_eq!(metric_badge(Metric::Fans, &s1), None);

        let mut feed = MonitorFeed::default();
        feed.push(s1.clone());
        assert!(card_view(Metric::Gpu, &feed).unwrap().bars.is_empty());
        s1.at_ms = 4000;
        s1.gpu.devices[0].utilization_percent = Some(28.0);
        feed.push(s1);
        assert_eq!(card_view(Metric::Gpu, &feed).unwrap().bars, vec![12.0, 28.0]);
    }

    #[test]
    fn fr_l21_hero_number_and_unit_are_split_like_the_mockup() {
        assert_eq!(hero_parts("23.1%"), ("23".to_string(), "%".to_string()));
        assert_eq!(hero_parts("66.5%"), ("67".to_string(), "%".to_string()));
        assert_eq!(hero_parts("61.8 \u{00B0}C"), ("62".to_string(), "\u{00B0}C".to_string()));
        assert_eq!(hero_parts("\u{2193} 2.3 MB/s"), ("2.3".to_string(), "MB/s 받기".to_string()));
        assert_eq!(hero_parts("-"), ("-".to_string(), String::new()));
        assert_eq!(hero_parts("1,092 RPM"), ("1,092".to_string(), "RPM".to_string()));
        assert_eq!(hero_parts(&percent_text(Some(26.0))), ("26".to_string(), "%".to_string()));
        assert_eq!((CORE_BARS_H, CORE_BARS_GAP, CORE_BAR_RADIUS, CORE_BAR_ALPHA), (44.0, 3.0, 2.0, 0.85));
    }

    fn row(name: &str, pid: Option<u32>, cpu: Option<f32>, mem: Option<u64>) -> ProcessRow {
        ProcessRow {
            pid,
            name: name.into(),
            cpu,
            mem,
            session: None,
            agent: "claude-code".into(),
            leader: false,
            power: None,
            process: None,
        }
    }

    fn member(id: &str, leader: bool) -> Member {
        Member {
            session_id: id.into(),
            name: format!("m-{id}"),
            task: String::new(),
            agent: "claude-code".into(),
            status: LauncherStatus::Running,
            leader,
            updated_at: 0,
        }
    }

    fn names(rows: &[ProcessRow]) -> Vec<&str> {
        rows.iter().map(|r| r.name.as_str()).collect()
    }

    #[test]
    fn fold_appends_and_keeps_the_newest() {
        assert_eq!(fold_samples(&[1.0, 2.0], &[3.0], 5), vec![1.0, 2.0, 3.0]);
        assert_eq!(
            fold_samples(&[1.0, 2.0, 3.0], &[4.0, 5.0], 3),
            vec![3.0, 4.0, 5.0]
        );
        assert_eq!(fold_samples(&[], &[1.0, 2.0, 3.0], 2), vec![2.0, 3.0]);
    }

    #[test]
    fn fold_drops_non_finite_and_handles_zero_cap() {
        assert_eq!(
            fold_samples(&[1.0], &[f32::NAN, f32::INFINITY, 2.0], 5),
            vec![1.0, 2.0]
        );
        assert!(fold_samples(&[1.0], &[2.0], 0).is_empty());
    }

    #[test]
    fn no_metrics_reports_nothing() {
        for m in Metric::ALL {
            assert!(NoMetrics.series(m).is_none());
        }
        assert!(NoMetrics.processes().is_none());
    }

    #[test]
    fn toggle_flips_the_same_key_and_resets_a_new_one() {
        let s = SortState::default();
        assert_eq!((s.key, s.descending), (SortKey::Cpu, true));
        let s = toggle_sort(s, SortKey::Cpu);
        assert!(!s.descending);
        let s = toggle_sort(s, SortKey::Name);
        assert_eq!((s.key, s.descending), (SortKey::Name, false));
        let s = toggle_sort(s, SortKey::Memory);
        assert_eq!((s.key, s.descending), (SortKey::Memory, true));
    }

    #[test]
    fn sort_by_cpu_descending_puts_unknown_last() {
        let mut rows = vec![
            row("a", Some(1), None, None),
            row("b", Some(2), Some(5.0), None),
            row("c", Some(3), Some(50.0), None),
        ];
        sort_rows(
            &mut rows,
            SortState {
                key: SortKey::Cpu,
                descending: true,
            },
        );
        assert_eq!(names(&rows), ["c", "b", "a"]);
        sort_rows(
            &mut rows,
            SortState {
                key: SortKey::Cpu,
                descending: false,
            },
        );
        assert_eq!(names(&rows), ["b", "c", "a"]);
    }

    #[test]
    fn sort_keeps_its_state_across_updates() {
        let state = toggle_sort(SortState::default(), SortKey::Name);
        let mut first = vec![row("b", None, None, None), row("a", None, None, None)];
        sort_rows(&mut first, state);
        let mut second = vec![
            row("c", None, None, None),
            row("a", None, None, None),
            row("b", None, None, None),
        ];
        sort_rows(&mut second, state);
        assert_eq!(names(&first), ["a", "b"]);
        assert_eq!(names(&second), ["a", "b", "c"]);
    }

    #[test]
    fn equal_values_break_ties_by_name_then_pid() {
        let mut rows = vec![
            row("x", Some(9), Some(1.0), Some(5)),
            row("x", Some(3), Some(1.0), Some(5)),
            row("a", Some(7), Some(1.0), Some(5)),
        ];
        sort_rows(
            &mut rows,
            SortState {
                key: SortKey::Memory,
                descending: true,
            },
        );
        assert_eq!(
            rows.iter().map(|r| r.pid).collect::<Vec<_>>(),
            [Some(7), Some(3), Some(9)]
        );
    }

    #[test]
    fn members_of_assigned_projects_appear_once() {
        let mk = |id: &str, ms: Vec<Member>| ProjectBox {
            id: id.into(),
            name: id.into(),
            members: ms,
            running: 0,
            waiting: 0,
            computers: vec![],
            top: None,
            repo: None,
            branch: None,
        };
        let boxes = vec![
            mk("p1", vec![member("s1", true), member("s2", false)]),
            mk("p2", vec![member("s2", false), member("s3", false)]),
            mk("p3", vec![member("s4", false)]),
        ];
        let got = computer_members(&["p1".into(), "p2".into()], &boxes);
        let ids: Vec<&str> = got.iter().map(|m| m.session_id.as_str()).collect();
        assert_eq!(ids, ["s1", "s2", "s3"]);
        assert!(computer_members(&[], &boxes).is_empty());
    }

    #[test]
    fn agent_rows_carry_session_agent_and_leader() {
        let rows = agent_rows(&[member("s1", true), member("s2", false)]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].session.as_deref(), Some("s1"));
        assert!(rows[0].leader && !rows[1].leader);
        assert_eq!(rows[0].name, "m-s1");
        assert_eq!(rows[0].pid, None);
        assert_eq!(rows[0].cpu, None);
    }

    // NFR-L4: notices in 합니다체.
    #[test]
    fn offline_notice_only_when_not_online() {
        assert_eq!(offline_notice(Reachability::Online), None);
        assert_eq!(
            offline_notice(Reachability::Offline),
            Some("연결이 끊겼습니다")
        );
        assert_eq!(
            offline_notice(Reachability::Unknown),
            Some("연결 상태를 알 수 없습니다")
        );
    }

    #[test]
    fn value_text_uses_a_dash_for_unknown() {
        assert_eq!(cpu_text(None), "-");
        assert_eq!(cpu_text(Some(12.34)), "12.3%");
        assert_eq!(mem_text(None), "-");
        assert_eq!(mem_text(Some(512 << 20)), "512 MB");
        assert_eq!(mem_text(Some(3 << 30)), "3.0 GB");
    }

    #[test]
    fn card_columns_by_width() {
        assert_eq!(card_columns(false), 2);
        assert_eq!(card_columns(true), 1);
    }

    // ---- FR-X7 / FR-L21 live feed ----

    use crate::core::api::{CpuMetrics, DiskMetrics, GpuReport, NetMetrics, ProcessMetrics, TempMetrics};

    fn sample(at_ms: u64, rx: u64, tx: u64) -> MetricsSample {
        MetricsSample {
            at_ms,
            cpu: CpuMetrics { total_percent: Some(25.0), cores: vec![10.0, 40.0] },
            memory: Some(MemoryMetrics {
                total_bytes: 16 << 30,
                used_bytes: 8 << 30,
                swap_total_bytes: 4 << 30,
                swap_used_bytes: 1 << 30,
            }),
            disks: vec![DiskMetrics { name: "d".into(), mount: "/".into(), total_bytes: 100, available_bytes: 40 }],
            network: vec![NetMetrics { interface: "en0".into(), rx_bytes: rx, tx_bytes: tx }],
            temperatures: vec![TempMetrics { label: "cpu".into(), celsius: 51.5 }],
            gpu: GpuReport { devices: vec![], reason: Some("GPU를 읽을 수 없습니다".into()) },
            processes: vec![ProcessMetrics { pid: 7, name: "node".into(), cpu_percent: 3.0, memory_bytes: 1 << 20, ..Default::default() }],
            process_count: 321,
            ..Default::default()
        }
    }

    #[test]
    fn fr_x7_rates_difference_two_counters() {
        assert_eq!(rate_per_sec(1000, 4000, 1000), 3000);
        assert_eq!(rate_per_sec(0, 1000, 2000), 500);
    }

    #[test]
    fn fr_x7_a_counter_reset_or_zero_interval_gives_zero() {
        assert_eq!(rate_per_sec(5000, 100, 1000), 0);
        assert_eq!(rate_per_sec(100, 5000, 0), 0);
    }

    #[test]
    fn fr_x7_net_rates_sum_interfaces_present_in_both_samples() {
        let a = sample(1000, 1000, 500);
        let mut b = sample(3000, 5000, 1500);
        b.network.push(NetMetrics { interface: "utun".into(), rx_bytes: 9_999_999, tx_bytes: 9_999_999 });
        assert_eq!(net_rates(&a, &b), Some((2000, 500)));
        assert_eq!(net_rates(&b, &a), None);
        let reset = sample(4000, 10, 10);
        assert_eq!(net_rates(&b, &reset), Some((0, 0)));
    }

    #[test]
    fn fr_l21_percent_and_byte_text() {
        assert_eq!(percent_text(Some(12.34)), "12.3%");
        assert_eq!(percent_text(None), "-");
        assert_eq!(percent_text(Some(f32::NAN)), "-");
        assert_eq!(bytes_text(512), "512 B");
        assert_eq!(bytes_text(1536), "1.5 KB");
        assert_eq!(bytes_text(3 << 30), "3.0 GB");
        assert_eq!(bytes_text(5 << 40), "5.0 TB");
        assert_eq!(rate_text(2 << 20), "2.0 MB/s");
        assert_eq!(disk_used_percent(100, 40), 60.0);
        assert_eq!(disk_used_percent(0, 0), 0.0);
    }

    #[test]
    fn fr_l21_feed_keeps_two_samples_and_a_rolling_series() {
        let mut f = MonitorFeed::default();
        assert_eq!(f.status(), FeedStatus::Waiting);
        f.push(sample(1000, 0, 0));
        assert_eq!(f.status(), FeedStatus::Live);
        assert_eq!(f.rates(), None);
        f.push(sample(2000, 1000, 100));
        assert_eq!(f.rates(), Some((1000, 100)));
        assert_eq!(f.series(Metric::Cpu), Some(vec![25.0, 25.0]));
        assert_eq!(f.series(Metric::Network), Some(vec![1000.0]));
        assert_eq!(f.series(Metric::Fans), None);
        for i in 0..(FEED_CAP as u64 + 10) {
            f.push(sample(3000 + i, 0, 0));
        }
        assert_eq!(f.series(Metric::Cpu).unwrap().len(), FEED_CAP);
    }

    #[test]
    fn fr_l21_a_late_sample_is_dropped() {
        let mut f = MonitorFeed::default();
        f.push(sample(2000, 0, 0));
        f.push(sample(1000, 0, 0));
        assert_eq!(f.latest().unwrap().at_ms, 2000);
    }

    #[test]
    fn fr_l21_a_failure_keeps_the_last_values_and_a_success_clears_it() {
        let mut f = MonitorFeed::default();
        f.fail("server answered 502");
        assert_eq!(f.status(), FeedStatus::Failed);
        assert!(card_view(Metric::Cpu, &f).is_none());
        f.push(sample(1000, 0, 0));
        f.fail("timeout");
        assert_eq!(f.status(), FeedStatus::Failed);
        assert!(card_view(Metric::Cpu, &f).is_some());
        f.push(sample(2000, 0, 0));
        assert_eq!(f.status(), FeedStatus::Live);
        assert_eq!(f.error(), None);
    }

    #[test]
    fn fr_l21_cards_show_live_values() {
        let mut f = MonitorFeed::default();
        f.push(sample(1000, 0, 0));
        f.push(sample(2000, 2048, 1024));
        let cpu = card_view(Metric::Cpu, &f).unwrap();
        assert_eq!(cpu.headline, "25.0%");
        assert_eq!(cpu.bars, vec![10.0, 40.0]);
        let mem = card_view(Metric::Memory, &f).unwrap();
        assert_eq!(mem.headline, "50.0%");
        assert_eq!(mem.lines, vec!["8.0 GB / 16.0 GB".to_string(), "스왑 1.0 GB / 4.0 GB".to_string()]);
        let disk = card_view(Metric::Disk, &f).unwrap();
        assert_eq!(disk.headline, "40 B 여유");
        assert_eq!(disk.lines, vec!["60 B 사용 \u{00B7} 60%".to_string()]);
        let net = card_view(Metric::Network, &f).unwrap();
        assert_eq!(net.headline, "\u{2193} 2.0 KB/s");
        assert_eq!(net.lines, vec!["\u{2191} 1.0 KB/s".to_string()]);
        let t = card_view(Metric::Temperature, &f).unwrap();
        assert_eq!(t.headline, "51.5 \u{00B0}C");
    }

    #[test]
    fn fr_l21_the_gpu_card_shows_the_server_reason_when_it_has_no_device() {
        let mut f = MonitorFeed::default();
        f.push(sample(1000, 0, 0));
        let gpu = card_view(Metric::Gpu, &f).unwrap();
        assert_eq!(gpu.headline, "-");
        assert_eq!(gpu.lines, vec!["GPU를 읽을 수 없습니다".to_string()]);
    }

    #[test]
    fn fr_l21_first_sample_has_no_network_rate_and_fans_have_their_own_card() {
        let mut f = MonitorFeed::default();
        f.push(sample(1000, 0, 0));
        assert_eq!(card_view(Metric::Network, &f).unwrap().lines, vec!["속도를 계산하는 중입니다".to_string()]);
        assert!(card_view(Metric::Fans, &f).is_none(), "the fan card draws fan_view");
        assert_eq!(empty_text(Metric::Fans, true, FeedStatus::Failed), "지표를 읽지 못했습니다");
    }

    #[test]
    fn fr_l21_empty_states_for_offline_waiting_and_failed() {
        assert_eq!(empty_text(Metric::Cpu, false, FeedStatus::Waiting), "연결이 끊겨 값을 읽을 수 없습니다");
        assert_eq!(empty_text(Metric::Cpu, true, FeedStatus::Waiting), "불러오는 중입니다");
        assert_eq!(empty_text(Metric::Cpu, true, FeedStatus::Failed), "지표를 읽지 못했습니다");
        let mut f = MonitorFeed::default();
        assert_eq!(status_line(&f, true), "불러오는 중입니다");
        f.fail("x");
        assert_eq!(status_line(&f, true), "지표를 읽지 못했습니다");
        f.push(sample(1, 0, 0));
        assert_eq!(status_line(&f, true), "프로세스 321개 실행 중입니다");
        assert_eq!(status_line(&f, false), "연결이 끊겨 값을 읽을 수 없습니다");
    }

    #[test]
    fn fr_l21_live_processes_sort_by_cpu_or_memory() {
        let mut s = sample(1, 0, 0);
        s.processes = vec![
            ProcessMetrics { pid: 1, name: "a".into(), cpu_percent: 1.0, memory_bytes: 900, ..Default::default() },
            ProcessMetrics { pid: 2, name: "b".into(), cpu_percent: 9.0, memory_bytes: 100, ..Default::default() },
            ProcessMetrics { pid: 3, name: "c".into(), cpu_percent: 5.0, memory_bytes: 500, ..Default::default() },
        ];
        let mut rows = process_rows(&s);
        sort_rows(&mut rows, SortState { key: SortKey::Cpu, descending: true });
        assert_eq!(names(&rows), ["b", "c", "a"]);
        sort_rows(&mut rows, SortState { key: SortKey::Memory, descending: true });
        assert_eq!(names(&rows), ["a", "c", "b"]);
        assert_eq!(rows[0].pid, Some(1));
        assert!(rows.iter().all(|r| r.session.is_none()));
    }

    #[test]
    fn fr_l21_bar_scale() {
        assert_eq!(bar_fraction(50.0, 100.0), 0.5);
        assert_eq!(bar_fraction(f32::NAN, 100.0), 0.0);
        assert_eq!(bar_fraction(500.0, 100.0), 1.0);
        assert_eq!(bar_max(Metric::Cpu, &[1.0]), 100.0);
        assert_eq!(bar_max(Metric::Network, &[10.0, 40.0]), 40.0);
    }

    #[test]
    fn fr_l21_meter_fill_equals_the_value_and_clamps() {
        let mut f = MonitorFeed::default();
        assert_eq!(meter_fraction(Metric::Memory, &f), None);
        f.push(sample(1000, 0, 0));
        assert_eq!(meter_fraction(Metric::Memory, &f), Some(0.5));
        assert_eq!(meter_fraction(Metric::Disk, &f), Some(0.6));
        assert!((meter_fraction(Metric::Temperature, &f).unwrap() - 0.515).abs() < 1e-4);
        assert_eq!(meter_fraction(Metric::Cpu, &f), None);
        assert_eq!(bar_fraction(-5.0, 100.0), 0.0);
        assert_eq!(bar_fraction(250.0, 100.0), 1.0);
        let mem = card_view(Metric::Memory, &f).unwrap();
        assert!(mem.bars.is_empty(), "a single sample must not draw a full-width bar");
    }

    #[test]
    fn fr_l21_several_mounts_keep_their_rows() {
        let mut f = MonitorFeed::default();
        let mut s = sample(1000, 0, 0);
        let mut d2 = s.disks[0].clone();
        d2.mount = "/data".into();
        s.disks.push(d2);
        f.push(s);
        let disk = card_view(Metric::Disk, &f).unwrap();
        assert_eq!(disk.lines.len(), 2);
        assert!(disk.lines[1].starts_with("/data 60.0%"));
    }
    #[test]
    fn fr_l21_health_score_follows_the_mockup_formula() {
        // 25 % CPU, 50 % memory, 51.5 C, 40 % free: only the CPU takes points off.
        let s = sample(1, 0, 0);
        assert_eq!(health_score(&s), Some(94));
        let mut busy = sample(1, 0, 0);
        busy.cpu.total_percent = Some(80.0);
        busy.memory = Some(MemoryMetrics { total_bytes: 100, used_bytes: 90, swap_total_bytes: 0, swap_used_bytes: 0 });
        busy.temperatures = vec![TempMetrics { label: "cpu".into(), celsius: 85.0 }];
        busy.disks = vec![DiskMetrics { name: "d".into(), mount: "/".into(), total_bytes: 100, available_bytes: 10 }];
        // 100 - 20 - 18 - 12 - 12 = 38
        assert_eq!(health_score(&busy), Some(38));
        assert_eq!(score_word(38), "점검이 필요합니다");
    }

    #[test]
    fn fr_l21_health_score_needs_a_cpu_total_and_skips_unknown_values() {
        let mut s = sample(1, 0, 0);
        s.cpu.total_percent = None;
        assert_eq!(health_score(&s), None);
        let mut bare = sample(1, 0, 0);
        bare.memory = None;
        bare.temperatures.clear();
        bare.disks.clear();
        assert_eq!(health_score(&bare), Some(94));
        assert_eq!(storage_line(&bare), None);
        assert_eq!(ram_badge(&bare), None);
    }

    #[test]
    fn fr_l21_health_words_and_tones_by_band() {
        use crate::app::ui::components::PillTone;
        assert_eq!(score_word(100), "아주 좋습니다");
        assert_eq!(score_word(85), "아주 좋습니다");
        assert_eq!(score_word(84), "좋습니다");
        assert_eq!(score_word(70), "좋습니다");
        assert_eq!(score_word(69), "바쁩니다");
        assert_eq!(score_word(50), "바쁩니다");
        assert_eq!(score_word(49), "점검이 필요합니다");
        assert_eq!(score_tone(70), PillTone::Green);
        assert_eq!(score_tone(69), PillTone::Orange);
        assert_eq!(score_tone(49), PillTone::Red);
    }

    #[test]
    fn fr_l21_health_storage_line_reads_the_main_disk() {
        let mut s = sample(1, 0, 0);
        s.disks = vec![
            DiskMetrics { name: "data".into(), mount: "/data".into(), total_bytes: 8 << 30, available_bytes: 1 << 30 },
            DiskMetrics { name: "root".into(), mount: "/".into(), total_bytes: 4 << 30, available_bytes: 2 << 30 },
        ];
        assert_eq!(storage_line(&s).as_deref(), Some("저장 공간이 넉넉합니다 \u{00B7} 여유 2.0 GB"));
        s.disks = vec![DiskMetrics { name: "c".into(), mount: "C:\\".into(), total_bytes: 10 << 30, available_bytes: 1 << 30 }];
        assert_eq!(storage_line(&s).as_deref(), Some("저장 공간이 부족합니다 \u{00B7} 여유 1.0 GB"));
        assert_eq!(ram_badge(&s).as_deref(), Some("16.0 GB"));
    }

    #[test]
    fn fr_x7c_fan_view_puts_the_fastest_first_and_says_when_there_is_none() {
        use crate::core::api::FanMetrics;
        let mut s = MetricsSample::default();
        assert_eq!(fan_view(&s), FanView::None);
        s.fans = vec![
            FanMetrics { label: "CPU Fan".into(), rpm: 950 },
            FanMetrics { label: "Case".into(), rpm: 1180 },
            FanMetrics { label: "Rear".into(), rpm: 1180 },
        ];
        assert_eq!(
            fan_view(&s),
            FanView::Fans {
                fastest_rpm: 1180,
                fastest_label: "Case".into(),
                others: vec!["CPU Fan \u{00B7} 950 RPM".into(), "Rear \u{00B7} 1180 RPM".into()],
            }
        );
    }

    // ---- #389: chip, OS, power and member rows (FR-L21, FR-X7) ----

    fn sp(pid: u32, session: &str) -> crate::core::api::SessionProcess {
        crate::core::api::SessionProcess { pid, session: session.into() }
    }

    #[test]
    fn fr_l21_os_text_joins_name_and_version() {
        let mut s = sample(1, 0, 0);
        assert_eq!(os_text(&s), None);
        s.os_name = Some("macOS".into());
        assert_eq!(os_text(&s).as_deref(), Some("macOS"));
        s.os_version = Some(" 15.2 ".into());
        assert_eq!(os_text(&s).as_deref(), Some("macOS 15.2"));
        s.os_name = Some("  ".into());
        assert_eq!(os_text(&s).as_deref(), Some("15.2"));
    }

    #[test]
    fn fr_l21_status_badges_are_chip_ram_and_os_in_order() {
        let mut s = sample(1, 0, 0);
        // Only what the node reports: the RAM alone.
        assert_eq!(status_badges(&s), ["16.0 GB"]);
        s.chip = Some("Apple M2 Pro".into());
        s.os_name = Some("macOS".into());
        s.os_version = Some("15.2".into());
        assert_eq!(status_badges(&s), ["Apple M2 Pro", "16.0 GB", "macOS 15.2"]);
        s.chip = Some(" ".into());
        s.memory = None;
        assert_eq!(status_badges(&s), ["macOS 15.2"]);
    }

    #[test]
    fn fr_l21_power_text_has_one_decimal_or_a_dash() {
        assert_eq!(power_text(Some(2.345)), "2.3");
        assert_eq!(power_text(Some(0.0)), "0.0");
        assert_eq!(power_text(None), "-");
        assert_eq!(power_text(Some(f32::NAN)), "-");
    }

    #[test]
    fn fr_x7_process_rows_carry_power() {
        let mut s = sample(1, 0, 0);
        s.processes = vec![
            ProcessMetrics { pid: 1, name: "a".into(), power_watts: Some(1.5), ..Default::default() },
            ProcessMetrics { pid: 2, name: "b".into(), power_watts: Some(f32::INFINITY), ..Default::default() },
            ProcessMetrics { pid: 3, name: "c".into(), ..Default::default() },
        ];
        let rows = process_rows(&s);
        assert_eq!(rows.iter().map(|r| r.power).collect::<Vec<_>>(), [Some(1.5), None, None]);
    }

    #[test]
    fn fr_l21_sort_by_power_puts_unknown_last() {
        let mut rows = vec![row("a", Some(1), None, None), row("b", Some(2), None, None), row("c", Some(3), None, None)];
        rows[0].power = Some(1.0);
        rows[2].power = Some(4.0);
        let s = toggle_sort(SortState::default(), SortKey::Power);
        assert_eq!((s.key, s.descending), (SortKey::Power, true));
        sort_rows(&mut rows, s);
        assert_eq!(names(&rows), ["c", "a", "b"]);
        sort_rows(&mut rows, toggle_sort(s, SortKey::Power));
        assert_eq!(names(&rows), ["a", "c", "b"]);
    }

    #[test]
    fn fr_l21_member_rows_match_session_pids_and_list_the_rest() {
        let mut s = sample(1, 0, 0);
        s.processes = vec![
            ProcessMetrics { pid: 10, name: "claude".into(), cpu_percent: 20.0, ..Default::default() },
            ProcessMetrics { pid: 11, name: "node".into(), cpu_percent: 5.0, ..Default::default() },
        ];
        // s1 runs as pid 10 (listed), s2 as pid 99 (not in the top list), s9 is not a member
        // of this computer's projects, s3 reported no pid.
        let sessions = [sp(10, "s1"), sp(99, "s2"), sp(11, "s9")];
        let members = [member("s1", true), member("s2", false), member("s3", false)];
        let rows = member_rows(process_rows(&s), &sessions, &members);
        assert_eq!(rows.len(), 3);
        let r = &rows[0];
        assert_eq!((r.pid, r.session.as_deref(), r.name.as_str()), (Some(10), Some("s1"), "m-s1"));
        assert_eq!((r.process.as_deref(), r.cpu, r.leader, r.agent.as_str()), (Some("claude"), Some(20.0), true, "claude-code"));
        // Another session's pid is not marked.
        assert_eq!((rows[1].pid, rows[1].session.as_deref(), rows[1].name.as_str()), (Some(11), None, "node"));
        let r = &rows[2];
        assert_eq!((r.pid, r.session.as_deref(), r.cpu, r.mem, r.power), (Some(99), Some("s2"), None, None, None));
        // Nothing reported: the rows are unchanged.
        assert_eq!(member_rows(process_rows(&s), &[], &members), process_rows(&s));
    }

    #[test]
    fn fr_l21_member_note_only_with_a_member_row() {
        let plain = vec![row("a", Some(1), None, None)];
        assert_eq!(member_note(&plain), None);
        let mut mine = plain.clone();
        mine[0].session = Some("s1".into());
        assert_eq!(member_note(&mine), Some("팀원 행을 누르면 그 팀원의 세션으로 이동합니다."));
    }

    #[test]
    fn fr_l21_title_os_is_hidden_on_a_phone() {
        let mut s = sample(1, 0, 0);
        s.os_name = Some("Ubuntu".into());
        s.os_version = Some("24.04".into());
        let mut f = MonitorFeed::default();
        assert_eq!(title_os(&f, 1440.0), None, "nothing before a sample");
        f.push(s);
        assert_eq!(title_os(&f, 1440.0).as_deref(), Some("Ubuntu 24.04"));
        assert_eq!(title_os(&f, 561.0).as_deref(), Some("Ubuntu 24.04"));
        assert_eq!(title_os(&f, 560.0), None, "`.mon-os{{display:none}}` at 560 and below");
    }

    #[test]
    fn fr_l21_sparkline_and_area_graph_svg_encode_series_and_fill() {
        assert!(sparkline_svg(&[], 100.0, 0xFFFF_8800, false).is_empty());
        let line = sparkline_svg(&[10.0, 50.0, 90.0], 100.0, 0xFFFF_8800, false);
        assert!(line.contains("viewBox=\"0 0 200 44\""), "{line}");
        assert!(line.contains("<polyline") && line.contains("stroke=\"#ff8800\""), "{line}");
        assert!(!line.contains("<polygon"), "GPU sparkline has no area fill: {line}");

        let area = sparkline_svg(&[40.0, 52.0, 55.0], 100.0, 0xFF00_66FF, true);
        assert!(area.contains("<polygon") && area.contains("fill=\"#0066ff\"") && area.contains("fill-opacity=\"0.16\""), "{area}");
        assert!(area.contains("<polyline") && area.contains("stroke=\"#0066ff\""), "{area}");
    }

    #[test]
    fn fr_l21_net_graph_svg_splits_upload_above_and_download_below_center() {
        let mut f = MonitorFeed::default();
        f.push(sample(1000, 0, 0));
        f.push(sample(2000, 2000, 500));
        f.push(sample(3000, 6000, 1500));
        assert_eq!(f.net_rx_series(), &[2000.0, 4000.0]);
        assert_eq!(f.net_tx_series(), &[500.0, 1000.0]);
        let svg = net_graph_svg(f.net_tx_series(), f.net_rx_series(), 0xFF00_AA44, 0xFF00_66FF, 0xFFCC_CCCC);
        assert!(svg.contains("<line x1=\"0\" y1=\"22\" x2=\"200\" y2=\"22\""), "{svg}");
        assert!(svg.contains("stroke=\"#00aa44\"") && svg.contains("stroke=\"#0066ff\""), "{svg}");
        assert!(svg.contains("points=\"0,22 ") && svg.contains(" 200,22\""), "{svg}");
    }

    #[test]
    fn fr_l21_memory_card_reports_series_after_two_samples() {
        let mut f = MonitorFeed::default();
        f.push(sample(1000, 0, 0));
        assert!(card_view(Metric::Memory, &f).unwrap().bars.is_empty());
        f.push(sample(4000, 0, 0));
        assert_eq!(card_view(Metric::Memory, &f).unwrap().bars.len(), 2);
    }

    #[test]
    fn fr_l21_temperature_readings_pair_cpu_and_gpu_with_tones() {
        use crate::app::ui::components::PillTone;
        let mut s = sample(1000, 0, 0);
        s.temperatures = vec![
            TempMetrics { label: "CPU die".into(), celsius: 74.0 },
            TempMetrics { label: "GPU die".into(), celsius: 48.0 },
            TempMetrics { label: "SSD".into(), celsius: 39.0 },
        ];
        let items = temperature_readings(&s);
        assert_eq!(items.len(), 2);
        assert_eq!((items[0].label.as_str(), items[0].celsius, items[0].tone), ("CPU", 74.0, PillTone::Orange));
        assert_eq!((items[1].label.as_str(), items[1].celsius, items[1].tone), ("GPU", 48.0, PillTone::Green));

        s.temperatures = vec![TempMetrics { label: "NVMe".into(), celsius: 88.0 }];
        let fallback = temperature_readings(&s);
        assert_eq!(fallback.len(), 1);
        assert_eq!((fallback[0].label.as_str(), fallback[0].tone), ("NVMe", PillTone::Red));
    }

    #[test]
    fn fr_l21_table_layout_fits_phone_and_keeps_desktop_cpu_bar() {
        let desk = table_layout(1440.0);
        assert_eq!(desk.cpu_bar_w, Some(64.0));
        assert_eq!(desk.cpu_bar_h, 6.0);
        let phone = table_layout(390.0);
        assert_eq!(phone.cpu_bar_w, None);
        let fixed_sum = phone.pid_w + phone.cpu_w + phone.pwr_w + phone.mem_w;
        // 390 dp less 32 dp outer scroll padding and 32 dp card row padding leaves 326 dp.
        assert!(326.0 - fixed_sum >= 120.0, "name column needs room on 390 dp: fixed={fixed_sum}");
        assert_eq!(max_process_cpu(&[row("a", Some(1), Some(35.0), None), row("b", Some(2), Some(5.0), None)]), 35.0);
        assert_eq!(max_process_cpu(&[]), 1.0);
    }

    #[test]
    fn fr_l21_demo_seed_produces_non_flat_memory_gpu_and_network_series() {
        let mut feed = MonitorFeed::default();
        let now = 1_700_000_000_000u64;
        seed_demo_feed(&mut feed, now, crate::app::demo::metrics_sample);
        feed.push(demo_varied_sample(crate::app::demo::metrics_sample(now)));

        let span = |vals: &[f32]| -> f32 {
            let min = vals.iter().copied().fold(f32::INFINITY, f32::min);
            let max = vals.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            max - min
        };
        let mem = card_view(Metric::Memory, &feed).unwrap().bars;
        let gpu = card_view(Metric::Gpu, &feed).unwrap().bars;
        let net_rx = feed.net_rx_series();
        let net_tx = feed.net_tx_series();

        assert_eq!(mem.len(), DEMO_SEED_SAMPLES + 1);
        assert_eq!(gpu.len(), DEMO_SEED_SAMPLES + 1);
        assert_eq!(net_rx.len(), DEMO_SEED_SAMPLES);
        assert_eq!(net_tx.len(), DEMO_SEED_SAMPLES);
        assert!(span(&mem) > 5.0, "memory demo curve must vary, got {mem:?}");
        assert!(span(&gpu) > 10.0, "gpu demo curve must vary, got {gpu:?}");
        assert!(span(net_rx) > 500_000.0, "network rx demo curve must vary, got {net_rx:?}");
        assert!(span(net_tx) > 100_000.0, "network tx demo curve must vary, got {net_tx:?}");
        assert!(net_rx.iter().all(|&v| v > 0.0), "network rx must stay positive");
        assert!(net_tx.iter().all(|&v| v > 0.0), "network tx must stay positive");
    }

    #[test]
    fn fr_l21_no_unit_wrap_binds_numbers_to_storage_units() {
        assert_eq!(
            no_unit_wrap("저장 공간이 넉넉합니다 \u{00B7} 여유 210.0 GB"),
            "저장 공간이 넉넉합니다 \u{00B7} 여유 210.0\u{00A0}GB"
        );
        assert_eq!(no_unit_wrap("2.0 TB / 512 MB / 4.0 KB"), "2.0\u{00A0}TB / 512\u{00A0}MB / 4.0\u{00A0}KB");
    }

    #[test]
    fn fr_l21_disk_hero_and_triple_split_free_space_and_sub_label() {
        assert_eq!(hero_triple("210.0 GB 여유"), ("210".into(), "GB".into(), "여유".into()));
        assert_eq!(hero_triple("1.5 TB 여유"), ("1.5".into(), "TB".into(), "여유".into()));
        assert_eq!(hero_triple("\u{2193} 2.3 MB/s"), ("2.3".into(), "MB/s".into(), "받기".into()));
        assert_eq!(hero_triple("23.1%"), ("23".into(), "%".into(), String::new()));

        let mut f = MonitorFeed::default();
        let mut s = sample(1000, 0, 0);
        s.disks = vec![DiskMetrics {
            name: "Macintosh HD".into(),
            mount: "/".into(),
            total_bytes: 500 << 30,
            available_bytes: 210 << 30,
        }];
        f.push(s);
        let disk = card_view(Metric::Disk, &f).unwrap();
        assert_eq!(disk.headline, "210.0 GB 여유");
        assert_eq!(disk.lines, vec!["290.0 GB 사용 \u{00B7} 58%".to_string()]);
    }

    #[test]
    fn fr_l21_fan_badge_shows_cpu_load_with_tone() {
        use crate::app::ui::components::PillTone;
        let mut s = sample(1000, 0, 0);
        s.cpu.total_percent = Some(34.2);
        assert_eq!(metric_badge(Metric::Fans, &s), Some(("부하 34%".into(), PillTone::Grey)));
        s.cpu.total_percent = Some(72.6);
        assert_eq!(metric_badge(Metric::Fans, &s), Some(("부하 73%".into(), PillTone::Orange)));
        s.cpu.total_percent = None;
        assert_eq!(metric_badge(Metric::Fans, &s), None);
    }
}
