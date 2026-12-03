//! A check of encoded bytes that runs before yrs decodes them.
//!
//! What decoding costs should be bounded by the size of the input, whoever
//! wrote it. A decoder that takes the input's word for how deep its values
//! nest, how many entries it holds, or how large its ids and clocks are,
//! gives no such bound for input written to be expensive. So nothing in
//! this crate hands bytes to yrs before this module has walked them. The
//! walk reads the same layout yrs's v1 decoder reads (`Update`,
//! `StateVector`, `AwarenessUpdate` and the y-protocols envelope, as of yrs
//! 0.28) and refuses:
//!
//! - values nested deeper than [`MAX_NESTING`];
//! - a count of entries larger than the bytes left could hold;
//! - a client id above [`MAX_CLIENT_ID`], or a clock above [`MAX_CLOCK`];
//! - a number written in more bytes than its type has room for;
//! - one client listed twice in an update;
//! - an item of the legacy JSON content kind, which yrs does not write
//!   back the way it reads it.
//!
//! It is one pass over the input, with no recursion. It allocates only for
//! what it has actually read: one entry per level of nesting, up to
//! [`MAX_NESTING`], and one per client section of an update it has read. A
//! count the input declares is compared with the bytes that remain, never
//! used as a size.
//!
//! It accepts less than yrs does, never more: whatever passes here, yrs
//! reads the same way. The tests at the bottom hold the two together over
//! generated and mutated input, so a yrs release that changes the layout it
//! reads fails them.

use std::collections::HashSet;
use std::fmt;

/// How deep values may nest inside one another: arrays and maps inside a
/// value stored in a document. It is the depth yrs already allows for JSON it
/// parses (formatting attributes, embeds), and is far past what an editor
/// stores.
pub const MAX_NESTING: usize = 128;

/// The largest client id: 2^53 - 1, the largest integer JavaScript holds
/// exactly, and the limit of yrs's `ClientID`. Yjs picks ids below 2^32 and
/// yrs below 2^53.
pub const MAX_CLIENT_ID: u64 = (1 << 53) - 1;

/// The largest clock, and the furthest a block may reach: 2^31 - 1, which
/// is as far as yrs's clock arithmetic is exact. One client id would have
/// to make two billion insertions to get here.
pub const MAX_CLOCK: u32 = i32::MAX as u32;

/// Why bytes were refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The input ended inside a value.
    Truncated,
    /// A value yrs has no reading for.
    Unexpected,
    /// A number written in more bytes than its type has room for.
    Number,
    /// Text that is not UTF-8.
    Text,
    /// A block of length zero.
    EmptyBlock,
    /// Values nested deeper than [`MAX_NESTING`].
    Nesting,
    /// A count of entries larger than the bytes left could hold.
    Count,
    /// A client id above [`MAX_CLIENT_ID`].
    ClientId,
    /// A clock above [`MAX_CLOCK`].
    Clock,
    /// One client listed twice in an update.
    DuplicateClient,
    /// An item of the legacy JSON content kind.
    LegacyContent,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::Truncated => f.write_str("unexpected end of input"),
            Refusal::Unexpected => f.write_str("unexpected value"),
            Refusal::Number => f.write_str("a number is longer than its type allows"),
            Refusal::Text => f.write_str("invalid UTF-8"),
            Refusal::EmptyBlock => f.write_str("a block has no length"),
            Refusal::Nesting => write!(f, "values nest deeper than {MAX_NESTING}"),
            Refusal::Count => f.write_str("more entries declared than the input could hold"),
            Refusal::ClientId => write!(f, "a client id is above {MAX_CLIENT_ID}"),
            Refusal::Clock => write!(f, "a clock is above {MAX_CLOCK}"),
            Refusal::DuplicateClient => f.write_str("a client is listed twice"),
            Refusal::LegacyContent => f.write_str("an item has the legacy JSON content kind"),
        }
    }
}

impl From<Refusal> for String {
    fn from(refusal: Refusal) -> String {
        format!("refused before decoding: {refusal}")
    }
}

type Scan<T> = Result<T, Refusal>;

// Block and content kinds, from the low bits of a block's info byte.
const BLOCK_GC: u8 = 0;
const CONTENT_DELETED: u8 = 1;
const CONTENT_JSON: u8 = 2;
const CONTENT_BINARY: u8 = 3;
const CONTENT_STRING: u8 = 4;
const CONTENT_EMBED: u8 = 5;
const CONTENT_FORMAT: u8 = 6;
const CONTENT_TYPE: u8 = 7;
const CONTENT_ANY: u8 = 8;
const CONTENT_DOC: u8 = 9;
const BLOCK_SKIP: u8 = 10;

// How many bits a number may fill: the width yrs reads a 32-bit one into,
// and for a 64-bit one the 56 that eight bytes carry, which is past any
// client id or count this accepts.
const U32: u32 = 32;
const U64: u32 = 56;

const HAS_ORIGIN: u8 = 0b1000_0000;
const HAS_RIGHT_ORIGIN: u8 = 0b0100_0000;
const HAS_PARENT_SUB: u8 = 0b0010_0000;

/// What a block is, as far as the checks and [`crate::protocol`] care.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A gap: clocks the update does not carry.
    Skip,
    /// Collected content: only its length is left.
    Gc,
    /// An item, with the kind of its content (`CONTENT_*`).
    Item(u8),
}

impl Kind {
    /// Whether an item may name this block as its parent: a shared type, or
    /// something deleted (whose children are dropped). A string, say, is not.
    pub(crate) fn can_be_parent(self) -> bool {
        !matches!(self, Kind::Item(content) if content != CONTENT_TYPE && content != CONTENT_DELETED)
    }
}

/// One block of an update, as the walk passes it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Block {
    /// Where the block's bytes start and end in the update.
    pub start: usize,
    pub end: usize,
    pub client: u64,
    pub clock: u32,
    /// How many clocks it covers. Zero for an item with no content, which
    /// yrs drops as it reads.
    pub len: u32,
    pub kind: Kind,
    /// The item this one names as its parent, when it names one by id.
    pub parent: Option<(u64, u32)>,
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Reader { buf, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    fn u8(&mut self) -> Scan<u8> {
        let byte = *self.buf.get(self.pos).ok_or(Refusal::Truncated)?;
        self.pos += 1;
        Ok(byte)
    }

    fn bytes(&mut self, len: usize) -> Scan<&'a [u8]> {
        if len > self.remaining() {
            return Err(Refusal::Truncated);
        }
        let bytes = &self.buf[self.pos..self.pos + len];
        self.pos += len;
        Ok(bytes)
    }

    // An unsigned number of at most `bits` bits, seven to a byte with the
    // low ones first. One that runs past the width of its type is refused:
    // no encoder writes one, and readers differ on what it means.
    fn var(&mut self, bits: u32) -> Scan<u64> {
        debug_assert!(bits <= 56);
        let mut value = 0u64;
        let mut shift = 0;
        loop {
            let byte = self.u8()?;
            let part = u64::from(byte & 0x7f);
            if shift >= bits || (part << shift) >> bits != 0 {
                return Err(Refusal::Number);
            }
            value |= part << shift;
            if byte < 0x80 {
                return Ok(value);
            }
            shift += 7;
        }
    }

    fn var_u32(&mut self) -> Scan<u32> {
        self.var(U32).map(|value| value as u32)
    }

    // A signed number: a sign bit and six bits in the first byte, then seven
    // to a byte, up to sixty-two bits.
    fn skip_var_i64(&mut self) -> Scan<()> {
        let mut byte = self.u8()?;
        let mut bits = 6;
        while byte >= 0x80 {
            byte = self.u8()?;
            bits += 7;
            if bits > 62 {
                return Err(Refusal::Number);
            }
        }
        Ok(())
    }

    // A count of entries that each take at least `entry_bytes` bytes. A
    // count the remaining input could not hold is refused, so that nothing
    // downstream sizes anything by it.
    fn count(&mut self, bits: u32, entry_bytes: usize) -> Scan<usize> {
        let count = self.var(bits)?;
        if count > (self.remaining() / entry_bytes) as u64 {
            return Err(Refusal::Count);
        }
        Ok(count as usize)
    }

    fn buffer(&mut self) -> Scan<&'a [u8]> {
        let len = self.var_u32()? as usize;
        self.bytes(len)
    }

    fn string(&mut self) -> Scan<&'a str> {
        std::str::from_utf8(self.buffer()?).map_err(|_| Refusal::Text)
    }

    fn client(&mut self) -> Scan<u64> {
        let client = self.var(U64)?;
        if client > MAX_CLIENT_ID {
            return Err(Refusal::ClientId);
        }
        Ok(client)
    }

    fn clock(&mut self) -> Scan<u32> {
        let clock = self.var_u32()?;
        if clock > MAX_CLOCK {
            return Err(Refusal::Clock);
        }
        Ok(clock)
    }

    fn id(&mut self) -> Scan<(u64, u32)> {
        Ok((self.client()?, self.clock()?))
    }

    // One value of lib0's "any" encoding: a scalar, or an array or map of
    // values. The open arrays and maps are kept in a list, not on the
    // stack, and the list has a limit.
    fn any(&mut self) -> Scan<()> {
        // For each open array or map: how many values it still expects, and
        // whether each comes with a key.
        let mut open: Vec<(usize, bool)> = Vec::new();
        loop {
            if let Some((_, true)) = open.last() {
                self.string()?;
            }
            let mut opened = false;
            match self.u8()? {
                // undefined, null, false, true
                127 | 126 | 121 | 120 => {}
                125 => self.skip_var_i64()?,
                124 => {
                    self.bytes(4)?;
                }
                // a float, a 64-bit integer
                123 | 122 => {
                    self.bytes(8)?;
                }
                119 => {
                    self.string()?;
                }
                116 => {
                    self.buffer()?;
                }
                tag @ (117 | 118) => {
                    // An array's value is a byte or more; a map's entry is a
                    // key and a value, two or more.
                    let keyed = tag == 118;
                    let count = self.count(U64, if keyed { 2 } else { 1 })?;
                    if count > 0 {
                        if open.len() == MAX_NESTING {
                            return Err(Refusal::Nesting);
                        }
                        open.push((count, keyed));
                        opened = true;
                    }
                }
                _ => return Err(Refusal::Unexpected),
            }
            if opened {
                continue;
            }
            // A value is complete. So is each array or map it was the last
            // value of.
            loop {
                match open.last_mut() {
                    None => return Ok(()),
                    Some((expected, _)) => {
                        *expected -= 1;
                        if *expected > 0 {
                            break;
                        }
                        open.pop();
                    }
                }
            }
        }
    }

    // What follows the type number of a shared type's content.
    fn type_ref(&mut self) -> Scan<()> {
        match self.u8()? {
            // array, map, text, XML fragment, XML hook, XML text, sub
            // document, undefined
            0 | 1 | 2 | 4 | 5 | 6 | 9 | 15 => Ok(()),
            // An XML element, and its tag name.
            3 => self.string().map(|_| ()),
            // A weak link, which yrs reads only with its `weak` feature. Its
            // two ends are each an id, a root type's name, or nothing.
            7 => {
                let flags = self.u8()?;
                let quote = flags & 0b0000_0001 != 0;
                let start_unbounded = flags & 0b0000_1000 != 0;
                let end_unbounded = flags & 0b0001_0000 != 0;
                let parent_root = flags & 0b0010_0000 != 0;
                if start_unbounded && parent_root {
                    self.string()?;
                } else {
                    self.id()?;
                }
                if end_unbounded && parent_root {
                    self.string()?;
                } else if end_unbounded || quote {
                    self.id()?;
                }
                Ok(())
            }
            _ => Err(Refusal::Unexpected),
        }
    }

    // An item's content, by kind. Returns how many clocks it covers.
    fn content(&mut self, kind: u8) -> Scan<u32> {
        match kind {
            CONTENT_DELETED => self.var_u32(),
            // The content kind Yjs wrote before version 13 and has only read
            // since. yrs does not write it back the way it reads it, so it
            // can't be stored and merged like the others.
            CONTENT_JSON => Err(Refusal::LegacyContent),
            CONTENT_BINARY => self.buffer().map(|_| 1),
            // A string is as long as its UTF-16 form, as in JavaScript.
            CONTENT_STRING => {
                let units = self.string()?.encode_utf16().count();
                u32::try_from(units).map_err(|_| Refusal::Clock)
            }
            // JSON as text, parsed later by a parser with a depth limit of
            // its own.
            CONTENT_EMBED => self.string().map(|_| 1),
            CONTENT_FORMAT => {
                self.string()?;
                self.string().map(|_| 1)
            }
            CONTENT_TYPE => self.type_ref().map(|_| 1),
            CONTENT_ANY => {
                let count = self.count(U32, 1)?;
                for _ in 0..count {
                    self.any()?;
                }
                u32::try_from(count).map_err(|_| Refusal::Clock)
            }
            // A sub-document: its guid, then its options as a value.
            CONTENT_DOC => {
                self.string()?;
                self.any().map(|_| 1)
            }
            _ => Err(Refusal::Unexpected),
        }
    }

    fn block(&mut self, client: u64, clock: u32) -> Scan<Block> {
        let start = self.pos;
        let info = self.u8()?;
        let mut parent = None;
        let (kind, len) = if info == BLOCK_SKIP || info == BLOCK_GC {
            let len = self.var_u32()?;
            if len == 0 {
                return Err(Refusal::EmptyBlock);
            }
            let kind = if info == BLOCK_SKIP {
                Kind::Skip
            } else {
                Kind::Gc
            };
            (kind, len)
        } else {
            if info & HAS_ORIGIN != 0 {
                self.id()?;
            }
            if info & HAS_RIGHT_ORIGIN != 0 {
                self.id()?;
            }
            // An item with no neighbour to copy its parent from says what
            // its parent is: a root type by name, or an item by id.
            if info & (HAS_ORIGIN | HAS_RIGHT_ORIGIN) == 0 {
                if self.var_u32()? == 1 {
                    self.string()?;
                } else {
                    parent = Some(self.id()?);
                }
                if info & HAS_PARENT_SUB != 0 {
                    self.string()?;
                }
            }
            let content = info & 0b1111;
            (Kind::Item(content), self.content(content)?)
        };
        // The block has to end at or before the last clock yrs counts to.
        if len > MAX_CLOCK - clock {
            return Err(Refusal::Clock);
        }
        Ok(Block {
            start,
            end: self.pos,
            client,
            clock,
            len,
            kind,
            parent,
        })
    }

    fn update(&mut self, mut each: impl FnMut(&Block)) -> Scan<usize> {
        // A client's section is a block count, an id and a clock at least.
        let sections = self.count(U32, 3)?;
        // Encoders write clients from the highest id down, and in that
        // order none can repeat. Any other order is looked at again below.
        let mut clients: Vec<u64> = Vec::new();
        let mut descending = true;
        for _ in 0..sections {
            // The count of blocks comes before the section's id and clock.
            // The smallest block is two bytes.
            let blocks = self.var_u32()? as usize;
            let client = self.client()?;
            let mut clock = self.clock()?;
            if blocks > self.remaining() / 2 {
                return Err(Refusal::Count);
            }
            descending &= clients.last().is_none_or(|last| client < *last);
            clients.push(client);
            for _ in 0..blocks {
                let block = self.block(client, clock)?;
                clock += block.len;
                each(&block);
            }
        }
        // An update lists a client once, with its blocks in order. Nothing
        // downstream expects a second section for the same client.
        if !descending {
            let mut seen = HashSet::with_capacity(clients.len());
            if !clients.into_iter().all(|client| seen.insert(client)) {
                return Err(Refusal::DuplicateClient);
            }
        }
        self.delete_set()?;
        Ok(self.pos)
    }

    fn delete_set(&mut self) -> Scan<()> {
        // Per client: an id, a count of ranges, and the ranges.
        let clients = self.count(U32, 2)?;
        for _ in 0..clients {
            self.client()?;
            let ranges = self.count(U32, 2)?;
            for _ in 0..ranges {
                let clock = self.clock()?;
                let len = self.var_u32()?;
                if len > MAX_CLOCK - clock {
                    return Err(Refusal::Clock);
                }
            }
        }
        Ok(())
    }

    fn state_vector(&mut self) -> Scan<()> {
        let clients = self.count(U32, 2)?;
        for _ in 0..clients {
            self.id()?;
        }
        Ok(())
    }

    fn awareness(&mut self) -> Scan<()> {
        // Per client: an id, a clock of its own kind (a counter of presence
        // changes, not a document clock), and its state as JSON text.
        let clients = self.count(U64, 3)?;
        for _ in 0..clients {
            self.client()?;
            self.var_u32()?;
            self.string()?;
        }
        Ok(())
    }

    // A message's tag, which yrs reads as a number and requires to fit a byte.
    fn tag(&mut self) -> Scan<u8> {
        u8::try_from(self.var_u32()?).map_err(|_| Refusal::Number)
    }

    // One y-protocols message. The parts yrs decodes as it reads the message
    // (a state vector, an awareness update) are checked; a document update
    // is returned as it is, for the caller to check before decoding it.
    fn message(&mut self) -> Scan<Option<&'a [u8]>> {
        match self.tag()? {
            // Sync: a state vector (step 1), or an update (step 2, update).
            0 => match self.tag()? {
                0 => {
                    Reader::new(self.buffer()?).state_vector()?;
                    Ok(None)
                }
                1 | 2 => Ok(Some(self.buffer()?)),
                _ => Err(Refusal::Unexpected),
            },
            // Awareness.
            1 => {
                Reader::new(self.buffer()?).awareness()?;
                Ok(None)
            }
            // Auth: a reason follows a refusal.
            2 => {
                if self.tag()? == 0 {
                    self.string()?;
                }
                Ok(None)
            }
            // A query for everyone's awareness: the tag is all of it.
            3 => Ok(None),
            // Anything else is a custom message: a tag and a buffer.
            _ => {
                self.buffer()?;
                Ok(None)
            }
        }
    }
}

/// Check an encoded update (v1), passing each of its blocks to `each`.
/// Returns how many bytes the update takes. Any after it are not looked at,
/// as yrs does not look at them.
pub(crate) fn update(bytes: &[u8], each: impl FnMut(&Block)) -> Scan<usize> {
    Reader::new(bytes).update(each)
}

/// Check an encoded state vector (v1).
pub(crate) fn state_vector(bytes: &[u8]) -> Scan<()> {
    Reader::new(bytes).state_vector()
}

/// Check a frame that has to be exactly one y-protocols message.
pub(crate) fn message(bytes: &[u8]) -> Scan<()> {
    let mut reader = Reader::new(bytes);
    reader.message()?;
    if reader.remaining() > 0 {
        return Err(Refusal::Unexpected);
    }
    Ok(())
}

/// Check a frame of any number of y-protocols messages, and every document
/// update they carry. As yrs's reader does, it stops without complaint at a
/// message the input ends inside.
pub(crate) fn messages(bytes: &[u8]) -> Scan<()> {
    let mut reader = Reader::new(bytes);
    loop {
        match reader.message() {
            Ok(Some(payload)) => {
                update(payload, |_| {})?;
            }
            Ok(None) => {}
            Err(Refusal::Truncated) => return Ok(()),
            Err(refusal) => return Err(refusal),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;
    use yrs::encoding::read::{Cursor, Error};
    use yrs::sync::{Awareness, Message, SyncMessage};
    use yrs::types::Attrs;
    use yrs::updates::decoder::{Decode, Decoder, DecoderV1};
    use yrs::updates::encoder::Encode;
    use yrs::{
        Any, Array, Doc, Map, ReadTxn, StateVector, Text, Transact, Update, Xml, XmlElementPrelim,
        XmlFragment, XmlTextPrelim,
    };

    fn var(mut n: u64, out: &mut Vec<u8>) {
        while n >= 0x80 {
            out.push(n as u8 | 0x80);
            n >>= 7;
        }
        out.push(n as u8);
    }

    fn bytes(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }

    fn number(n: u64) -> Vec<u8> {
        let mut out = Vec::new();
        var(n, &mut out);
        out
    }

    fn check(update: &[u8]) -> Scan<usize> {
        super::update(update, |_| {})
    }

    // What yrs makes of an update: how many bytes it read, or its error.
    fn yrs_reads(update: &[u8]) -> Result<usize, Error> {
        let mut decoder = DecoderV1::new(Cursor::new(update));
        Update::decode(&mut decoder)?;
        Ok(update.len() - decoder.read_to_end()?.len())
    }

    // An update of one item, in the root type "t", holding one value.
    fn item_holding(value: &[u8]) -> Vec<u8> {
        bytes(&[&[1, 1, 1, 0, CONTENT_ANY, 1, 1, b't', 1], value, &[0]])
    }

    // An update of one block for `client` at `clock`, and no deletes.
    fn one_block(client: u64, clock: u64, block: &[u8]) -> Vec<u8> {
        bytes(&[&[1, 1], &number(client), &number(clock), block, &[0]])
    }

    // `levels` arrays (or maps), each holding the next, around a null.
    fn nested(levels: usize, keyed: bool) -> Vec<u8> {
        let level: &[u8] = if keyed { &[118, 1, 1, b'k'] } else { &[117, 1] };
        let mut value = level.repeat(levels);
        value.push(126);
        value
    }

    const STRING: &[u8] = &[CONTENT_STRING, 1, 1, b't', 1, b'x'];

    #[test]
    fn nesting_has_a_limit() {
        for keyed in [false, true] {
            // At the limit yrs decodes it, with stack to spare.
            let deepest = item_holding(&nested(MAX_NESTING, keyed));
            assert_eq!(check(&deepest), Ok(deepest.len()));
            assert_eq!(yrs_reads(&deepest).unwrap(), deepest.len());

            // One level more is refused, and so is any depth. The check
            // itself doesn't recurse.
            let too_deep = item_holding(&nested(MAX_NESTING + 1, keyed));
            assert_eq!(check(&too_deep), Err(Refusal::Nesting));
            let far_too_deep = item_holding(&nested(1_000_000, keyed));
            assert_eq!(check(&far_too_deep), Err(Refusal::Nesting));
        }
        // A sub-document's options are a value too.
        let options = bytes(&[&[CONTENT_DOC, 1, 1, b't', 0], &nested(100_000, true)]);
        assert_eq!(check(&one_block(1, 0, &options)), Err(Refusal::Nesting));

        // Depth is what is open at once. Any number of values side by side
        // is one level, and a deep value after a deep value starts again.
        let wide = bytes(&[&[117], &number(10_000), &[117, 0].repeat(10_000)]);
        assert!(check(&item_holding(&wide)).is_ok());
        let again = bytes(&[
            &[117, 3],
            &nested(MAX_NESTING - 1, false),
            &nested(MAX_NESTING - 1, true),
            &nested(MAX_NESTING - 1, false),
        ]);
        let again = item_holding(&again);
        assert_eq!(check(&again), Ok(again.len()));
        assert_eq!(yrs_reads(&again).unwrap(), again.len());
    }

    #[test]
    fn a_count_larger_than_the_input_is_refused() {
        // Everywhere a count is declared, with what comes before it.
        let before_a_count: [(&str, Vec<u8>); 8] = [
            ("clients of an update", vec![]),
            ("blocks of a client", vec![1]),
            (
                "values of an item",
                vec![1, 1, 1, 0, CONTENT_ANY, 1, 1, b't'],
            ),
            (
                "values of an array",
                vec![1, 1, 1, 0, CONTENT_ANY, 1, 1, b't', 1, 117],
            ),
            (
                "entries of a map",
                vec![1, 1, 1, 0, CONTENT_ANY, 1, 1, b't', 1, 118],
            ),
            ("clients of a delete set", vec![0]),
            ("ranges of a deleted client", vec![0, 1, 1]),
            (
                "options of a sub-document",
                vec![1, 1, 1, 0, CONTENT_DOC, 1, 1, b't', 0, 118],
            ),
        ];
        for (what, before) in before_a_count {
            for count in [u64::from(u32::MAX), 100_000_000, 1_000] {
                // The count, and then less than a count of that size needs.
                let mut update = bytes(&[&before, &number(count)]);
                // "blocks of a client" is followed by the client and clock.
                update.extend([1, 0, 0, 0, 0, 0]);
                assert_eq!(check(&update), Err(Refusal::Count), "{what}: {count}");
            }
        }
        for count in [u64::from(u32::MAX), 100_000_000, 1_000] {
            let vector = bytes(&[&number(count), &[1, 0]]);
            assert_eq!(state_vector(&vector), Err(Refusal::Count));
            let presence = bytes(&[&number(count), &[1, 0, 0]]);
            assert_eq!(
                Reader::new(&presence).awareness(),
                Err(Refusal::Count),
                "{count}"
            );
            // And inside the frames that carry them.
            let step1 = bytes(&[&[0, 0], &number(vector.len() as u64), &vector]);
            assert_eq!(message(&step1), Err(Refusal::Count));
            let awareness = bytes(&[&[1], &number(presence.len() as u64), &presence]);
            assert_eq!(message(&awareness), Err(Refusal::Count));
        }
        // A count the input does hold is fine, however large.
        let nulls = bytes(&[&[117], &number(50_000), &[126].repeat(50_000)]);
        let update = item_holding(&nulls);
        assert_eq!(check(&update), Ok(update.len()));
        assert_eq!(yrs_reads(&update).unwrap(), update.len());
    }

    #[test]
    fn client_ids_have_a_limit() {
        let item_after = |id: &[u8]| bytes(&[&[HAS_ORIGIN | CONTENT_STRING], id, &[1, b'x']]);
        let item_inside = |id: &[u8]| bytes(&[&[CONTENT_STRING, 0], id, &[1, b'x']]);
        for (client, expected) in [
            (MAX_CLIENT_ID, None),
            (MAX_CLIENT_ID + 1, Some(Refusal::ClientId)),
            (u64::from(u32::MAX) << 24, Some(Refusal::ClientId)),
        ] {
            let id = bytes(&[&number(client), &[0]]);
            let updates = [
                ("a block's client", one_block(client, 0, STRING)),
                ("an origin", one_block(1, 0, &item_after(&id))),
                ("a parent", one_block(1, 0, &item_inside(&id))),
                ("a deleted client", bytes(&[&[0, 1], &number(client), &[0]])),
            ];
            for (what, update) in updates {
                assert_eq!(check(&update).err(), expected, "{what}: {client}");
                if expected.is_none() {
                    assert_eq!(yrs_reads(&update).unwrap(), update.len(), "{what}");
                }
            }
            let vector = bytes(&[&[1], &id]);
            assert_eq!(state_vector(&vector).err(), expected);
            let presence = bytes(&[&[1], &id, &[2, b'{', b'}']]);
            assert_eq!(Reader::new(&presence).awareness().err(), expected);
        }
    }

    #[test]
    fn clocks_have_a_limit() {
        let max = u64::from(MAX_CLOCK);
        let gc = |len: u64| bytes(&[&[BLOCK_GC], &number(len)]);
        // A block may end at the last clock, and not past it.
        assert!(check(&one_block(1, max - 1, &gc(1))).is_ok());
        assert_eq!(check(&one_block(1, max, &gc(1))), Err(Refusal::Clock));
        assert_eq!(check(&one_block(1, 0, &gc(max + 1))), Err(Refusal::Clock));
        assert_eq!(check(&one_block(1, max + 1, &gc(1))), Err(Refusal::Clock));
        assert_eq!(
            check(&one_block(1, u64::from(u32::MAX), &gc(1))),
            Err(Refusal::Clock)
        );
        // Blocks add up: the second of these starts where the first ends.
        let two = bytes(&[&[1, 2, 1], &number(max - 2), &gc(1), STRING, &[0]]);
        assert!(check(&two).is_ok());
        let two = bytes(&[&[1, 2, 1], &number(max - 1), &gc(1), STRING, &[0]]);
        assert_eq!(check(&two), Err(Refusal::Clock));
        // Text counts as JavaScript counts it: two for a character outside
        // the basic plane.
        let emoji = bytes(&[&[CONTENT_STRING, 1, 1, b't', 4], "😀".as_bytes()]);
        assert!(check(&one_block(1, max - 2, &emoji)).is_ok());
        assert_eq!(check(&one_block(1, max - 1, &emoji)), Err(Refusal::Clock));

        // Ids that point at a clock, and deleted ranges.
        let origin = |clock: u64| {
            let id = bytes(&[&[1], &number(clock)]);
            one_block(
                2,
                0,
                &bytes(&[&[HAS_ORIGIN | CONTENT_STRING], &id, &[1, b'x']]),
            )
        };
        assert!(check(&origin(max)).is_ok());
        assert_eq!(check(&origin(max + 1)), Err(Refusal::Clock));
        let deleted = |clock: u64, len: u64| bytes(&[&[0, 1, 1, 1], &number(clock), &number(len)]);
        assert!(check(&deleted(max - 5, 5)).is_ok());
        assert_eq!(check(&deleted(max - 5, 6)), Err(Refusal::Clock));
        assert_eq!(check(&deleted(1, u64::from(u32::MAX))), Err(Refusal::Clock));
        let vector = |clock: u64| bytes(&[&[1, 1], &number(clock)]);
        assert!(state_vector(&vector(max)).is_ok());
        assert_eq!(state_vector(&vector(max + 1)), Err(Refusal::Clock));
    }

    #[test]
    fn a_number_longer_than_its_type_is_refused() {
        // Zero, written in six bytes where a 32-bit number has five.
        let long_zero: &[u8] = &[0x80, 0x80, 0x80, 0x80, 0x80, 0];
        assert_eq!(
            check(&bytes(&[&[1, 1, 1], long_zero, STRING, &[0]])),
            Err(Refusal::Number)
        );
        // 2^32, one more than 32 bits hold.
        assert_eq!(check(&one_block(1, 1 << 32, STRING)), Err(Refusal::Number));
        // A client id in nine bytes.
        let long_client: &[u8] = &[0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0];
        assert_eq!(
            check(&bytes(&[&[1, 1], long_client, &[0], STRING, &[0]])),
            Err(Refusal::Number)
        );
        // An integer value in eleven bytes.
        let long_integer = bytes(&[&[125], &[0x80].repeat(10), &[0]]);
        assert_eq!(check(&item_holding(&long_integer)), Err(Refusal::Number));
        // The same numbers at full width are fine, and yrs reads them alike.
        let full = bytes(&[&[125], &[0xff].repeat(8), &[0x3f]]);
        let update = item_holding(&full);
        assert_eq!(check(&update), Ok(update.len()));
        assert_eq!(yrs_reads(&update).unwrap(), update.len());
        // A message's tag has to fit a byte.
        assert_eq!(message(&[0x80, 0x02]), Err(Refusal::Number));
    }

    #[test]
    fn a_client_listed_twice_is_refused() {
        let section = |client: u8| bytes(&[&[1, client, 0], STRING]);
        let update = |clients: &[u8]| {
            let sections: Vec<u8> = clients.iter().flat_map(|c| section(*c)).collect();
            bytes(&[&[clients.len() as u8], &sections, &[0]])
        };
        assert_eq!(check(&update(&[5, 5])), Err(Refusal::DuplicateClient));
        assert_eq!(check(&update(&[9, 5, 9])), Err(Refusal::DuplicateClient));
        assert_eq!(check(&update(&[5, 9, 5])), Err(Refusal::DuplicateClient));
        // Clients in any order are fine: only encoders agree on one.
        for order in [&[9, 5, 3][..], &[3, 5, 9], &[5, 9, 3]] {
            let update = update(order);
            assert_eq!(check(&update), Ok(update.len()));
            assert_eq!(yrs_reads(&update).unwrap(), update.len());
        }
    }

    // A small generator, so the tests below are the same on every run.
    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    fn state(doc: &Doc) -> Vec<u8> {
        doc.transact()
            .encode_state_as_update_v1(&StateVector::default())
    }

    // Documents with every kind of content yrs writes, as whole states and
    // as the updates that built them.
    fn written_by_yrs() -> Vec<Vec<u8>> {
        let mut updates = Vec::new();
        let mut random = Random(0x9e3779b97f4a7c15);

        // Text: plain, formatted, embeds, deletes.
        let doc = Doc::with_client_id(7);
        let text = doc.get_or_insert_text("t");
        let wide = doc.get_or_insert_text("wide");
        for round in 0..60 {
            let mut txn = doc.transact_mut();
            let len = text.len(&txn);
            let at = random.below(len as usize + 1) as u32;
            match round % 6 {
                0 => text.insert(&mut txn, at, ["ab", "c", " "][round % 3]),
                1 => wide.push(&mut txn, ["é", "日本", "😀"][round % 3]),
                2 => {
                    let bold = Attrs::from([(Arc::from("bold"), Any::Bool(true))]);
                    text.insert_with_attributes(&mut txn, at, "bold", bold)
                }
                3 => {
                    let image = HashMap::from([("src".to_string(), Any::from("a.png"))]);
                    text.insert_embed(&mut txn, at, Any::from(image));
                }
                4 if len > 2 => text.remove_range(&mut txn, at.min(len - 2), 2),
                _ => text.push(&mut txn, "."),
            }
            updates.push(txn.encode_update_v1());
        }
        updates.push(state(&doc));

        // Maps and arrays of values, nested, and shared types inside them.
        let doc = Doc::with_client_id(8);
        let map = doc.get_or_insert_map("m");
        let array = doc.get_or_insert_array("a");
        let mut value = Any::Null;
        for level in 0..40 {
            value = if level % 2 == 0 {
                Any::from(vec![value, Any::from(level as f64)])
            } else {
                Any::from(HashMap::from([("k".to_string(), value)]))
            };
        }
        for round in 0..40 {
            let mut txn = doc.transact_mut();
            match round % 8 {
                0 => {
                    map.insert(&mut txn, "deep", value.clone());
                }
                1 => {
                    let scalars = vec![
                        Any::Null,
                        Any::Undefined,
                        Any::Bool(true),
                        Any::from(1.5),
                        Any::Number(yrs::any::Number::Int(-(1 << 60))),
                        Any::from("s"),
                        Any::Buffer(Arc::from([1u8, 2, 3])),
                    ];
                    array.push_back(&mut txn, Any::from(scalars));
                }
                2 => {
                    map.insert(&mut txn, format!("k{round}"), round as f64);
                }
                3 => {
                    let inner = map.insert(&mut txn, "text", yrs::TextPrelim::new("inner"));
                    inner.push(&mut txn, " more");
                }
                4 => {
                    map.insert(&mut txn, "sub", Doc::new());
                }
                5 if array.len(&txn) > 0 => array.remove(&mut txn, 0),
                6 => {
                    map.remove(&mut txn, "deep");
                }
                _ => {
                    array.push_back(&mut txn, vec![Any::from(round as f64)]);
                }
            }
            updates.push(txn.encode_update_v1());
        }
        updates.push(state(&doc));

        // An XML tree.
        let doc = Doc::with_client_id(9);
        let fragment = doc.get_or_insert_xml_fragment("x");
        for round in 0..20 {
            let mut txn = doc.transact_mut();
            let paragraph = fragment.push_back(&mut txn, XmlElementPrelim::empty("p"));
            paragraph.insert_attribute(&mut txn, "level", round.to_string());
            let inner = paragraph.push_back(&mut txn, XmlTextPrelim::new("text"));
            inner.push(&mut txn, " and more");
            if round % 5 == 4 {
                fragment.remove(&mut txn, 0);
            }
            updates.push(txn.encode_update_v1());
        }
        updates.push(state(&doc));

        // Two clients, and merges of their updates with some left out, so
        // that what is merged has gaps and waits on what is missing.
        let ada = Doc::with_client_id(21);
        let bo = Doc::with_client_id(22);
        let mut log = Vec::new();
        for round in 0..40 {
            let doc = if round % 3 == 0 { &bo } else { &ada };
            let text = doc.get_or_insert_text("t");
            let update = {
                let mut txn = doc.transact_mut();
                let len = text.len(&txn);
                if round % 7 == 6 && len > 1 {
                    text.remove_range(&mut txn, 0, 1);
                } else {
                    text.insert(&mut txn, random.below(len as usize + 1) as u32, "w ");
                }
                txn.encode_update_v1()
            };
            let other = if round % 3 == 0 { &ada } else { &bo };
            if round % 4 != 1 {
                other
                    .transact_mut()
                    .apply_update(Update::decode_v1(&update).unwrap())
                    .unwrap();
            }
            log.push(update);
        }
        let every_other: Vec<&Vec<u8>> = log.iter().step_by(2).collect();
        updates.push(yrs::merge_updates_v1(every_other).unwrap());
        let thirds: Vec<&Vec<u8>> = log.iter().skip(1).step_by(3).collect();
        updates.push(yrs::merge_updates_v1(thirds).unwrap());
        updates.push(yrs::merge_updates_v1(&log).unwrap());
        updates.push(state(&ada));
        updates.push(state(&bo));
        updates.extend(log);

        // Kinds of block no yrs call above writes, by hand: collected
        // content, a gap, a deleted item, binary, a formatting mark, a
        // shared type of every kind, an item inside one by id with a map
        // key, a sub-document with options, and a delete set.
        updates.push(bytes(&[
            &[1, 16, 30, 0],
            &[BLOCK_GC, 3],
            &[BLOCK_SKIP, 2],
            &[CONTENT_DELETED, 1, 1, b't', 4],
            &[CONTENT_BINARY, 1, 1, b't', 3, 1, 2, 3],
            &[
                CONTENT_FORMAT,
                1,
                1,
                b't',
                1,
                b'b',
                4,
                b't',
                b'r',
                b'u',
                b'e',
            ],
            &[CONTENT_TYPE, 1, 1, b'm', 1],
            &[CONTENT_ANY | HAS_PARENT_SUB, 0, 30, 11, 1, b'k', 1, 120],
            &[CONTENT_TYPE, 1, 1, b'a', 0],
            &[CONTENT_TYPE, 1, 1, b'a', 2],
            &[CONTENT_TYPE, 1, 1, b'a', 3, 1, b'p'],
            &[CONTENT_TYPE, 1, 1, b'a', 4],
            &[CONTENT_TYPE, 1, 1, b'a', 5],
            &[CONTENT_TYPE, 1, 1, b'a', 6],
            &[CONTENT_TYPE, 1, 1, b'a', 9],
            &[CONTENT_TYPE, 1, 1, b'a', 15],
            &[CONTENT_DOC, 1, 1, b'a', 1, b'g', 118, 2],
            &[
                2, b'g', b'c', 121, 8, b'a', b'u', b't', b'o', b'L', b'o', b'a', b'd', 120,
            ],
            &[1, 30, 1, 5, 4],
        ]));
        updates
    }

    #[test]
    fn reads_what_yrs_writes() {
        let updates = written_by_yrs();
        assert!(updates.len() > 150);
        for update in &updates {
            assert_eq!(check(update), Ok(update.len()));
        }
        // And the frames around them.
        let doc = Doc::with_client_id(7);
        doc.get_or_insert_text("t")
            .push(&mut doc.transact_mut(), "hi");
        let mut awareness = Awareness::new(doc.clone());
        awareness.set_local_state("{\"user\":\"ada\"}").unwrap();
        let frames = [
            Message::Sync(SyncMessage::SyncStep1(doc.transact().state_vector())).encode_v1(),
            Message::Sync(SyncMessage::SyncStep2(state(&doc))).encode_v1(),
            Message::Sync(SyncMessage::Update(state(&doc))).encode_v1(),
            Message::Awareness(awareness.update().unwrap()).encode_v1(),
            Message::AwarenessQuery.encode_v1(),
            Message::Auth(Some("no".into())).encode_v1(),
            Message::Auth(None).encode_v1(),
            Message::Custom(9, vec![1, 2, 3]).encode_v1(),
        ];
        for frame in &frames {
            assert_eq!(message(frame), Ok(()));
            assert_eq!(messages(frame), Ok(()));
        }
        // Several in one buffer, and a last one the buffer ends inside.
        let mut several = frames.concat();
        assert_eq!(messages(&several), Ok(()));
        assert_eq!(message(&several), Err(Refusal::Unexpected));
        several.extend([0, 2, 50, 1, 1]);
        assert_eq!(messages(&several), Ok(()));
    }

    // An item of the legacy JSON content kind is refused, however many
    // strings follow its count.
    #[test]
    fn the_legacy_json_content_is_refused() {
        for strings in 0..4 {
            let item = bytes(&[&[CONTENT_JSON, 1, 1, b't', 1], &[1, b'1'].repeat(strings)]);
            assert_eq!(
                check(&one_block(1, 0, &item)),
                Err(Refusal::LegacyContent),
                "{strings}"
            );
        }
    }

    // yrs reads a weak link only when built with its `weak` feature, which
    // an application can turn on for every crate that uses yrs. The check
    // reads one either way, so a build with the feature is as covered as
    // one without.
    #[test]
    fn reads_a_weak_link() {
        let link = |flags: u8, ends: &[u8]| {
            one_block(1, 0, &bytes(&[&[CONTENT_TYPE, 1, 1, b'm', 7, flags], ends]))
        };
        // One element: an id. A range: two ids. From the start or to the
        // end of a root type: its name.
        for update in [
            link(0b00_0000, &[2, 5]),
            link(0b00_0001, &[2, 5, 2, 9]),
            link(0b01_1001, &[2, 5, 2, 9]),
            link(0b11_1001, &[1, b't', 1, b't']),
            link(0b10_1001, &[1, b't', 2, 9]),
        ] {
            assert_eq!(check(&update), Ok(update.len()));
        }
        // Its ids are held to the same limits.
        let far = bytes(&[&[2], &number(u64::from(MAX_CLOCK) + 1)]);
        assert_eq!(check(&link(0, &far)), Err(Refusal::Clock));
        // Without the feature yrs stops at the link, and with it reads on.
        assert!(matches!(
            yrs_reads(&link(0, &[2, 5])),
            Err(Error::UnexpectedValue) | Ok(_)
        ));
    }

    fn mutate(random: &mut Random, input: &[u8]) -> Vec<u8> {
        let mut out = input.to_vec();
        for _ in 0..=random.below(3) {
            if out.is_empty() {
                break;
            }
            let at = random.below(out.len());
            match random.below(8) {
                0 => out[at] = random.next() as u8,
                1 => out[at] ^= 1 << random.below(8),
                2 => out[at] = [0, 1, 0x7f, 0x80, 0xff][random.below(5)],
                3 => out.insert(at, random.next() as u8),
                4 => {
                    out.remove(at);
                }
                5 => out.truncate(at),
                // A count or a clock turned into a very large number.
                6 => {
                    out.splice(at..=at, [0xff, 0xff, 0xff, 0xff, 0x0f]);
                }
                // A piece of the input repeated.
                _ => {
                    let end = (at + 1 + random.below(12)).min(out.len());
                    let piece = out[at..end].to_vec();
                    out.splice(at..at, piece);
                }
            }
        }
        out
    }

    // The check and yrs, held together over input that is nearly right.
    //
    // Whatever the check passes, yrs reads to the same byte, and every
    // function of this crate then handles without a panic, in a build with
    // overflow checks on. What the check calls malformed, yrs calls an error
    // too, so the check refuses nothing yrs could have read except by a
    // limit: depth, counts, client ids, clocks, long numbers, a repeated
    // client, the legacy content kind. What a limit refuses is not handed to
    // yrs here.
    #[test]
    fn agrees_with_yrs_on_mutated_input() {
        let seeds = written_by_yrs();
        let mut random = Random(0x2545f4914f6cdd1d);
        let (mut passed, mut malformed, mut limited) = (0, 0, 0);
        for round in 0..40_000 {
            let seed = &seeds[random.below(seeds.len())];
            if seed.len() > 2_000 && round % 20 != 0 {
                continue;
            }
            let input = mutate(&mut random, seed);
            match check(&input) {
                Ok(len) => {
                    passed += 1;
                    match yrs_reads(&input) {
                        Ok(read) => assert_eq!(read, len, "{input:?}"),
                        // yrs parses the JSON of an embed, which the check
                        // leaves to it, and has no weak links without its
                        // `weak` feature.
                        Err(Error::InvalidJSON(_) | Error::UnexpectedValue) => continue,
                        Err(error) => {
                            panic!("yrs refused what the check passed: {error} {input:?}")
                        }
                    }
                    handled_without_panic(&input, seed);
                }
                Err(
                    Refusal::Truncated | Refusal::Unexpected | Refusal::Text | Refusal::EmptyBlock,
                ) => {
                    malformed += 1;
                    assert!(yrs_reads(&input).is_err(), "{input:?}");
                }
                Err(_) => limited += 1,
            }
        }
        // The mutations reach all three.
        assert!(passed > 1_000, "{passed}");
        assert!(malformed > 1_000, "{malformed}");
        assert!(limited > 1_000, "{limited}");
    }

    // Everything this crate does with an update that passed the check.
    fn handled_without_panic(update: &[u8], seed: &[u8]) {
        use crate::{compaction, protocol};
        protocol::state_vector_of(update).unwrap();
        protocol::diff_update(update, &protocol::state_vector_of(seed).unwrap()).unwrap();
        protocol::extend_state_vector(&[0], &[seed.to_vec(), update.to_vec()]).unwrap();
        let rows = [(1, seed.to_vec()), (2, update.to_vec())];
        let compacted = compaction::compact(None, &rows).unwrap();
        compaction::sync_diff(Some(&compacted.state), &[update.to_vec()], &[0]).unwrap();
        // And a document builds from what was stored.
        for state in [compacted.state, protocol::buildable_update(update).unwrap()] {
            let doc = Doc::new();
            doc.transact_mut()
                .apply_update(Update::decode_v1(&state).unwrap())
                .unwrap_or_else(|error| panic!("{error}: {update:?}"));
        }
    }

    // Frames, the same way: what the check passes as one message, yrs reads
    // as one message.
    #[test]
    fn agrees_with_yrs_on_mutated_frames() {
        let doc = Doc::with_client_id(7);
        doc.get_or_insert_text("t")
            .push(&mut doc.transact_mut(), "hi");
        let mut awareness = Awareness::new(doc.clone());
        awareness.set_local_state("{\"user\":\"ada\"}").unwrap();
        let seeds = [
            Message::Sync(SyncMessage::SyncStep1(doc.transact().state_vector())).encode_v1(),
            Message::Sync(SyncMessage::SyncStep2(state(&doc))).encode_v1(),
            Message::Awareness(awareness.update().unwrap()).encode_v1(),
            Message::Auth(Some("no".into())).encode_v1(),
            Message::Custom(9, vec![1, 2, 3]).encode_v1(),
        ];
        let one_message = |frame: &[u8]| {
            let mut decoder = DecoderV1::new(Cursor::new(frame));
            Message::decode(&mut decoder).is_ok() && decoder.read_to_end().unwrap().is_empty()
        };
        let mut random = Random(0x9e3779b97f4a7c15);
        let (mut passed, mut malformed) = (0, 0);
        for _ in 0..20_000 {
            let seed = &seeds[random.below(seeds.len())];
            let input = mutate(&mut random, seed);
            match message(&input) {
                Ok(()) => {
                    passed += 1;
                    assert!(one_message(&input), "{input:?}");
                }
                Err(
                    Refusal::Truncated | Refusal::Unexpected | Refusal::Text | Refusal::EmptyBlock,
                ) => {
                    malformed += 1;
                    assert!(!one_message(&input), "{input:?}");
                }
                Err(_) => {}
            }
        }
        assert!(passed > 1_000, "{passed}");
        assert!(malformed > 1_000, "{malformed}");
    }
}
