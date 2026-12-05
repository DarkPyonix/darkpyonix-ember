//! The Home 컴퓨터 부하 tile's model (SPEC FR-X7a, FR-X7b; the mockup's `hmLoad`): each computer
//! with its CPU and memory percent from `GET /api/computers/load` and the running members whose
//! session runs on it. A value the server did not send is `None` and drawn as "-", never guessed.

use crate::app::ui::usage::Load;
use crate::core::api::ComputerLoad;
use crate::core::state::Reachability;
use crate::core::{LauncherStatus, State};

/// One computer of the tile.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadCard {
    pub id: String,
    pub name: String,
    pub online: bool,
    pub cpu: Option<u8>,
    pub memory: Option<u8>,
    /// Running members whose session runs on it.
    pub running: usize,
}

fn percent(v: Option<f32>) -> Option<u8> {
    v.filter(|v| v.is_finite()).map(|v| v.round().clamp(0.0, 100.0) as u8)
}

/// Every listed computer, in the list's order, with its load and running members.
pub fn load_cards(state: &State, load: &Load<Vec<ComputerLoad>>) -> Vec<LoadCard> {
    let rows: &[ComputerLoad] = match load {
        Load::Ready(r) => r,
        _ => &[],
    };
    let running: Vec<String> = state
        .projects()
        .into_iter()
        .flat_map(|p| p.sessions.into_iter())
        .filter(|id| {
            state
                .session(id)
                .is_some_and(|v| !v.record.archived && v.status == LauncherStatus::Running)
        })
        .collect();
    state
        .computers()
        .iter()
        .map(|c| {
            let row = rows.iter().find(|r| r.computer_id == c.id && r.reachable);
            LoadCard {
                id: c.id.clone(),
                name: crate::app::ui::files::computer_display_name(&c.id, &c.name),
                online: c.reachability == Reachability::Online,
                cpu: row.and_then(|r| percent(r.cpu_percent)),
                memory: row.and_then(|r| percent(r.memory_percent)),
                running: running.iter().filter(|id| state.session_computer(id) == c.id).count(),
            }
        })
        .collect()
}

/// A meter's text: "72%" or "-".
pub fn meter_text(v: Option<u8>) -> String {
    v.map(|v| format!("{v}%")).unwrap_or_else(|| "-".to_string())
}

/// `.hm-meter.hot`: above 85 percent.
pub fn meter_hot(v: Option<u8>) -> bool {
    v.is_some_and(|v| v > 85)
}

/// The card's last line: "팀원 3명 실행".
pub fn running_line(n: usize) -> String {
    format!("팀원 {n}명 실행")
}

/// What the tile says with no card: loading, failed, or no computer.
pub fn empty_text(load: &Load<Vec<ComputerLoad>>) -> &'static str {
    match load {
        Load::Loading => "불러오는 중입니다",
        Load::Failed(_) => "불러오지 못했습니다",
        Load::Ready(_) => "등록된 컴퓨터가 없습니다",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_x7a_meters_round_clamp_and_say_dash_without_a_value() {
        assert_eq!(percent(Some(61.6)), Some(62));
        assert_eq!(percent(Some(130.0)), Some(100));
        assert_eq!(percent(Some(f32::NAN)), None);
        assert_eq!(meter_text(None), "-");
        assert_eq!(meter_text(Some(72)), "72%");
        assert!(meter_hot(Some(91)) && !meter_hot(Some(85)) && !meter_hot(None));
        assert_eq!(running_line(3), "팀원 3명 실행");
        assert_eq!(empty_text(&Load::Loading), "불러오는 중입니다");
    }

    #[test]
    fn fr_x7a_cards_take_the_load_of_reachable_computers_only() {
        use crate::core::state::{Computer, Input};
        let mut s = State::default();
        let pc = |id: &str, r: Reachability| Computer { id: id.into(), name: id.into(), reachability: r, ..Default::default() };
        s.apply(Input::ComputersLoaded(vec![pc("local", Reachability::Online), pc("pi", Reachability::Offline)]));
        let load = Load::Ready(vec![
            ComputerLoad { computer_id: "local".into(), reachable: true, cpu_percent: Some(72.0), memory_percent: Some(64.4), error: None },
            ComputerLoad { computer_id: "pi".into(), reachable: false, ..Default::default() },
        ]);
        let cards = load_cards(&s, &load);
        assert_eq!(cards.len(), 2);
        assert_eq!((cards[0].cpu, cards[0].memory, cards[0].online), (Some(72), Some(64), true));
        assert_eq!((cards[1].cpu, cards[1].memory, cards[1].online), (None, None, false));
        assert_eq!(cards[0].running, 0);
        assert!(load_cards(&s, &Load::Loading).iter().all(|c| c.cpu.is_none()));
    }
}
