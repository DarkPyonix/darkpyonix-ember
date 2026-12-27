//! The pictures the app draws itself: a graph, a ring, a character (NFR-L5, #1627).
//!
//! Such a picture is registered with the toolkit while something shows it, and released when the
//! last place that shows it draws another one or leaves the screen. Icons are not drawn here:
//! `shell::NavIcon` keeps the app's own set of files.

#![allow(non_snake_case)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use compose_rust::asset::{register_owned, release_owned};
use compose_rust::runtime::remember_with_key;
use compose_rust::ui::Modifier;
use compose_rust::AssetKind;

thread_local! {
    /// How many places show each registered picture. `register_owned` answers the same id for the
    /// same picture, so two places can share one.
    static SHOWN: RefCell<HashMap<u32, usize>> = RefCell::new(HashMap::new());
}

/// One place's hold on a registered picture.
struct Hold {
    id: u32,
}

impl Hold {
    fn new(svg: &str) -> Self {
        let id = register_owned(AssetKind::Svg, svg.as_bytes().to_vec());
        SHOWN.with_borrow_mut(|shown| *shown.entry(id).or_default() += 1);
        Self { id }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let last = SHOWN.with_borrow_mut(|shown| {
            let Some(places) = shown.get_mut(&self.id) else {
                return false;
            };
            *places -= 1;
            let last = *places == 0;
            if last {
                shown.remove(&self.id);
            }
            last
        });
        if last {
            release_owned(self.id, AssetKind::Svg);
        }
    }
}

/// Shows the SVG document `svg`, which the app has drawn.
pub fn DrawnPicture(svg: &str, modifier: Modifier) {
    let hold = remember_with_key(svg.to_string(), || Rc::new(Hold::new(svg)));
    { use ::compose_rust::ui::Image; Image!(hold.id, modifier = modifier) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::picture_count::Held;
    use compose_rust::runtime::mutable_state_of;
    use compose_rust::ui::Column;
    use compose_rust::{Host, Recomposer};

    #[test]
    fn nfr_l5_a_picture_shown_twice_stays_until_both_places_are_gone() {
        let places = mutable_state_of(2_usize);
        let mut host = Host::new(move || {
            Box::new(Recomposer::new(move || {
                Column!({
                    for _ in 0..places.get() {
                        DrawnPicture("<svg/>", Modifier::new().size(8.0, 8.0));
                    }
                });
            }))
        });
        let mut held = Held::default();
        assert_eq!(held.after(host.rebuild().expect("rebuild")), 1, "one picture for both");
        let mut at = 0;
        let mut show = |n: usize| {
            places.set(n);
            // The second frame carries what the first one let go of.
            at += 32_000_000;
            held.after(host.render_frame(at).expect("render"));
            held.after(host.render_frame(at + 16_000_000).expect("render"))
        };
        assert_eq!(show(1), 1, "the other place still shows it");
        assert_eq!(show(0), 0, "nothing shows it");
        assert_eq!(show(1), 1, "it is registered again");
    }
}
