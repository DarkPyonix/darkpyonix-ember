//! The pictures the app draws itself: a graph, a ring, a character (NFR-L5, #1627).
//!
//! Such a picture is registered with the toolkit while something shows it, and released when the
//! last place that shows it draws another one or leaves the screen. Icons are not drawn here:
//! `shell::NavIcon` keeps the app's own set of files.

#![allow(non_snake_case)]

use compose_rust::asset::hold;
use compose_rust::runtime::remember_with_key;
use compose_rust::ui::Modifier;
use compose_rust::AssetKind;

/// Shows the SVG document `svg`, which the app has drawn.
pub fn DrawnPicture(svg: &str, modifier: Modifier) {
    let hold = remember_with_key(svg.to_string(), || hold(AssetKind::Svg, svg.as_bytes().to_vec()));
    { use ::compose_rust::ui::Image; Image!(hold.id(), modifier = modifier) };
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
            at += 16_000_000;
            held.after(host.render_frame(at).expect("render"))
        };
        assert_eq!(show(1), 1, "the other place still shows it");
        assert_eq!(show(0), 0, "nothing shows it");
        assert_eq!(show(1), 1, "it is registered again");
    }
}
