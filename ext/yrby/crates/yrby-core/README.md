# yrby-core

[yrby](https://github.com/jpcamara/yrby)'s rules for keeping Yjs documents on
a server, as plain Rust with no framework or transport attached. yrby stores
every change before anyone else sees it, and these are the decisions that
takes: what a client's frame is, what a joining client is missing, and how
a document's log of updates folds into a snapshot without losing anything.
They are the same rules the yrby Ruby gem follows, for servers written in
Rust.

## Usage

```toml
[dependencies]
yrby-core = "0.1"
```

```rust
use yrby_core::protocol::classify_message;

// 0 drops the frame; 1 is a sync request; 2 a document change; 3 presence.
assert_eq!(classify_message(&[]), 0);
```

`compaction` stores a document as a snapshot plus a log, as yrby-rails does.
A load merges them, and a compaction merges the snapshot with every row it
read and deletes exactly those rows. Both work on the encoded bytes, so an
update whose dependency hasn't arrived is kept, and heals when it does.
`sync_state` and `sync_diff` answer a client's sync handshake from the stored
rows and the snapshot's stored state vector, without building the document.

## The engine

With the `engine` feature, `engine::DocumentEngine` is yrby's server loop
for any transport. A transport calls `open` when a client subscribes with a
grant, and `receive` for each message after that. The engine answers sync
requests from a `DocumentStore` (from its stored rows when the store
implements `sync_state` and `sync_diff`), and stores each change, then relays it
through a `Relay`, then acknowledges it to its sender. Nothing is kept in
memory between calls.

`grant::GrantSigner` signs and verifies grants: HS256 JWTs that open one
attribute of one document for a limited time.

[`yrby-anycable`](https://github.com/jpcamara/yrby/tree/main/crates/yrby-anycable)
runs the engine behind anycable-go.
