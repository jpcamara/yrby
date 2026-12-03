# yrby-core

[yrby](https://github.com/jpcamara/yrby)'s rules for keeping Yjs documents on
a server, as plain Rust with no framework or transport attached. yrby stores
every change before anyone else sees it, and these are the decisions that
takes: what a client's frame is, what a joining client is missing, and how
a document's log of updates folds into a snapshot without losing anything.
They are the rules the yrby Ruby gem follows, for servers written in Rust.

## Usage

```toml
[dependencies]
yrby-core = "0.1"
```

```rust
use yrby_core::protocol::classify_message;

// 0 drops the frame, 1 is a sync request, 2 a document change, 3 presence,
// and 4 a request for everyone's presence. Each has a FRAME_ constant.
assert_eq!(classify_message(&[]), yrby_core::protocol::FRAME_DROP);
```

What a client sends is untrusted. Every function here checks the bytes it
is given before yrs decodes them, and refuses values nested too deep, counts
larger than the input could hold, and client ids and clocks out of range, so
that what a frame costs to handle is in proportion to its size. The
`protocol` module's docs have the limits. `protocol::check_update` is the
same check for an update you are about to decode with yrs yourself.

`compaction` stores a document as a snapshot plus a log, as yrby-rails does
(with [the change](https://github.com/jpcamara/yrby/pull/157) that keeps an
update past a gap in the snapshot instead of setting it aside).
A load merges them, and a compaction merges the snapshot with every row it
read and deletes exactly those rows. Both work on the encoded bytes, so an
update whose dependency hasn't arrived is kept, and heals when it does. A
yrs document can be built from what either returns: an item a client stored
that has no place in the document is read the way Yjs reads it, as collected
content (`protocol::buildable_update`).
`sync_state` and `sync_diff` answer a client's sync handshake from the stored
rows and the snapshot's stored state vector, without building the document.

## The engine

With the `engine` feature, `engine::DocumentEngine` is yrby's server loop
for any transport. A transport calls `open` when a client subscribes with a
grant, and `receive` for each message after that. The engine answers sync
requests from a `DocumentStore` (from its stored rows when the store
implements `sync_state` and `sync_diff`), and stores each change, then relays it
through a `Relay`, then acknowledges it to its sender. Nothing is kept in
memory between calls. The module's docs list what the engine leaves to the
transport, such as subscribing a client before answering its sync request.

`grant::GrantSigner` signs and verifies grants: HS256 JWTs that open one
attribute of one document for a limited time. Used as the engine's
authorizer, it opens the document whose key is the grant's subject, so the
subject has to name the attribute too (`Post/1/body`). Its secret has to be
at least 32 bytes: `GrantSigner::new` panics on a shorter one, and
`GrantSigner::try_new` returns an error instead.
