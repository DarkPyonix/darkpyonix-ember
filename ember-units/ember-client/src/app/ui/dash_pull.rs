//! The Home dashboard's pull (FR-L39, #1179, INTENT D58): the dashboard is not below the
//! composer. A pull down past the top of Home (wheel, trackpad or touch overscroll) shows a ring
//! and a hint in proportion to the pull; releasing past the threshold pours the dashboard out
//! over the page, releasing short of it springs back. The DarkPyonix mark in the app bar
//! (FR-L40) and the 오늘의 팀 pill open it too; the close button, Escape, the pill at its foot and
//! the mark close it.
//!
//! The numbers are the mockup's (`docs/design/mockup/home.js`, `dashBind`): the threshold
//! `DASH_T` is 140, a pull may run to 1.2 times it, the wheel is resisted by half and a finger
//! by 0.95, a paused wheel springs back after 260 ms, the spring takes about 320 ms, and a wheel
//! within 180 ms of the page scrolling (momentum reaching the top) does not pull.
//!
//! This file is the pure state machine, tested without a renderer; `cr::home` feeds it the
//! pointer events and draws what it says.

/// The pull at which the dashboard opens, in dp (mockup `DASH_T=140`).
pub const PULL_THRESHOLD_DP: f32 = 140.0;
/// The furthest a pull goes, in dp (`Math.min(px, DASH_T*1.2)`).
pub const PULL_MAX_DP: f32 = PULL_THRESHOLD_DP * 1.2;
/// A wheel or trackpad pull moves half its travel (`dash.pull - dy*0.5`), so the page resists.
pub const WHEEL_RESISTANCE: f32 = 0.5;
/// A finger pull moves 0.95 of the finger's travel (`dashSetPull(d*0.95)`).
pub const TOUCH_RESISTANCE: f32 = 0.95;
/// A wheel pull that pauses this long springs back (`setTimeout(dashSpring,260)`); a wheel has
/// no release, so the pause stands for one.
pub const WHEEL_IDLE_MS: u64 = 260;
/// How long the spring back is drawn before the state settles to closed (`springing`, 320 ms).
pub const SPRING_MS: u64 = 320;
/// A wheel this soon after the page scrolled is the scroll's momentum reaching the top, not a
/// pull (`SETTLE=180`).
pub const SCROLL_SETTLE_MS: u64 = 180;
/// The page moves by half the pull, so the composer follows the finger (`--pull: pull*0.5`).
pub const PAGE_FOLLOW: f32 = 0.5;
/// The dp one wheel line stands for. compose-rust reports a mouse wheel in lines, one per notch
/// (`hostWheelDeltaMode = Line`); a browser reports a notch as three 16 px lines, which is what
/// the mockup's `wheelPx` turns into pixels, so a notch here pulls as far as there.
pub const WHEEL_LINE_DP: f32 = 48.0;

/// The hint under the ring while the pull is short of the threshold.
pub const HINT_PULL: &str = "더 당기면 대시보드가 열립니다";
/// The hint once the pull has reached the threshold.
pub const HINT_READY: &str = "대시보드를 엽니다";
/// The pill at the top of Home (`.dash-grip`).
pub const GRIP_LABEL: &str = "오늘의 팀";
/// The pill's and the mark's accessible name while the dashboard is closed.
pub const OPEN_NAME: &str = "대시보드 열기";
/// The accessible name of every control that closes the dashboard.
pub const CLOSE_NAME: &str = "대시보드 닫기";
/// The pill at the foot of the dashboard (`.dash-foot-t`) at rest: pushing past the end closes
/// it, and a press closes it too (its accessible name is [`CLOSE_NAME`]).
pub const FOOT_LABEL: &str = "끝에서 더 밀어 올리면 닫힙니다";
/// The foot pill while a push is short of the threshold.
pub const FOOT_PUSHING: &str = "조금 더 밀어 올리면 닫힙니다";
/// The foot pill once a push has reached the threshold.
pub const FOOT_READY: &str = "대시보드를 닫습니다";
/// The tooltip of the 오늘의 팀 pill (`.dash-grip` title).
pub const GRIP_TIP: &str = "아래로 당기거나 DarkPyonix 로고를 눌러도 열립니다";

/// Where the dashboard is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum DashPull {
    /// Home shows the composer only.
    #[default]
    Closed,
    /// Home is pulled down past its top: the pull as a fraction of the threshold, `0.0..=1.2`.
    /// At `1.0` or more a release opens the dashboard.
    Pulling(f32),
    /// The dashboard covers the page.
    Open,
    /// A short pull was let go: the page and the hint return to rest, then the state is
    /// [`DashPull::Closed`] ([`DashPull::on_spring_done`]).
    SpringBack,
}

impl DashPull {
    /// The pull in dp, `0.0` unless pulling.
    pub fn pull_dp(self) -> f32 {
        match self {
            DashPull::Pulling(p) => p * PULL_THRESHOLD_DP,
            _ => 0.0,
        }
    }

    /// The ring's fill, `0.0..=1.0`.
    pub fn progress(self) -> f32 {
        match self {
            DashPull::Pulling(p) => p.clamp(0.0, 1.0),
            DashPull::Open => 1.0,
            _ => 0.0,
        }
    }

    /// The pull has reached the threshold: a release opens the dashboard.
    pub fn ready(self) -> bool {
        matches!(self, DashPull::Pulling(p) if p >= 1.0)
    }

    pub fn is_open(self) -> bool {
        self == DashPull::Open
    }

    /// The ring and the hint are drawn (`.main.home.pulling`).
    pub fn is_pulling(self) -> bool {
        matches!(self, DashPull::Pulling(p) if p > 0.0)
    }

    /// The hint's text for this state.
    pub fn hint(self) -> &'static str {
        if self.ready() { HINT_READY } else { HINT_PULL }
    }

    /// How far down the page is drawn, in dp: half the pull.
    pub fn page_offset_dp(self) -> f32 {
        self.pull_dp() * PAGE_FOLLOW
    }

    fn with_pull_dp(dp: f32) -> DashPull {
        let dp = dp.clamp(0.0, PULL_MAX_DP);
        if dp <= 0.0 { DashPull::Closed } else { DashPull::Pulling(dp / PULL_THRESHOLD_DP) }
    }

    /// A finger (or pen) has moved `dist_dp` down since it pressed at the top of Home. A move
    /// up (`dist_dp <= 0`) is a scroll down and pulls nothing. The dashboard opens only on the
    /// release ([`DashPull::on_release`]).
    pub fn on_pull(self, dist_dp: f32) -> DashPull {
        match self {
            DashPull::Open => DashPull::Open,
            _ if dist_dp.is_nan() || dist_dp <= 0.0 => DashPull::Closed,
            _ => DashPull::with_pull_dp(dist_dp * TOUCH_RESISTANCE),
        }
    }

    /// The finger is lifted, or the wheel paused: past the threshold the dashboard opens,
    /// short of it the page springs back.
    pub fn on_release(self) -> DashPull {
        match self {
            DashPull::Pulling(p) if p >= 1.0 => DashPull::Open,
            DashPull::Pulling(p) if p > 0.0 => DashPull::SpringBack,
            DashPull::Pulling(_) => DashPull::Closed,
            other => other,
        }
    }

    /// A wheel or trackpad moved `delta_dp` (positive down, the way a page scrolls) while the
    /// page was `at_top` ([`pull_allowed`]). Scrolling down never pulls; scrolling up at the top
    /// pulls by half the travel. A wheel has no release, so reaching the threshold opens the
    /// dashboard at once (the mockup's `if(dash.pull>=DASH_T){dashOpen()}`), and a pause springs
    /// back ([`WHEEL_IDLE_MS`], [`DashPull::on_release`]). Returns the new state and whether
    /// the wheel was taken (so the page does not scroll with it).
    pub fn on_wheel(self, delta_dp: f32, at_top: bool) -> (DashPull, bool) {
        match self {
            DashPull::Open => (DashPull::Open, false),
            DashPull::Pulling(_) if !at_top => (DashPull::SpringBack, false),
            _ if !at_top => (self, false),
            DashPull::Pulling(_) => {
                let next = DashPull::with_pull_dp(self.pull_dp() - delta_dp * WHEEL_RESISTANCE);
                (if next.ready() { DashPull::Open } else { next }, true)
            }
            _ if delta_dp.is_nan() || delta_dp >= 0.0 => (self, false),
            _ => {
                let next = DashPull::with_pull_dp(-delta_dp * WHEEL_RESISTANCE);
                (if next.ready() { DashPull::Open } else { next }, true)
            }
        }
    }

    /// The DarkPyonix mark (or the 오늘의 팀 pill) is pressed: it opens the dashboard, and closes
    /// it when it is open.
    pub fn on_logo(self) -> DashPull {
        match self {
            DashPull::Open => DashPull::Closed,
            _ => DashPull::Open,
        }
    }

    /// The close button, the foot pill or Escape: the dashboard closes, and a pull in progress
    /// is dropped.
    pub fn on_close(self) -> DashPull {
        DashPull::Closed
    }

    /// Escape closes the dashboard when it is open and does nothing otherwise. Returns the new
    /// state and whether the key was used (so it goes no further).
    pub fn on_escape(self) -> (DashPull, bool) {
        match self {
            DashPull::Open => (DashPull::Closed, true),
            other => (other, false),
        }
    }

    /// The spring back has been drawn.
    pub fn on_spring_done(self) -> DashPull {
        match self {
            DashPull::SpringBack => DashPull::Closed,
            other => other,
        }
    }
}

/// A push past the end of the open dashboard, the pull's mirror (the mockup's `dashSetPush`):
/// the push as a fraction of [`PULL_THRESHOLD_DP`], `0.0..=1.2`, with the same resistance, cap
/// and pause. Reaching the threshold closes the dashboard; a push let go short of it springs
/// back to 0.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DashPush(pub f32);

/// What one push event did: the new push, whether the input was taken (so the dashboard does
/// not scroll with it), and whether the dashboard closes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PushStep {
    pub push: DashPush,
    pub taken: bool,
    pub close: bool,
}

impl DashPush {
    fn with_dp(dp: f32) -> PushStep {
        let dp = if dp.is_nan() { 0.0 } else { dp.clamp(0.0, PULL_MAX_DP) };
        let push = DashPush(dp / PULL_THRESHOLD_DP);
        let close = push.0 >= 1.0;
        PushStep { push: if close { DashPush(0.0) } else { push }, taken: true, close }
    }

    /// The push in dp.
    pub fn dp(self) -> f32 {
        self.0 * PULL_THRESHOLD_DP
    }

    /// The foot pill's fill, `0.0..=1.0` (`--qp`).
    pub fn progress(self) -> f32 {
        self.0.clamp(0.0, 1.0)
    }

    pub fn is_pushing(self) -> bool {
        self.0 > 0.0
    }

    /// The foot pill's highlight as `(fill, rest)` weights, left to right: the push's share of
    /// the threshold and what is left of it. A share of zero is `None`, since a zero weight is
    /// not a weight, so at rest there is no fill and at the threshold no rest.
    pub fn fill(self) -> (Option<f32>, Option<f32>) {
        let p = if self.0.is_nan() { 0.0 } else { self.progress() };
        let some = |w: f32| if w > 0.0 { Some(w) } else { None };
        (some(p), some(1.0 - p))
    }

    /// How far up the dashboard's content is drawn, in dp: half the push (`--push`).
    pub fn lift_dp(self) -> f32 {
        self.dp() * PAGE_FOLLOW
    }

    /// The foot pill's text.
    pub fn foot(self) -> &'static str {
        if self.0 >= 1.0 {
            FOOT_READY
        } else if self.is_pushing() {
            FOOT_PUSHING
        } else {
            FOOT_LABEL
        }
    }

    /// A wheel moved `delta_dp` (positive down) while the dashboard was `at_end`
    /// ([`push_allowed`]). Scrolling up never pushes and takes back a push; scrolling down at
    /// the end pushes by half the travel, and reaching the threshold closes at once.
    pub fn on_wheel(self, delta_dp: f32, at_end: bool) -> PushStep {
        let rest = PushStep { push: DashPush(0.0), taken: false, close: false };
        if !at_end {
            return rest;
        }
        if delta_dp.is_nan() || (delta_dp <= 0.0 && !self.is_pushing()) {
            return PushStep { push: self, taken: false, close: false };
        }
        DashPush::with_dp(self.dp() + delta_dp * WHEEL_RESISTANCE)
    }

    /// A finger pressed at the end has moved `dist_dp` up (positive up). Moving down drops the
    /// push.
    pub fn on_drag(self, dist_dp: f32) -> PushStep {
        if dist_dp.is_nan() || dist_dp <= 0.0 {
            return PushStep { push: DashPush(0.0), taken: false, close: false };
        }
        DashPush::with_dp(dist_dp * TOUCH_RESISTANCE)
    }

    /// The finger is lifted or the wheel paused short of the threshold: it springs back.
    pub fn on_release(self) -> DashPush {
        DashPush(0.0)
    }
}

/// Whether a wheel may push: the dashboard is scrolled to its end (within a dp) and has not
/// scrolled for [`SCROLL_SETTLE_MS`].
pub fn push_allowed(offset_dp: f32, max_offset_dp: f32, since_scroll_ms: u64) -> bool {
    offset_dp >= max_offset_dp - 1.0 && since_scroll_ms >= SCROLL_SETTLE_MS
}

/// Whether a wheel may pull: the page is at its top (`offset_dp` within half a dp of 0) and has
/// not scrolled for [`SCROLL_SETTLE_MS`].
pub fn pull_allowed(offset_dp: f32, since_scroll_ms: u64) -> bool {
    offset_dp <= 0.5 && since_scroll_ms >= SCROLL_SETTLE_MS
}

/// A wheel's travel in dp from what compose-rust reports: dp as they are, lines at
/// [`WHEEL_LINE_DP`], pages at the viewport's height (the mockup's `wheelPx`).
pub fn wheel_dp(delta: f32, mode: compose_rust::WheelDeltaMode, page_dp: f32) -> f32 {
    match mode {
        compose_rust::WheelDeltaMode::Pixel => delta,
        compose_rust::WheelDeltaMode::Line => delta * WHEEL_LINE_DP,
        compose_rust::WheelDeltaMode::Page => delta * page_dp,
    }
}

/// The state Home starts in: `EMBER_CR_DASH=open` opens the dashboard and `EMBER_CR_DASH=pull`
/// shows a partial pull (0.62 of the threshold), as the mockup's `home.html#dash` and
/// `home.html#pull` do, for captures. `EMBER_CR_SCROLL` (the dashboard capture hook of
/// `cr::home`) opens it as well, since the dashboard is no longer below the composer.
pub fn initial_from_env() -> DashPull {
    initial_from(crate::app::capture::env("EMBER_CR_DASH").as_deref(), crate::app::capture::env("EMBER_CR_SCROLL").is_some())
}

fn initial_from(dash: Option<&str>, scroll_hook: bool) -> DashPull {
    match dash {
        Some("open") | Some("1") => DashPull::Open,
        Some("pull") => DashPull::Pulling(0.62),
        _ if scroll_hook => DashPull::Open,
        _ => DashPull::Closed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A finger pulled `dp` down in steps, as the moves arrive.
    fn drag(mut s: DashPull, dp: f32) -> DashPull {
        let mut at = 0.0;
        while at < dp {
            at = (at + 10.0).min(dp);
            s = s.on_pull(at);
        }
        s
    }

    #[test]
    fn fr_l39_the_threshold_is_the_mockups() {
        // home.js: `var DASH_T=140`, `Math.min(px,DASH_T*1.2)`.
        assert_eq!(PULL_THRESHOLD_DP, 140.0);
        assert_eq!(PULL_MAX_DP, 168.0);
        assert_eq!(WHEEL_IDLE_MS, 260);
        assert_eq!(SCROLL_SETTLE_MS, 180);
    }

    #[test]
    fn fr_l39_scrolling_down_never_opens() {
        // The wheel down, at the top or not, any number of times.
        let mut s = DashPull::Closed;
        for _ in 0..200 {
            let (next, taken) = s.on_wheel(40.0, true);
            assert!(!taken, "a scroll down is the page's");
            s = next;
            assert_eq!(s, DashPull::Closed);
        }
        for _ in 0..200 {
            s = s.on_wheel(40.0, false).0;
        }
        assert_eq!(s, DashPull::Closed);
        // A finger moving up (the page scrolling down), then lifted.
        for d in [-10.0, -100.0, -1000.0] {
            s = s.on_pull(d);
            assert_eq!(s, DashPull::Closed);
        }
        assert_eq!(s.on_release(), DashPull::Closed);
        // A wheel up while the page is not at its top is the page scrolling back, not a pull.
        assert_eq!(DashPull::Closed.on_wheel(-500.0, false), (DashPull::Closed, false));
        assert!(!pull_allowed(12.0, 10_000));
        assert!(!pull_allowed(0.0, 50), "momentum reaching the top does not pull");
        assert!(pull_allowed(0.0, 200));
    }

    #[test]
    fn fr_l39_a_pull_past_the_threshold_then_release_opens() {
        // 150 dp of finger is 142.5 dp of pull: past 140.
        let s = drag(DashPull::Closed, 150.0);
        assert!(s.ready(), "{s:?}");
        assert!(!s.is_open(), "the release opens it, not the move");
        assert_eq!(s.hint(), HINT_READY);
        assert_eq!(s.progress(), 1.0);
        assert_eq!(s.on_release(), DashPull::Open);
        // A pull never runs past 1.2 of the threshold.
        let far = drag(DashPull::Closed, 2000.0);
        assert_eq!(far.pull_dp(), PULL_MAX_DP);
        assert_eq!(far.on_release(), DashPull::Open);
    }

    #[test]
    fn fr_l39_the_ring_and_the_page_follow_the_pull() {
        let s = DashPull::Closed.on_pull(70.0 / TOUCH_RESISTANCE);
        assert!((s.progress() - 0.5).abs() < 1e-4, "{s:?}");
        assert!((s.page_offset_dp() - 35.0).abs() < 1e-3);
        assert!(s.is_pulling());
        assert_eq!(s.hint(), HINT_PULL);
        // Moving back up toward the start lowers the ring.
        let back = s.on_pull(20.0);
        assert!(back.progress() < s.progress());
    }

    #[test]
    fn fr_l39_a_short_pull_then_release_springs_back_to_closed() {
        let s = drag(DashPull::Closed, 100.0);
        assert!(s.is_pulling() && !s.ready());
        let s = s.on_release();
        assert_eq!(s, DashPull::SpringBack);
        assert!(!s.is_open());
        assert_eq!(s.progress(), 0.0);
        assert_eq!(s.on_spring_done(), DashPull::Closed);
        // The spring ending does not touch any other state.
        assert_eq!(DashPull::Open.on_spring_done(), DashPull::Open);
    }

    #[test]
    fn fr_l39_a_wheel_up_at_the_top_pulls_and_opens_at_the_threshold() {
        // A notch is 48 dp of travel, 24 dp of pull: five notches is 120, six is 144.
        let mut s = DashPull::Closed;
        for _ in 0..5 {
            let (next, taken) = s.on_wheel(wheel_dp(-1.0, compose_rust::WheelDeltaMode::Line, 800.0), true);
            assert!(taken);
            s = next;
        }
        assert!(matches!(s, DashPull::Pulling(_)) && !s.ready(), "{s:?}");
        // The wheel pauses: the pause is the release.
        assert_eq!(s.on_release(), DashPull::SpringBack);
        let (s, taken) = s.on_wheel(-48.0, true);
        assert!(taken);
        assert_eq!(s, DashPull::Open, "a wheel has no release, so the threshold opens it");
        // Scrolling down in the middle of a pull takes it back.
        let (s, _) = DashPull::Pulling(0.5).on_wheel(1000.0, true);
        assert_eq!(s, DashPull::Closed);
        // The page leaving its top during a pull springs back.
        assert_eq!(DashPull::Pulling(0.5).on_wheel(-10.0, false).0, DashPull::SpringBack);
        // The dashboard's own wheel is not Home's.
        assert_eq!(DashPull::Open.on_wheel(-500.0, true), (DashPull::Open, false));
    }

    #[test]
    fn fr_l39_the_logo_toggles() {
        assert_eq!(DashPull::Closed.on_logo(), DashPull::Open);
        assert_eq!(DashPull::Open.on_logo(), DashPull::Closed);
        assert_eq!(DashPull::Pulling(0.3).on_logo(), DashPull::Open);
        assert_eq!(DashPull::SpringBack.on_logo(), DashPull::Open);
        assert_eq!(DashPull::Closed.on_logo().on_logo(), DashPull::Closed);
    }

    #[test]
    fn fr_l39_close_and_escape_close() {
        assert_eq!(DashPull::Open.on_close(), DashPull::Closed);
        assert_eq!(DashPull::Pulling(0.8).on_close(), DashPull::Closed);
        assert_eq!(DashPull::Open.on_escape(), (DashPull::Closed, true));
        // Escape on a closed Home is someone else's key.
        assert_eq!(DashPull::Closed.on_escape(), (DashPull::Closed, false));
        assert_eq!(DashPull::Pulling(0.4).on_escape(), (DashPull::Pulling(0.4), false));
    }

    #[test]
    fn fr_l39_an_open_dashboard_ignores_home_pulls() {
        assert_eq!(DashPull::Open.on_pull(500.0), DashPull::Open);
        assert_eq!(DashPull::Open.on_release(), DashPull::Open);
    }

    #[test]
    fn fr_l39_wheel_units_follow_the_mockups_wheel_px() {
        assert_eq!(wheel_dp(-3.0, compose_rust::WheelDeltaMode::Pixel, 800.0), -3.0);
        assert_eq!(wheel_dp(-1.0, compose_rust::WheelDeltaMode::Line, 800.0), -WHEEL_LINE_DP);
        assert_eq!(wheel_dp(1.0, compose_rust::WheelDeltaMode::Page, 800.0), 800.0);
    }

    #[test]
    fn fr_l39_capture_hooks_open_or_pull() {
        assert_eq!(initial_from(Some("open"), false), DashPull::Open);
        assert_eq!(initial_from(Some("pull"), false), DashPull::Pulling(0.62));
        assert_eq!(initial_from(None, true), DashPull::Open);
        assert_eq!(initial_from(None, false), DashPull::Closed);
    }

    #[test]
    fn fr_l39_texts_have_no_em_dash() {
        for s in [HINT_PULL, HINT_READY, GRIP_LABEL, OPEN_NAME, CLOSE_NAME, FOOT_LABEL, FOOT_PUSHING, FOOT_READY, GRIP_TIP] {
            assert!(!s.is_empty());
            assert!(!s.contains('\u{2014}'));
        }
    }

    #[test]
    fn fr_l39_a_wheel_past_the_end_pushes_and_closes_at_the_threshold() {
        // 48 dp a notch is 24 dp of push: five notches stay open, six close.
        let mut p = DashPush::default();
        for _ in 0..5 {
            let step = p.on_wheel(48.0, true);
            assert!(step.taken && !step.close, "{step:?}");
            p = step.push;
        }
        assert_eq!(p.foot(), FOOT_PUSHING);
        assert!((p.lift_dp() - 60.0).abs() < 1e-3);
        let step = p.on_wheel(48.0, true);
        assert!(step.close && step.taken);
        assert_eq!(step.push, DashPush(0.0));
        // A pause springs back.
        assert_eq!(p.on_release(), DashPush(0.0));
    }

    #[test]
    fn fr_l39_scrolling_inside_the_dashboard_never_pushes() {
        let p = DashPush::default();
        let step = p.on_wheel(500.0, false);
        assert!(!step.taken && !step.close);
        assert_eq!(p.on_wheel(-40.0, true), PushStep { push: p, taken: false, close: false });
        // Scrolling back up mid push takes it back, and leaving the end drops it.
        assert!(DashPush(0.5).on_wheel(-10.0, true).push.0 < 0.5);
        assert_eq!(DashPush(0.5).on_wheel(10.0, false).push, DashPush(0.0));
        assert!(!push_allowed(100.0, 400.0, 10_000));
        assert!(!push_allowed(400.0, 400.0, 50), "momentum reaching the end does not push");
        assert!(push_allowed(400.0, 400.0, 200));
        assert_eq!(DashPush::default().foot(), FOOT_LABEL);
    }

    #[test]
    fn fr_l39_a_finger_pushing_past_the_end_closes() {
        let short = DashPush::default().on_drag(100.0);
        assert!(short.taken && !short.close);
        assert_eq!(short.push.on_release(), DashPush(0.0));
        let far = DashPush::default().on_drag(150.0);
        assert!(far.close, "150 dp of finger is 142.5 dp of push");
        assert_eq!(DashPush(0.4).on_drag(-20.0).push, DashPush(0.0));
    }

    #[test]
    fn fr_l39_the_foot_fills_left_to_right_with_the_push() {
        assert_eq!(DashPush::default().fill(), (None, Some(1.0)));
        let (fill, rest) = DashPush(0.25).fill();
        assert!((fill.unwrap() - 0.25).abs() < 1e-6 && (rest.unwrap() - 0.75).abs() < 1e-6);
        assert_eq!(DashPush(1.0).fill(), (Some(1.0), None));
        assert_eq!(DashPush(1.2).fill(), (Some(1.0), None), "clamped at the threshold");
        assert_eq!(DashPush(f32::NAN).fill(), (None, Some(1.0)));
    }
}
