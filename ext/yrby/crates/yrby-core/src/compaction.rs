//! Snapshot-plus-tail storage, as a store needs it: loading, compacting, and
//! answering the sync handshake from the stored rows. Pure functions over
//! bytes; a store runs the SQL. It is the storage rule of yrby-rails'
//! `Y::Document`, as of the change that keeps a row past a gap instead of
//! setting it aside (jpcamara/yrby#157).
//!
//! A document is stored as a snapshot (`state`, with its state vector) plus a
//! tail of update rows appended since. Compaction merges the bytes of the
//! snapshot and every row it read, then deletes exactly those rows. Nothing
//! asks which updates integrated: yrs doesn't report every causal gap, and
//! deciding what to keep from gap detection lost edits. A row past a gap is
//! merged into the snapshot, gap and all, and heals when the missing update
//! arrives, as with any Yjs peer.

use crate::protocol::{diff_update, extend_state_vector, state_vector_of};

pub type CompactionError = Box<dyn std::error::Error + Send + Sync>;

/// An update with nothing in it: the SyncStep2 for a client that is missing
/// nothing from an empty document.
pub const EMPTY_UPDATE: &[u8] = &[0, 0];

/// What a compaction writes, in one transaction with the row lock held.
#[derive(Debug, Default, PartialEq)]
pub struct Compaction {
    /// The new snapshot.
    pub state: Vec<u8>,
    /// The new snapshot's state vector, for the handshake.
    pub state_vector: Vec<u8>,
    /// The ids of the rows merged into `state`: delete exactly these. A row
    /// that lands mid-compaction isn't here, so it survives and compacts
    /// next time.
    pub delete: Vec<i64>,
}

fn merge(
    state: Option<&[u8]>,
    tail: impl IntoIterator<Item = Vec<u8>>,
) -> Result<Vec<u8>, CompactionError> {
    let parts: Vec<Vec<u8>> = state.map(<[u8]>::to_vec).into_iter().chain(tail).collect();
    Ok(yrs::merge_updates_v1(&parts)?)
}

/// The document a load serves: the snapshot plus every tail row, merged as
/// bytes so an unhealed gap rides along and a peer heals it when the missing
/// update arrives. `None` for a document with nothing stored.
///
/// Read the tail *before* the snapshot. A compaction that commits between the
/// two reads then pairs a fresh snapshot with rows it already holds (merging
/// twice is harmless), where the other order could pair an old snapshot with
/// an emptied tail and lose committed changes.
pub fn merged_state(
    state: Option<&[u8]>,
    tail: &[Vec<u8>],
) -> Result<Option<Vec<u8>>, CompactionError> {
    if tail.is_empty() {
        return Ok(state.map(<[u8]>::to_vec));
    }
    merge(state, tail.iter().cloned()).map(Some)
}

/// Fold every row (`(id, payload)`, in id order) into `state`.
pub fn compact(
    state: Option<&[u8]>,
    rows: &[(i64, Vec<u8>)],
) -> Result<Compaction, CompactionError> {
    let state = merge(state, rows.iter().map(|(_, payload)| payload.clone()))?;
    Ok(Compaction {
        state_vector: state_vector_of(&state)?,
        state,
        delete: rows.iter().map(|(id, _)| *id).collect(),
    })
}

/// The state vector for the server's SyncStep1: the snapshot's (stored, or
/// `None` before the first compaction) extended by what the tail adds after
/// it, without reading the snapshot. It stops at a client's first missing
/// clock, so it can be lower than what is stored (a client then sends
/// something twice), never higher. See
/// [`extend_state_vector`] for what
/// it counts.
pub fn sync_state(
    snapshot_state_vector: Option<&[u8]>,
    tail: &[Vec<u8>],
) -> Result<Vec<u8>, CompactionError> {
    Ok(extend_state_vector(
        snapshot_state_vector.unwrap_or_default(),
        tail,
    )?)
}

/// What a client at `state_vector` is missing, as updates to send in order:
/// the snapshot's part, then the tail as stored. A client with nothing gets
/// the snapshot's bytes as they are; any other gets a diff of them, which
/// slices the encoded update without building a document and keeps the whole
/// delete set (a delete doesn't move a state vector, so a client can lack one
/// whatever its state vector says). Read the tail first, as for
/// [`merged_state`].
pub fn sync_diff(
    state: Option<&[u8]>,
    tail: &[Vec<u8>],
    state_vector: &[u8],
) -> Result<Vec<Vec<u8>>, CompactionError> {
    let snapshot = match state {
        Some(state) if state_vector.len() > 1 => Some(diff_update(state, state_vector)?),
        Some(state) => Some(state.to_vec()),
        None => None,
    };
    let parts: Vec<Vec<u8>> = snapshot.into_iter().chain(tail.iter().cloned()).collect();
    Ok(if parts.is_empty() {
        vec![EMPTY_UPDATE.to_vec()]
    } else {
        parts
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use yrs::updates::decoder::Decode;
    use yrs::updates::encoder::Encode;
    use yrs::{Doc, GetString, ReadTxn, StateVector, Text, Transact, Update};

    /// Successive edits by one client to one text, each as its own update.
    fn edits(parts: &[&str]) -> Vec<Vec<u8>> {
        let doc = Doc::new();
        let text = doc.get_or_insert_text("t");
        parts
            .iter()
            .map(|part| {
                let mut txn = doc.transact_mut();
                let len = text.len(&txn);
                text.insert(&mut txn, len, part);
                txn.encode_update_v1()
            })
            .collect()
    }

    fn apply(doc: &Doc, update: &[u8]) {
        doc.transact_mut()
            .apply_update(Update::decode_v1(update).unwrap())
            .unwrap();
    }

    fn text_of(updates: &[Vec<u8>]) -> String {
        let doc = Doc::new();
        let text = doc.get_or_insert_text("t");
        for update in updates {
            apply(&doc, update);
        }
        text.get_string(&doc.transact())
    }

    #[test]
    fn folds_every_row_and_deletes_exactly_those() {
        let x = edits(&["a", "b", "c"]);
        let rows: Vec<_> = x
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, p)| (i as i64 + 10, p))
            .collect();
        let compacted = compact(None, &rows).unwrap();
        assert_eq!(compacted.delete, vec![10, 11, 12]);
        assert_eq!(text_of(std::slice::from_ref(&compacted.state)), "abc");
        assert_eq!(
            compacted.state_vector,
            state_vector_of(&compacted.state).unwrap()
        );
    }

    #[test]
    fn a_gap_is_kept_in_the_snapshot_and_heals() {
        let x = edits(&["a", "b", "c"]);
        // "b" never arrived before this compaction.
        let compacted = compact(None, &[(1, x[0].clone()), (3, x[2].clone())]).unwrap();
        assert_eq!(compacted.delete, vec![1, 3], "nothing waits in the tail");
        assert_eq!(text_of(std::slice::from_ref(&compacted.state)), "a");
        // "b" arrives later and the document heals.
        let loaded = merged_state(Some(&compacted.state), &[x[1].clone()])
            .unwrap()
            .unwrap();
        assert_eq!(text_of(&[loaded]), "abc");
    }

    #[test]
    fn merged_state_of_nothing_is_none() {
        assert_eq!(merged_state(None, &[]).unwrap(), None);
        assert_eq!(merged_state(Some(b"s"), &[]).unwrap(), Some(b"s".to_vec()));
    }

    #[test]
    fn the_handshake_comes_from_the_stored_rows() {
        let x = edits(&["a", "b", "c", "d"]);
        let compacted = compact(None, &[(1, x[0].clone()), (2, x[1].clone())]).unwrap();
        let tail = vec![x[2].clone(), x[3].clone()];

        // SyncStep1: the snapshot's state vector extended by the tail.
        let sv = sync_state(Some(&compacted.state_vector), &tail).unwrap();
        let doc = Doc::new();
        for u in [&compacted.state, &tail[0], &tail[1]] {
            apply(&doc, u);
        }
        assert_eq!(
            StateVector::decode_v1(&sv).unwrap(),
            doc.transact().state_vector()
        );

        // A new client gets the snapshot as stored, then the tail.
        let parts = sync_diff(Some(&compacted.state), &tail, &[0]).unwrap();
        assert_eq!(parts[0], compacted.state);
        assert_eq!(text_of(&parts), "abcd");

        // A client that has "a" and "b" gets only what it lacks.
        let peer = Doc::new();
        apply(&peer, &x[0]);
        apply(&peer, &x[1]);
        let peer_sv = peer.transact().state_vector().encode_v1();
        for part in sync_diff(Some(&compacted.state), &tail, &peer_sv).unwrap() {
            apply(&peer, &part);
        }
        let text = peer.get_or_insert_text("t");
        assert_eq!(text.get_string(&peer.transact()), "abcd");

        // An empty document answers with an empty update.
        assert_eq!(
            sync_diff(None, &[], &[0]).unwrap(),
            vec![EMPTY_UPDATE.to_vec()]
        );
    }

    /// A small deterministic generator, so the fuzz below needs no crate.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 33
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }
        fn chance(&mut self, percent: u64) -> bool {
            self.below(100) < percent
        }
    }

    /// 200 edits from two clients that see most of each other's edits, and
    /// the text they end with (`Y::Document`'s regression test from #157).
    fn two_client_session(rand: &mut Lcg) -> (Vec<Vec<u8>>, String) {
        let clients = [Doc::new(), Doc::new()];
        let pieces = ["a", "bc", "d", "e"];
        let mut updates = Vec::new();
        for i in 0..200 {
            let doc = &clients[i % 2];
            let text = doc.get_or_insert_text("t");
            let update = {
                let mut txn = doc.transact_mut();
                let len = text.len(&txn);
                if rand.chance(25) && len > 3 {
                    let at = rand.below(u64::from(len) - 1) as u32;
                    text.remove_range(&mut txn, at, 1);
                } else {
                    let piece = pieces[rand.below(4) as usize];
                    let at = rand.below(u64::from(len) + 1) as u32;
                    text.insert(&mut txn, at, piece);
                }
                txn.encode_update_v1()
            };
            if rand.chance(80) {
                apply(&clients[(i + 1) % 2], &update);
            }
            updates.push(update);
        }
        let expected = text_of(&updates);
        (updates, expected)
    }

    #[test]
    fn disordered_updates_with_random_compactions_converge() {
        for seed in 0..60 {
            let mut rand = Lcg(seed);
            let (updates, expected) = two_client_session(&mut rand);
            // Local disorder: each run of 16 arrives shuffled.
            let mut arrival = Vec::new();
            for chunk in updates.chunks(16) {
                let mut chunk = chunk.to_vec();
                for i in (1..chunk.len()).rev() {
                    chunk.swap(i, rand.below(i as u64 + 1) as usize);
                }
                arrival.extend(chunk);
            }
            let mut state: Option<Vec<u8>> = None;
            let mut tail: Vec<(i64, Vec<u8>)> = Vec::new();
            for (id, update) in arrival.into_iter().enumerate() {
                tail.push((id as i64, update));
                if rand.chance(15) {
                    let compacted = compact(state.as_deref(), &tail).unwrap();
                    tail.retain(|(id, _)| !compacted.delete.contains(id));
                    state = Some(compacted.state);
                }
            }
            let compacted = compact(state.as_deref(), &tail).unwrap();
            assert_eq!(text_of(&[compacted.state]), expected, "seed {seed}");
        }
    }
}
