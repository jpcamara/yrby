//! yrby's sync and storage rules for Yjs documents, as plain Rust.
//!
//! [yrby](https://github.com/jpcamara/yrby) keeps collaborative documents on a
//! server that stores every change before anyone else sees it. This crate is
//! the part of it that does not depend on any framework or transport: the
//! rules the Ruby gem follows, for servers written in Rust.
//!
//! - [`protocol`]: reading y-protocols frames. It checks what a client sent
//!   before decoding it, classifies a frame, merges the updates it carries,
//!   and reads and extends state vectors without building a document.
//! - [`compaction`]: storing a document as a snapshot plus a log of updates.
//!   It merges them on load, folds the log into the snapshot without losing
//!   an update that is still waiting on a dependency, and answers a client's
//!   sync handshake from the stored rows.
//!
//! With the `engine` feature:
//!
//! - [`engine`]: the server's sync loop, for any transport. It opens a
//!   document for a grant, answers a client's sync request from the store,
//!   and stores each change, then relays it, then acknowledges it.
//! - [`grant`] and [`store`]: signed, expiring grants that say which document
//!   a page may open, and the interface a document store implements.

// The feature-gated modules above are linked from the crate docs. Without the
// feature there is nothing to link to, and that is not an error.
#![cfg_attr(not(feature = "engine"), allow(rustdoc::broken_intra_doc_links))]

// README examples are living code: compile-checked on every cargo test.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme_examples {}

pub mod compaction;
pub mod protocol;
mod scan;

#[cfg(feature = "engine")]
pub mod engine;
#[cfg(feature = "engine")]
pub mod grant;
#[cfg(feature = "engine")]
pub mod store;

pub use yrs;
