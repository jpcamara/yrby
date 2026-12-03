//! What refusing a frame costs: measured, not inferred.
//!
//! The checks in `protocol` exist so that handling a frame costs in
//! proportion to its size. A test that only asked "is it refused?" would
//! not show that, so these measure it: the largest allocation made while
//! handling the frame, and whether the work fits a small stack.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use yrby_core::protocol::{
    self, FRAME_DROP, FRAME_UPDATE, MAX_NESTING, classify_message, merged_doc_update,
};

thread_local! {
    // The largest single allocation this thread has asked for while it is
    // being watched, or `None` while it isn't.
    static LARGEST: Cell<Option<usize>> = const { Cell::new(None) };
}

fn note(size: usize) {
    // A thread on its way out has no cell left, and nothing to note.
    let _ = LARGEST.try_with(|largest| {
        if let Some(so_far) = largest.get() {
            largest.set(Some(so_far.max(size)));
        }
    });
}

struct Watching;

unsafe impl GlobalAlloc for Watching {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Watching = Watching;

// The largest allocation the calling thread makes while `work` runs.
fn largest_allocation_during(work: impl FnOnce()) -> usize {
    LARGEST.set(Some(0));
    work();
    LARGEST.replace(None).unwrap_or(0)
}

fn var(mut n: u64, out: &mut Vec<u8>) {
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

fn number(n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    var(n, &mut out);
    out
}

// A sync message of `kind` (0 a state vector, 2 an update) around `payload`.
fn sync_frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = vec![0, kind];
    var(payload.len() as u64, &mut frame);
    frame.extend(payload);
    frame
}

fn awareness_frame(payload: &[u8]) -> Vec<u8> {
    let mut frame = vec![1];
    var(payload.len() as u64, &mut frame);
    frame.extend(payload);
    frame
}

// An update of one item in the root type "t" holding one value.
fn item_holding(value: &[u8]) -> Vec<u8> {
    [&[1, 1, 1, 0, 8, 1, 1, b't', 1], value, &[0]].concat()
}

// A count a frame declares is compared with the bytes that are there, and
// nothing is sized by it.
#[test]
fn a_declared_count_reserves_nothing() {
    for count in [u64::from(u32::MAX), 1 << 30, 100_000_000, 5_000_000] {
        let declared = number(count);
        // Everywhere a frame declares a count, each with nothing after it.
        let frames: [(&str, Vec<u8>, u8); 7] = [
            (
                "a state vector's clients",
                sync_frame(0, &declared),
                FRAME_DROP,
            ),
            (
                "an awareness update's clients",
                awareness_frame(&declared),
                FRAME_DROP,
            ),
            (
                "an update's clients",
                sync_frame(2, &declared),
                FRAME_UPDATE,
            ),
            (
                "a client's blocks",
                sync_frame(2, &[&[1], &declared[..], &[1, 0]].concat()),
                FRAME_UPDATE,
            ),
            (
                "an item's values",
                sync_frame(2, &[&[1, 1, 1, 0, 8, 1, 1, b't'], &declared[..]].concat()),
                FRAME_UPDATE,
            ),
            (
                "an array's values",
                sync_frame(2, &item_holding(&[&[117], &declared[..]].concat())),
                FRAME_UPDATE,
            ),
            (
                "a map's entries",
                sync_frame(2, &item_holding(&[&[118], &declared[..]].concat())),
                FRAME_UPDATE,
            ),
        ];
        for (what, frame, kind) in frames {
            assert!(frame.len() < 32, "{what}");
            let largest = largest_allocation_during(|| {
                // An update is not read by `classify_message`, only its
                // envelope: `merged_doc_update` is what reads it.
                assert_eq!(classify_message(&frame), kind, "{what}: {count}");
                if kind == FRAME_UPDATE {
                    assert!(merged_doc_update(&frame).is_err(), "{what}: {count}");
                }
            });
            assert!(
                largest < 4096,
                "{what}, declaring {count}: an allocation of {largest} bytes for a frame of {}",
                frame.len()
            );
        }
        // A state vector handed over on its own, as a client's is.
        let largest = largest_allocation_during(|| {
            assert!(protocol::diff_update(&[0, 0], &declared).is_err());
            assert!(protocol::extend_state_vector(&declared, &[]).is_err());
        });
        assert!(
            largest < 4096,
            "a state vector declaring {count}: {largest}"
        );
    }
}

// Values nested far past the limit, checked on a thread with a 256 KiB
// stack: the check reads them in a loop, not by recursion, and stops at the
// limit.
#[test]
fn nesting_is_refused_without_using_the_stack() {
    for (name, level) in [("arrays", &[117u8, 1][..]), ("maps", &[118, 1, 1, b'k'])] {
        let mut value = level.repeat(1_000_000);
        value.push(126);
        let update = item_holding(&value);
        let frame = sync_frame(2, &update);
        let on_a_small_stack =
            std::thread::Builder::new()
                .stack_size(256 * 1024)
                .spawn(move || {
                    assert_eq!(classify_message(&frame), FRAME_UPDATE);
                    let refusal = merged_doc_update(&frame).unwrap_err();
                    assert!(refusal.contains("nest"), "{refusal}");
                    assert!(protocol::check_update(&update).is_err());
                    assert!(protocol::state_vector_of(&update).is_err());
                    assert!(protocol::diff_update(&update, &[0]).is_err());
                    assert!(protocol::buildable_update(&update).is_err());
                    assert!(yrby_core::compaction::compact(None, &[(1, update.clone())]).is_err());
                    assert!(yrby_core::compaction::merged_state(Some(&update), &[]).is_err());
                });
        on_a_small_stack
            .unwrap()
            .join()
            .unwrap_or_else(|_| panic!("{name}"));
    }
}

// An embed and a formatting attribute carry JSON as text, which the check
// leaves to the JSON parser yrs uses. That parser has a depth limit of its
// own: nesting past it is an error, on an ordinary thread, and nesting
// within it is an ordinary update.
#[test]
fn json_carried_as_text_has_its_parsers_limit() {
    // One item in the root type "t": an embed (content kind 5), or a
    // formatting attribute "k" (kind 6), holding `json`.
    let item = |kind: u8, json: &str| {
        let mut update = vec![1, 1, 1, 0, kind, 1, 1, b't'];
        if kind == 6 {
            update.extend([1, b'k']);
        }
        var(json.len() as u64, &mut update);
        update.extend(json.as_bytes());
        update.push(0);
        update
    };
    let nested = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    let on_a_thread = std::thread::spawn(move || {
        for kind in [5, 6] {
            let shallow = item(kind, &nested(100));
            let frame = sync_frame(2, &shallow);
            assert_eq!(merged_doc_update(&frame), Ok(Some(shallow)));
            for depth in [1_000, 500_000] {
                let frame = sync_frame(2, &item(kind, &nested(depth)));
                assert!(merged_doc_update(&frame).is_err(), "{kind}: {depth}");
            }
        }
    });
    on_a_thread.join().unwrap();
}

// Nesting up to the limit is ordinary data, on an ordinary thread: every
// function takes it, and a document builds from it.
#[test]
fn nesting_up_to_the_limit_is_handled_everywhere() {
    use yrby_core::yrs::updates::decoder::Decode;
    use yrby_core::yrs::{Doc, Transact, Update};

    let mut value = [117u8, 1].repeat(MAX_NESTING);
    value.push(126);
    let update = item_holding(&value);
    let frame = sync_frame(2, &update);
    let on_a_thread = std::thread::spawn(move || {
        assert_eq!(merged_doc_update(&frame), Ok(Some(update.clone())));
        protocol::state_vector_of(&update).unwrap();
        protocol::diff_update(&update, &[0]).unwrap();
        let rows = [(1, update.clone()), (2, update.clone())];
        let compacted = yrby_core::compaction::compact(None, &rows).unwrap();
        let doc = Doc::new();
        doc.transact_mut()
            .apply_update(Update::decode_v1(&compacted.state).unwrap())
            .unwrap();
    });
    on_a_thread.join().unwrap();
}

// The check is one pass and holds nothing it wasn't given: a large,
// ordinary update costs it no allocation to speak of.
#[test]
fn checking_a_large_update_allocates_almost_nothing() {
    use yrby_core::yrs::{Doc, ReadTxn, StateVector, Text, Transact};

    let doc = Doc::new();
    let text = doc.get_or_insert_text("t");
    for round in 0..2_000u32 {
        let mut txn = doc.transact_mut();
        let len = text.len(&txn);
        text.insert(
            &mut txn,
            len / 2,
            "the quick brown fox jumps over the lazy dog ",
        );
        if round % 10 == 9 {
            text.remove_range(&mut txn, len / 3, 4);
        }
    }
    let update = doc
        .transact()
        .encode_state_as_update_v1(&StateVector::default());
    assert!(update.len() > 80_000);
    let largest = largest_allocation_during(|| {
        protocol::check_update(&update).unwrap();
    });
    assert!(largest < 1024, "{largest} bytes for {}", update.len());
}
