//! Encodes and decodes each case with each format and prints ns/op and wire size as markdown.
//! Also prints the in-process baselines: a deep clone of the message, and handing over an `Arc`.

mod codecs;
mod model;

use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use model::Sum;

/// Median ns per call of `f`, over 7 batches of at least 50 ms each.
fn time(mut f: impl FnMut()) -> f64 {
    for _ in 0..3 {
        f();
    }
    let mut per_batch = Vec::new();
    let mut n: u64 = 1;
    loop {
        let start = Instant::now();
        for _ in 0..n {
            f();
        }
        if start.elapsed() >= Duration::from_millis(50) {
            break;
        }
        n *= 2;
    }
    for _ in 0..7 {
        let start = Instant::now();
        for _ in 0..n {
            f();
        }
        per_batch.push(start.elapsed().as_nanos() as f64 / n as f64);
    }
    per_batch.sort_by(f64::total_cmp);
    per_batch[3]
}

fn fmt_ns(ns: f64) -> String {
    if ns >= 1e6 {
        format!("{:.2} ms", ns / 1e6)
    } else if ns >= 1e3 {
        format!("{:.2} µs", ns / 1e3)
    } else {
        format!("{ns:.0} ns")
    }
}

fn main() {
    let cases = model::cases();
    let codecs = codecs::all();
    println!("BENCH os={} arch={}", std::env::consts::OS, std::env::consts::ARCH);
    println!();
    println!("| format | case | wire bytes | encode | decode + read |");
    println!("|---|---|---:|---:|---:|");
    for codec in &codecs {
        for (name, msg) in &cases {
            let mut out = Vec::with_capacity(2 << 20);
            codec.encode(msg, &mut out);
            assert_eq!(codec.decode(msg, &out), msg.sum(), "{} {name}: decode does not read back", codec.name());
            let size = out.len();
            let enc = time(|| {
                out.clear();
                codec.encode(black_box(msg), &mut out);
                black_box(&out);
            });
            out.clear();
            codec.encode(msg, &mut out);
            let dec = time(|| {
                black_box(codec.decode(msg, black_box(&out)));
            });
            println!("| {} | {name} | {size} | {} | {} |", codec.name(), fmt_ns(enc), fmt_ns(dec));
            println!("BENCHROW\t{}\t{name}\t{size}\t{enc:.1}\t{dec:.1}", codec.name());
        }
    }
    for (name, msg) in &cases {
        let clone = time(|| {
            black_box(black_box(msg).clone());
        });
        let shared = Arc::new(msg.clone());
        let arc = time(|| {
            black_box(Arc::clone(black_box(&shared)));
        });
        println!("| in-process: deep clone | {name} | 0 | {} | 0 |", fmt_ns(clone));
        println!("| in-process: Arc hand-over | {name} | 0 | {} | 0 |", fmt_ns(arc));
        println!("BENCHROW\tin-process clone\t{name}\t0\t{clone:.1}\t0");
        println!("BENCHROW\tin-process arc\t{name}\t0\t{arc:.1}\t0");
    }
}
