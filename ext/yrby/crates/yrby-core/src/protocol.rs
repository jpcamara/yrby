//! Reading y-protocols frames and Yjs updates as bytes, without building a
//! document.
//!
//! What a client sends is untrusted, so what it costs to decode has to be
//! bounded by its size and not by what it says about itself. Every function
//! here checks the bytes it is given before yrs decodes them, in one pass
//! that allocates nothing for what the input declares, and refuses:
//!
//! - values nested deeper than [`MAX_NESTING`];
//! - a count of entries larger than the bytes left could hold;
//! - a client id above [`MAX_CLIENT_ID`] or a clock above [`MAX_CLOCK`];
//! - a number written in more bytes than its type has room for;
//! - one client listed twice in an update;
//! - an item of the JSON content kind that Yjs wrote before version 13,
//!   which yrs does not write back the way it reads it.
//!
//! No Yjs or yrs encoder writes any of these today. A refused frame is a
//! frame to drop: [`classify_message`] returns [`FRAME_DROP`] for it, and
//! the others return an error. [`check_update`] is the same check for an
//! update that reaches you some other way, before you decode it with yrs
//! yourself.
//!
//! The checks bound what one input can cost to a multiple of its size. They
//! don't make that multiple small: yrs holds a decoded update in many times
//! its encoded size (see
//! [`DEFAULT_MAX_FRAME_BYTES`](crate::engine::DEFAULT_MAX_FRAME_BYTES)).
//!
//! The check reads the layout yrs 0.28 reads. It accepts less than yrs
//! does and never more, and the crate's tests hold the two together.
use yrs::encoding::read::{Cursor, Read};
use yrs::sync::protocol::MessageReader;
use yrs::sync::{Message, SyncMessage};
use yrs::updates::decoder::{Decode, DecoderV1};
use yrs::updates::encoder::Encode;
use yrs::{StateVector, Update};

use crate::scan;

/// A frame to drop: empty, malformed, more than one message, or a kind yrby
/// has no use for (auth, custom).
pub const FRAME_DROP: u8 = 0;
/// A SyncStep1: a peer's state vector, asking for what it lacks.
pub const FRAME_SYNC_REQUEST: u8 = 1;
/// A document change: an Update, or a SyncStep2 answering a SyncStep1.
pub const FRAME_UPDATE: u8 = 2;
/// Awareness (presence): relayed, never stored.
pub const FRAME_AWARENESS: u8 = 3;
/// An awareness query: a peer asking everyone to say who they are.
pub const FRAME_AWARENESS_QUERY: u8 = 4;

pub use crate::scan::{MAX_CLIENT_ID, MAX_CLOCK, MAX_NESTING};

/// Check an encoded update (v1) before decoding it with yrs: the checks in
/// the [module docs](self). Every function in this crate that takes an
/// update does this itself. It is for an update you are about to hand to
/// yrs directly, such as `Update::decode_v1` on bytes from outside.
///
/// It says whether yrs can decode the bytes safely, not whether a document
/// will accept them: an update can pass and still wait on another that
/// hasn't arrived.
pub fn check_update(update: &[u8]) -> Result<(), String> {
    scan::update(update, |_| {})?;
    Ok(())
}

/// `update` in a form a yrs document can be built from: the same bytes,
/// except that an item naming something other than a shared type as its
/// parent (a run of text, say) becomes a collected block of the same length.
///
/// Such an item has no place in a document. Yjs keeps its clocks and drops
/// its content when it integrates one, so every browser already holds it as
/// a collected block. yrs returns an error for the update it is in. No
/// editor writes such an item, and it can't be refused on arrival: what it
/// names may have been stored long before, or not have arrived yet. This
/// gives the stored state the reading Yjs gives it.
///
/// It needs the parent and the item in the same update, so it is for a
/// document's whole stored state, not one change. An item whose parent
/// hasn't arrived is left alone. [`compaction`](crate::compaction) does this
/// for every state it returns.
pub fn buildable_update(update: &[u8]) -> Result<Vec<u8>, String> {
    Ok(reparented(update)?.unwrap_or_else(|| update.to_vec()))
}

// `buildable_update`, or `None` when there is nothing to change.
pub(crate) fn reparented(update: &[u8]) -> Result<Option<Vec<u8>>, String> {
    // Every item that names its parent by id.
    let mut named: Vec<(u64, u32)> = Vec::new();
    scan::update(update, |block| {
        if let (Some(parent), true) = (block.parent, block.len > 0) {
            named.push(parent);
        }
    })?;
    if named.is_empty() {
        return Ok(None);
    }
    named.sort_unstable();
    named.dedup();

    // Which of those ids lie in a block that can't be a parent. A client's
    // blocks don't overlap, so an id is in one block at most.
    let mut refused: Vec<(u64, u32)> = Vec::new();
    scan::update(update, |block| {
        if block.kind.can_be_parent() || block.len == 0 {
            return;
        }
        let first = named.partition_point(|id| *id < (block.client, block.clock));
        refused.extend(
            named[first..]
                .iter()
                .take_while(|(client, clock)| {
                    *client == block.client && *clock - block.clock < block.len
                })
                .copied(),
        );
    })?;
    if refused.is_empty() {
        return Ok(None);
    }
    refused.sort_unstable();

    // The update again, with each child of those as a collected block: the
    // block kind (0) and its length.
    let mut out = Vec::with_capacity(update.len());
    let mut copied = 0;
    scan::update(update, |block| {
        let orphan = block.len > 0
            && block
                .parent
                .is_some_and(|parent| refused.binary_search(&parent).is_ok());
        if orphan {
            out.extend_from_slice(&update[copied..block.start]);
            out.push(0);
            let mut len = block.len;
            while len >= 0x80 {
                out.push(len as u8 | 0x80);
                len >>= 7;
            }
            out.push(len as u8);
            copied = block.end;
        }
    })?;
    out.extend_from_slice(&update[copied..]);
    Ok(Some(out))
}

/// Classify a frame as one of the `FRAME_` codes. It is non-zero only for
/// exactly one well-formed message that consumes the whole buffer. A state
/// vector or an awareness update that fails the checks in the
/// [module docs](self) is malformed. An update inside a frame is not read
/// here: [`merged_doc_update`] checks it.
pub fn classify_message(bytes: &[u8]) -> u8 {
    if scan::message(bytes).is_err() {
        return FRAME_DROP;
    }
    let mut decoder = DecoderV1::new(Cursor::new(bytes));
    let msg = match Message::decode(&mut decoder) {
        Ok(msg) => msg,
        Err(_) => return FRAME_DROP, // empty or malformed
    };
    // Any remaining byte means a second message or trailing garbage.
    if decoder.read_u8().is_ok() {
        return FRAME_DROP;
    }
    match msg {
        Message::Sync(SyncMessage::SyncStep1(_)) => FRAME_SYNC_REQUEST,
        Message::Sync(SyncMessage::SyncStep2(_)) | Message::Sync(SyncMessage::Update(_)) => {
            FRAME_UPDATE
        }
        Message::Awareness(_) => FRAME_AWARENESS,
        Message::AwarenessQuery => FRAME_AWARENESS_QUERY,
        _ => FRAME_DROP, // Auth / Custom: not part of our model
    }
}

/// Merge the document-update deltas (Update / SyncStep2 payloads) carried by a
/// frame into one update, or `None` if the frame carries no document change
/// (a request, an awareness update, or a no-op handshake SyncStep2). An
/// update that fails the checks in the [module docs](self) is an error.
pub fn merged_doc_update(bytes: &[u8]) -> Result<Option<Vec<u8>>, String> {
    scan::messages(bytes)?;
    let mut decoder = DecoderV1::new(Cursor::new(bytes));
    let mut updates: Vec<Vec<u8>> = Vec::new();
    for msg in MessageReader::new(&mut decoder) {
        match msg.map_err(|e| e.to_string())? {
            Message::Sync(SyncMessage::Update(u)) | Message::Sync(SyncMessage::SyncStep2(u)) => {
                updates.push(u)
            }
            _ => {}
        }
    }
    let merged = match updates.len() {
        0 => return Ok(None),
        1 => updates.pop().unwrap(),
        _ => yrs::merge_updates_v1(&updates).map_err(|e| e.to_string())?,
    };
    let update = yrs::Update::decode_v1(&merged).map_err(|e| e.to_string())?;
    // A genuine no-op (e.g. the empty SyncStep2 in an opening handshake) carries
    // no structs, no deletes, and no dependencies. We must NOT treat a causally-
    // pending update as a no-op: such an update reports an empty
    // state_vector (its structs can't integrate yet), but it still carries
    // content and a non-empty lower bound (the deps it's waiting on). Dropping it
    // here would silently swallow an update that has to be stored: it is kept
    // as it is, and heals when what it waits on arrives.
    if update.state_vector().is_empty()
        && update.delete_set().is_empty()
        && update.state_vector_lower().is_empty()
    {
        return Ok(None);
    }
    Ok(Some(merged))
}

// An encoded state vector, checked and decoded. No bytes at all is the
// vector of a peer with nothing.
pub(crate) fn decode_sv(sv: &[u8]) -> Result<StateVector, String> {
    if sv.is_empty() {
        return Ok(StateVector::default());
    }
    scan::state_vector(sv)?;
    StateVector::decode_v1(sv).map_err(|e| e.to_string())
}

/// What `update` holds that a peer at `sv` lacks: the structs past `sv`
/// and the whole delete set (deletes don't move a state vector, so a peer
/// can be missing one at any `sv`), as Yjs's diffUpdate. Works on the
/// update's bytes, without integrating it into a doc.
pub fn diff_update(update: &[u8], sv: &[u8]) -> Result<Vec<u8>, String> {
    let sv = decode_sv(sv)?.encode_v1();
    check_update(update)?;
    yrs::diff_updates_v1(update, &sv).map_err(|e| e.to_string())
}

/// The state vector of a document stored as `update`, read from the
/// update's structs without integrating them.
pub fn state_vector_of(update: &[u8]) -> Result<Vec<u8>, String> {
    check_update(update)?;
    yrs::encode_state_vector_from_update_v1(update).map_err(|e| e.to_string())
}

/// `sv` advanced by what `updates` add contiguously after it, per client.
/// With `sv` the state vector of a stored snapshot and `updates` the log
/// since, this is the state vector of snapshot plus log without reading the
/// snapshot. It stops at a client's first missing clock, so it can be lower
/// than what the stored bytes hold (a peer then sends something twice),
/// never higher. It counts what is stored, not what a document built from
/// it has integrated: a struct still waiting on another client's missing
/// one is stored, and counted.
pub fn extend_state_vector(sv: &[u8], updates: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    let mut out = decode_sv(sv)?;
    let mut ranges: std::collections::HashMap<yrs::ClientID, Vec<std::ops::Range<u32>>> =
        std::collections::HashMap::new();
    for bytes in updates.iter().filter(|b| !b.is_empty()) {
        check_update(bytes)?;
        let update = Update::decode_v1(bytes).map_err(|e| e.to_string())?;
        for (client, rs) in update.insertions(true).iter() {
            ranges
                .entry(*client)
                .or_default()
                .extend(rs.iter().cloned());
        }
    }
    for (client, mut rs) in ranges {
        rs.sort_by_key(|r| r.start);
        let mut clock = out.get(&client);
        for r in rs {
            if r.start > clock {
                break;
            }
            clock = clock.max(r.end);
        }
        out.set_max(client, clock);
    }
    Ok(out.encode_v1())
}

#[cfg(test)]
mod tests {
    use super::*;
    use yrs::sync::Awareness;
    use yrs::updates::encoder::Encode;
    use yrs::{Doc, GetString, Map, ReadTxn, Text, Transact};

    fn text_update(content: &str) -> Vec<u8> {
        let doc = Doc::new();
        let text = doc.get_or_insert_text("content");
        text.insert(&mut doc.transact_mut(), 0, content);
        // Edition 2024 drops the transaction before `doc`, so the tail
        // expression borrows safely.
        doc.transact()
            .encode_state_as_update_v1(&yrs::StateVector::default())
    }

    fn update_frame(content: &str) -> Vec<u8> {
        Message::Sync(SyncMessage::Update(text_update(content))).encode_v1()
    }

    fn step1_frame() -> Vec<u8> {
        Message::Sync(SyncMessage::SyncStep1(yrs::StateVector::default())).encode_v1()
    }

    fn awareness_frame(client_id: u64) -> Vec<u8> {
        let mut awareness = Awareness::new(Doc::with_client_id(client_id));
        awareness
            .set_local_state(serde_json::json!({ "user": "alice" }))
            .unwrap();
        Message::Awareness(awareness.update().unwrap()).encode_v1()
    }

    #[test]
    fn classify_accepts_clean_single_messages() {
        assert_eq!(classify_message(&step1_frame()), 1);
        assert_eq!(classify_message(&update_frame("hi")), 2);
        assert_eq!(classify_message(&awareness_frame(7)), 3);
        assert_eq!(classify_message(&Message::AwarenessQuery.encode_v1()), 4);
    }

    #[test]
    fn classify_rejects_unsafe_frames() {
        assert_eq!(classify_message(b""), 0, "empty");
        assert_eq!(classify_message(&[0xff, 0xff, 0xff]), 0, "garbage");
        assert_eq!(classify_message(&[0x63, 0x63, 0x63]), 0, "unknown type");

        let mut two = update_frame("a");
        two.extend(awareness_frame(1)); // two messages packed together
        assert_eq!(classify_message(&two), 0, "multi-message");

        let mut trailing = update_frame("a");
        trailing.extend_from_slice(&[0xde, 0xad]);
        assert_eq!(classify_message(&trailing), 0, "trailing garbage");

        let frame = update_frame("hello");
        assert_eq!(classify_message(&frame[..frame.len() / 2]), 0, "truncated");
    }

    #[test]
    fn merged_doc_update_extracts_and_skips_no_ops() {
        // A document update yields a delta that reconstructs the content.
        let delta = merged_doc_update(&update_frame("hello"))
            .unwrap()
            .expect("a document update");
        let doc = Doc::new();
        doc.transact_mut()
            .apply_update(yrs::Update::decode_v1(&delta).unwrap())
            .unwrap();
        // The delta is the change itself: applying it gives the text.
        let text = doc.get_or_insert_text("content");
        assert_eq!(text.get_string(&doc.transact()), "hello");

        // A SyncStep1 request carries no document change.
        assert!(merged_doc_update(&step1_frame()).unwrap().is_none());

        // An empty SyncStep2 (no new structs) is a no-op.
        let empty = Message::Sync(SyncMessage::SyncStep2(
            Doc::new()
                .transact()
                .encode_state_as_update_v1(&yrs::StateVector::default()),
        ))
        .encode_v1();
        assert!(merged_doc_update(&empty).unwrap().is_none());
    }

    #[test]
    fn merged_doc_update_merges_multiple_updates() {
        // Two updates from different clients packed in one frame merge into one.
        let mut frame = update_frame("a");
        frame.extend(update_frame("b"));
        let merged = merged_doc_update(&frame).unwrap().expect("merged update");

        // One update that holds both: each client typed one character, and
        // a document that applies the merge has the two of them.
        let doc = Doc::new();
        doc.transact_mut()
            .apply_update(yrs::Update::decode_v1(&merged).unwrap())
            .unwrap();
        let text = doc
            .get_or_insert_text("content")
            .get_string(&doc.transact());
        assert!(text == "ab" || text == "ba", "both edits, got {text:?}");
    }

    #[test]
    fn diff_update_and_extend_state_vector_work_from_update_bytes() {
        let source = Doc::new();
        let text = source.get_or_insert_text("content");
        text.insert(&mut source.transact_mut(), 0, "abc");
        let snapshot = source
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        let snapshot_sv = source.transact().state_vector().encode_v1();
        assert_eq!(state_vector_of(&snapshot).unwrap(), snapshot_sv);

        let sv = source.transact().state_vector();
        text.insert(&mut source.transact_mut(), 3, "d");
        let first = source.transact().encode_state_as_update_v1(&sv);
        let sv = source.transact().state_vector();
        text.insert(&mut source.transact_mut(), 4, "e");
        let second = source.transact().encode_state_as_update_v1(&sv);
        let full_sv = source.transact().state_vector().encode_v1();

        // In either order the tail extends the snapshot's vector to the full one.
        for tail in [
            vec![first.clone(), second.clone()],
            vec![second.clone(), first.clone()],
        ] {
            assert_eq!(extend_state_vector(&snapshot_sv, &tail).unwrap(), full_sv);
        }
        // A tail missing its first update stops at the gap.
        assert_eq!(
            extend_state_vector(&snapshot_sv, std::slice::from_ref(&second)).unwrap(),
            snapshot_sv
        );
        assert_eq!(extend_state_vector(b"", &[]).unwrap(), vec![0]);

        // The diff for a peer at nothing is the whole snapshot; for a peer
        // holding the snapshot's structs it still carries the delete set.
        text.remove_range(&mut source.transact_mut(), 0, 1);
        let with_delete = source
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        let peer = Doc::new();
        peer.transact_mut()
            .apply_update(Update::decode_v1(&snapshot).unwrap())
            .unwrap();
        peer.transact_mut()
            .apply_update(Update::decode_v1(&first).unwrap())
            .unwrap();
        peer.transact_mut()
            .apply_update(Update::decode_v1(&second).unwrap())
            .unwrap();
        let peer_sv = peer.transact().state_vector().encode_v1();
        assert_eq!(peer_sv, full_sv, "the delete didn't move the vector");
        let diff = diff_update(&with_delete, &peer_sv).unwrap();
        peer.transact_mut()
            .apply_update(Update::decode_v1(&diff).unwrap())
            .unwrap();
        let read = |d: &Doc| d.get_or_insert_text("content").get_string(&d.transact());
        assert_eq!(read(&peer), "bcde");

        let fresh = Doc::new();
        fresh
            .transact_mut()
            .apply_update(Update::decode_v1(&diff_update(&with_delete, b"").unwrap()).unwrap())
            .unwrap();
        assert_eq!(read(&fresh), "bcde");
    }

    fn unhex(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect()
    }

    fn built_from(update: &[u8]) -> Doc {
        let doc = Doc::new();
        doc.transact_mut()
            .apply_update(Update::decode_v1(update).unwrap())
            .unwrap();
        doc
    }

    fn text_in(doc: &Doc) -> String {
        doc.get_or_insert_text("t").get_string(&doc.transact())
    }

    // Updates and frames written by JavaScript Yjs 13.6.33, with client ids
    // set so they are the same every time: rich text with a mark, an embed,
    // a delete and a character outside the basic plane; a map and an array
    // of JSON values of every kind, nested twenty deep; an XML tree and a
    // sub-document; one client's three updates, and the first and third of
    // them merged, with a gap between; a document after deletes and garbage
    // collection, and the diff for a peer that has all of it; and the
    // largest client id JavaScript can hold.
    const YJS_TEXT: &str = "01076500040101740668c3a96c6c6f84650402207781650603846509066420f09f988046650004626f6c640474727565c66504650504626f6c64046e756c6cc5650f6505267b22696d616765223a22612e706e67222c2273697a65223a7b2277223a312c2268223a327d7d0165010703";
    const YJS_JSON: &str = "010566002801016d0464656570017601016b75017601016b75017601016b75017601016b75017601016b75017601016b75017601016b75017601016b75017601016b75017601016b75017601046c656166782801016d077363616c61727301750a7e7f78797d007d477c3fc000007c5380000077017374030102032101016d0362696701010101610188660302770374776f760105746872656575017d030166010202";
    const YJS_XML: &str = "010a6700070103646f6303097061726167726170682800670005616c69676e0177046c656674070067000604006702036f6e65466703067374726f6e67027b7d866705067374726f6e67046e756c6c876700030768656164696e670700670806040067090374776f290105706167657302703106706167652d317601046d6574617601056c6162656c77036f6e6500";
    const YJS_FIRST: &str = "0101680004010174046f6e652000";
    const YJS_SECOND: &str = "010168048468030474776f2000";
    const YJS_THIRD: &str = "0101680884680705746872656500";
    const YJS_GAP: &str = "0103680004010174046f6e65200a0484680705746872656500";
    const YJS_COLLECTED: &str =
        "02016900446800057a65726f2002680001010174088468070574687265650168010008";
    const YJS_DIFF: &str = "000168010008";
    const YJS_MAX_CLIENT: &str = "0101ffffffffffffff0f0004010174036d617800";
    const YJS_STEP1: &str = "000005026905680d";
    const YJS_STEP2: &str =
        "00012302016900446800057a65726f2002680001010174088468070574687265650168010008";
    const YJS_AWARENESS: &str = "013a016801367b2275736572223a7b226e616d65223a22416461227d2c22637572736f72223a7b22616e63686f72223a312c2268656164223a357d7d";

    // The checks refuse nothing that Yjs writes. Each update passes, is
    // stored byte for byte, and builds a document.
    #[test]
    fn what_yjs_writes_passes_the_checks() {
        for (name, hex) in [
            ("text", YJS_TEXT),
            ("json", YJS_JSON),
            ("xml", YJS_XML),
            ("first", YJS_FIRST),
            ("second", YJS_SECOND),
            ("third", YJS_THIRD),
            ("gap", YJS_GAP),
            ("collected", YJS_COLLECTED),
            ("diff", YJS_DIFF),
            ("max client", YJS_MAX_CLIENT),
        ] {
            let update = unhex(hex);
            assert_eq!(check_update(&update), Ok(()), "{name}");
            for message in [
                SyncMessage::Update(update.clone()),
                SyncMessage::SyncStep2(update.clone()),
            ] {
                let frame = Message::Sync(message).encode_v1();
                assert_eq!(classify_message(&frame), FRAME_UPDATE, "{name}");
                assert_eq!(
                    merged_doc_update(&frame),
                    Ok(Some(update.clone())),
                    "{name}"
                );
            }
            // Nothing in them needs changing to build a document.
            assert_eq!(reparented(&update), Ok(None), "{name}");
            built_from(&update);
            state_vector_of(&update).unwrap();
            diff_update(&update, &[0]).unwrap();
        }
        assert_eq!(text_in(&built_from(&unhex(YJS_COLLECTED))), "zero three");
        assert_eq!(text_in(&built_from(&unhex(YJS_MAX_CLIENT))), "max");
        assert_eq!(classify_message(&unhex(YJS_STEP1)), FRAME_SYNC_REQUEST);
        assert_eq!(classify_message(&unhex(YJS_STEP2)), FRAME_UPDATE);
        assert_eq!(classify_message(&unhex(YJS_AWARENESS)), FRAME_AWARENESS);
    }

    // An update that waits on one that hasn't arrived is a document change,
    // returned exactly as it came: the third of a client's updates without
    // the second, alone and merged with the first.
    #[test]
    fn an_update_waiting_on_another_is_kept_as_it_came() {
        for hex in [YJS_THIRD, YJS_SECOND, YJS_GAP] {
            let update = unhex(hex);
            let frame = Message::Sync(SyncMessage::Update(update.clone())).encode_v1();
            assert_eq!(merged_doc_update(&frame), Ok(Some(update)));
        }
        // It heals: the three in any order are the whole text.
        let merged =
            yrs::merge_updates_v1([unhex(YJS_THIRD), unhex(YJS_FIRST), unhex(YJS_SECOND)]).unwrap();
        assert_eq!(text_in(&built_from(&merged)), "one two three");
    }

    fn var(mut n: u64, out: &mut Vec<u8>) {
        while n >= 0x80 {
            out.push(n as u8 | 0x80);
            n >>= 7;
        }
        out.push(n as u8);
    }

    // An update of one item, in the root type "t", holding arrays nested
    // `depth` deep.
    fn nested_update(depth: usize) -> Vec<u8> {
        let mut update = vec![1, 1, 1, 0, 8, 1, 1, b't', 1];
        update.extend([117, 1].repeat(depth));
        update.extend([126, 0]);
        update
    }

    // A frame that declares `count` entries and holds none: a state vector,
    // an awareness update, or an update's clients.
    fn counting_frame(kind: &str, count: u64) -> Vec<u8> {
        let mut declared = Vec::new();
        var(count, &mut declared);
        let mut frame = match kind {
            "state vector" => vec![0, 0],
            "awareness" => vec![1],
            "update" => vec![0, 2],
            _ => unreachable!(),
        };
        var(declared.len() as u64, &mut frame);
        frame.extend(declared);
        frame
    }

    // What the checks exist for, through the functions a server calls.
    // (tests/untrusted_input.rs measures what refusing these costs.)
    #[test]
    fn hostile_frames_are_refused_before_yrs_reads_them() {
        // Values nested far past the limit.
        let deep = nested_update(200_000);
        assert!(check_update(&deep).is_err());
        let frame = Message::Sync(SyncMessage::Update(deep.clone())).encode_v1();
        assert!(merged_doc_update(&frame).unwrap_err().contains("nest"));
        assert!(state_vector_of(&deep).is_err());
        assert!(diff_update(&deep, &[0]).is_err());
        assert!(extend_state_vector(&[0], std::slice::from_ref(&deep)).is_err());
        assert!(buildable_update(&deep).is_err());
        // At the limit it is an ordinary update.
        let deepest = nested_update(MAX_NESTING);
        let frame = Message::Sync(SyncMessage::Update(deepest.clone())).encode_v1();
        assert_eq!(merged_doc_update(&frame), Ok(Some(deepest.clone())));
        built_from(&deepest);

        // A count of entries with no entries behind it.
        for count in [u64::from(u32::MAX), 100_000_000] {
            assert_eq!(
                classify_message(&counting_frame("state vector", count)),
                FRAME_DROP
            );
            assert_eq!(
                classify_message(&counting_frame("awareness", count)),
                FRAME_DROP
            );
            let update = counting_frame("update", count);
            assert!(merged_doc_update(&update).unwrap_err().contains("entries"));
            // Several messages in one buffer are each checked.
            let mut several = update_frame("a");
            several.extend(counting_frame("state vector", count));
            assert!(merged_doc_update(&several).is_err());
            // A state vector passed on its own, as a client's is.
            let mut vector = Vec::new();
            var(count, &mut vector);
            assert!(diff_update(&text_update("a"), &vector).is_err());
            assert!(extend_state_vector(&vector, &[]).is_err());
        }

        // Client ids and clocks past their limits.
        let far_clock = [
            1, 1, 1, 0xf0, 0xff, 0xff, 0xff, 0x0f, 4, 1, 1, b't', 1, b'x', 0,
        ];
        assert!(check_update(&far_clock).unwrap_err().contains("clock"));
        let mut big_client = vec![1, 1];
        var(MAX_CLIENT_ID + 1, &mut big_client);
        big_client.extend([0, 4, 1, 1, b't', 1, b'x', 0]);
        assert!(check_update(&big_client).unwrap_err().contains("client id"));
        let mut awareness = vec![1];
        var(MAX_CLIENT_ID + 1, &mut awareness);
        awareness.extend([1, 2, b'{', b'}']);
        let mut frame = vec![1, awareness.len() as u8];
        frame.extend(awareness);
        assert_eq!(classify_message(&frame), FRAME_DROP);
    }

    // A block far ahead of what a client has sent is odd but allowed, up to
    // the limit: it is stored, and a document builds with it.
    #[test]
    fn a_block_far_ahead_is_kept_and_builds() {
        let ada = Doc::with_client_id(1);
        let text = ada.get_or_insert_text("t");
        text.insert(&mut ada.transact_mut(), 0, "hello");
        let honest = ada
            .transact()
            .encode_state_as_update_v1(&StateVector::default());

        for clock in [1_000u64, u64::from(MAX_CLOCK) - 2] {
            // Client 1 again, two characters at `clock`, after the "h".
            let mut far = vec![1, 1, 1];
            var(clock, &mut far);
            far.extend([0xc4, 1, 0, 1, 1, 2, b'x', b'y', 0]);
            assert_eq!(check_update(&far), Ok(()));
            let merged = crate::compaction::compact(None, &[(1, honest.clone()), (2, far)])
                .unwrap()
                .state;
            assert_eq!(text_in(&built_from(&merged)), "hxyello");
        }
    }

    // One item of text by client 66, at clock 0, inside the item `parent`.
    fn item_inside(parent: (u8, u8), content: &str) -> Vec<u8> {
        let mut update = vec![1, 1, 66, 0, 4, 0, parent.0, parent.1];
        update.push(content.len() as u8);
        update.extend(content.as_bytes());
        update.push(0);
        update
    }

    // An item that names a run of text as its parent has no place in the
    // document. Yjs collects it, and `buildable_update` reads it as Yjs
    // does.
    #[test]
    fn an_item_inside_something_that_is_no_type_is_read_as_yjs_reads_it() {
        let ada = Doc::with_client_id(1);
        ada.get_or_insert_text("t")
            .insert(&mut ada.transact_mut(), 0, "hello");
        let honest = ada
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        // The item is fine as bytes, and its parent may be an update that
        // was stored long ago, so it can't be refused when it arrives.
        let orphan = item_inside((1, 0), "xyz");
        assert_eq!(check_update(&orphan), Ok(()));
        let frame = Message::Sync(SyncMessage::Update(orphan.clone())).encode_v1();
        assert_eq!(merged_doc_update(&frame), Ok(Some(orphan.clone())));

        // Together they are what yrs returns an error for...
        let stored = yrs::merge_updates_v1([&honest, &orphan]).unwrap();
        let refused = Doc::new()
            .transact_mut()
            .apply_update(Update::decode_v1(&stored).unwrap());
        assert!(refused.is_err(), "yrs builds it now: is this still needed?");

        // ...and what Yjs 13.6.33 holds after applying the same two
        // updates, as it encodes it: the item as three collected clocks.
        // (Yjs lists them as deleted too, which a collected block already
        // is. The delete set is the last five bytes of its encoding.)
        let yjs = unhex("020142000003010100040101740568656c6c6f0142010003");
        let buildable = buildable_update(&stored).unwrap();
        assert_eq!(buildable[..buildable.len() - 1], yjs[..yjs.len() - 5]);
        let doc = built_from(&buildable);
        assert_eq!(text_in(&doc), "hello");
        // Its clocks are kept, so nothing asks for the item again.
        assert_eq!(
            state_vector_of(&buildable).unwrap(),
            state_vector_of(&stored).unwrap()
        );

        // The same anywhere inside the text, and for a longer run of it.
        for parent in [(1, 2), (1, 4)] {
            let stored = yrs::merge_updates_v1([&honest, &item_inside(parent, "four")]).unwrap();
            assert_eq!(
                text_in(&built_from(&buildable_update(&stored).unwrap())),
                "hello"
            );
        }
    }

    #[test]
    fn items_with_a_place_in_the_document_are_left_alone() {
        // A map inside a map, with a key: an item whose parent is an item.
        let doc = Doc::with_client_id(1);
        let outer = doc.get_or_insert_map("m");
        let state = {
            let mut txn = doc.transact_mut();
            let inner = outer.insert(&mut txn, "inner", yrs::MapPrelim::default());
            inner.insert(&mut txn, "k", "v");
            drop(txn);
            doc.transact()
                .encode_state_as_update_v1(&StateVector::default())
        };
        assert_eq!(reparented(&state), Ok(None));
        assert_eq!(buildable_update(&state).unwrap(), state);

        // An item whose parent hasn't arrived waits, as before.
        let waiting = item_inside((9, 0), "x");
        assert_eq!(buildable_update(&waiting).unwrap(), waiting);
        built_from(&waiting);

        // An item whose parent was deleted and collected is not this
        // function's business: yrs drops it by itself. The parent here is a
        // collected block, and then a deleted item.
        for parent in [&[0u8, 1][..], &[1, 1, 1, b't', 1]] {
            let mut update = vec![2, 1, 66, 0, 4, 0, 1, 0, 1, b'x', 1, 1, 0];
            update.extend(parent);
            update.push(0);
            assert_eq!(check_update(&update), Ok(()));
            assert_eq!(buildable_update(&update).unwrap(), update);
            built_from(&update);
        }
    }

    // What hangs off such an item goes with it, as in Yjs: yrs does that
    // part itself once the item is a collected block.
    #[test]
    fn what_depends_on_a_collected_item_still_builds() {
        let ada = Doc::with_client_id(1);
        ada.get_or_insert_text("t")
            .insert(&mut ada.transact_mut(), 0, "hello");
        let honest = ada
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        // Client 66: a map inside Ada's text (clock 0), an entry in that
        // map (clock 1), text typed after the map (clock 2), and then a
        // second item inside Ada's text, after a gap (clock 5).
        let update = [
            &[1, 5, 66, 0][..],
            &[7, 0, 1, 0, 1],
            &[0x28, 0, 66, 0, 1, b'k', 1, 119, 1, b'v'],
            &[0x84, 66, 0, 1, b'z'],
            &[10, 2],
            &[4, 0, 1, 3, 2, b'x', b'y'],
            &[0],
        ]
        .concat();
        assert_eq!(check_update(&update), Ok(()));
        let stored = yrs::merge_updates_v1([&honest, &update]).unwrap();
        let buildable = buildable_update(&stored).unwrap();
        assert_ne!(buildable, stored);
        assert_eq!(text_in(&built_from(&buildable)), "hello");
        // Doing it again changes nothing.
        assert_eq!(reparented(&buildable), Ok(None));
    }

    // Any item naming any id as its parent: a document always builds from
    // `buildable_update`, and where yrs would have built it anyway, nothing
    // is changed.
    #[test]
    fn a_document_builds_whatever_an_item_names_as_its_parent() {
        // A document with text, a map in a map, an array and a deleted
        // entry: ids of every kind to point at.
        let doc = Doc::with_client_id(1);
        let text = doc.get_or_insert_text("t");
        let map = doc.get_or_insert_map("m");
        let array = doc.get_or_insert_array("a");
        {
            let mut txn = doc.transact_mut();
            text.insert(&mut txn, 0, "hello world");
            let inner = map.insert(&mut txn, "inner", yrs::MapPrelim::default());
            inner.insert(&mut txn, "k", "v");
            map.insert(&mut txn, "gone", "x");
            map.remove(&mut txn, "gone");
            yrs::Array::push_back(&array, &mut txn, yrs::ArrayPrelim::default());
            yrs::Array::push_back(&array, &mut txn, 5.0);
        }
        let honest = doc
            .transact()
            .encode_state_as_update_v1(&StateVector::default());
        let mut ids = Vec::new();
        scan::update(&honest, |block| {
            ids.extend((0..block.len).map(|offset| (block.client, block.clock + offset)));
        })
        .unwrap();
        assert!(ids.len() > 15);

        let mut seed = 0x9e3779b97f4a7c15u64;
        let mut random = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        let (mut refused_by_yrs, mut untouched) = (0, 0);
        for _ in 0..3_000 {
            // Client 66: a few items, each inside a random id of the
            // document or of this update, or after an earlier one of them.
            let count = 1 + random(4);
            let mut update = vec![1, count as u8, 66, 0];
            let mut plain = true;
            for clock in 0..count {
                let (client, at) = if clock > 0 && random(4) == 0 {
                    (66, random(clock) as u32)
                } else {
                    ids[random(ids.len())]
                };
                // An id past everything stored: a parent still to arrive.
                let far = random(12) == 0;
                let at = if far { at + 500 } else { at };
                plain &= !far && client != 66;
                let mut id = Vec::new();
                var(client, &mut id);
                var(u64::from(at), &mut id);
                match random(5) {
                    // Text, a map, a value under a key: inside the id.
                    0 => update.extend([&[4, 0][..], &id, &[1, b'x']].concat()),
                    1 => update.extend([&[7, 0][..], &id, &[1]].concat()),
                    2 => update.extend([&[0x28, 0][..], &id, &[1, b'k', 1, 120]].concat()),
                    // Text after the id, and a deleted item inside it.
                    3 => update.extend([&[0x84][..], &id, &[1, b'x']].concat()),
                    _ => update.extend([&[1, 0][..], &id, &[1]].concat()),
                }
            }
            update.push(0);
            assert_eq!(check_update(&update), Ok(()), "{update:?}");

            let stored = yrs::merge_updates_v1([&honest, &update]).unwrap();
            let buildable = buildable_update(&stored).unwrap();
            // Ada's text is all there. (An "x" typed after one of its
            // characters is in it too: that item has a place.)
            let built = built_from(&buildable);
            assert_eq!(text_in(&built).replace('x', ""), "hello world");
            // The same clocks are held, so nothing is asked for again.
            assert_eq!(
                state_vector_of(&buildable).unwrap(),
                state_vector_of(&stored).unwrap()
            );

            let unchanged = Doc::new()
                .transact_mut()
                .apply_update(Update::decode_v1(&stored).unwrap())
                .is_ok();
            if !unchanged {
                refused_by_yrs += 1;
                assert_ne!(buildable, stored, "{update:?}");
            } else if plain {
                untouched += 1;
                assert_eq!(buildable, stored, "{update:?}");
            }
            // (With an item that waits on a parent, or one inside another
            // of these, yrs can take the update and this still collect an
            // item: one yrs has held back and would refuse once the parent
            // arrives, or one yrs drops by itself because what it is inside
            // was dropped. Either way the item was never going to show.)
        }
        // Both happen: yrs refuses most of these, and takes the rest.
        assert!(refused_by_yrs > 500, "{refused_by_yrs}");
        assert!(untouched > 100, "{untouched}");
    }
}
