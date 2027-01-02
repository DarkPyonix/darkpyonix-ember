//! Counts the heap bytes each thread of the unit tests holds, for the test of NFR-L5 that keeps a
//! screen open. A thread's count moves only with its own work, so tests beside it do not matter.
//! It sees Rust's heap only: the renderer's own memory is measured on a display.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    // No destructor and no lazy start, so the allocator may use it at any time.
    static LIVE: Cell<i64> = const { Cell::new(0) };
}

struct Counting;

#[global_allocator]
static COUNTING: Counting = Counting;

fn add(bytes: i64) {
    LIVE.with(|l| l.set(l.get() + bytes));
}

// SAFETY: every call goes to `System` with the caller's own arguments; the count is beside it.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            add(layout.size() as i64);
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            add(layout.size() as i64);
        }
        p
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        unsafe { System.dealloc(p, layout) };
        add(-(layout.size() as i64));
    }

    unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let new = unsafe { System.realloc(p, layout, size) };
        if !new.is_null() {
            add(size as i64 - layout.size() as i64);
        }
        new
    }
}

/// The bytes this thread allocated and has not let go of.
pub fn live() -> i64 {
    LIVE.with(Cell::get)
}

#[test]
fn nfr_l5_the_count_follows_what_is_held() {
    const MIB: i64 = 1 << 20;
    let before = live();
    let mut held = vec![1_u8; MIB as usize];
    assert!(live() - before >= MIB);
    held.reserve_exact(MIB as usize);
    assert!(live() - before >= 2 * MIB);
    drop(held);
    assert_eq!(live(), before);
}
