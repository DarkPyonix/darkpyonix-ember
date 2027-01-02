//! Counts the pictures the renderer holds, for the tests of NFR-L5: follows what each batch
//! registers and releases, as the renderer does.

use std::collections::BTreeSet;

use compose_rust::protocol::{decode_batch, Mutation};
use compose_rust::AssetKind;

/// The SVG pictures registered and not yet released.
#[derive(Default)]
pub struct Held(BTreeSet<u32>);

impl Held {
    /// Takes in one batch and answers how many pictures are held after it.
    pub fn after(&mut self, batch: &[u8]) -> usize {
        for m in decode_batch(batch).expect("decode").iter() {
            match m {
                Mutation::RegisterAsset { asset_id, kind: AssetKind::Svg, .. } => {
                    self.0.insert(*asset_id);
                }
                Mutation::ReleaseAsset { asset_id } => {
                    self.0.remove(asset_id);
                }
                _ => {}
            }
        }
        self.0.len()
    }
}

/// Composes `content` for each step from 0 to 100 and answers how many pictures are held after
/// the first step and after the last.
pub fn over_100_steps(content: fn(usize)) -> (usize, usize) {
    let step = compose_rust::runtime::mutable_state_of(0_usize);
    let mut host = compose_rust::Host::new(move || {
        Box::new(compose_rust::Recomposer::new(move || content(step.get())))
    });
    let mut held = Held::default();
    let first = held.after(host.rebuild().expect("rebuild"));
    let mut last = first;
    for n in 1..=100_u64 {
        step.set(n as usize);
        last = held.after(host.render_frame(n * 16_000_000).expect("render"));
    }
    (first, last)
}
