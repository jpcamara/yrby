# Changelog

All notable changes to this project are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project aims
to follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- The renderer crates render a Tiptap document on their own (crates 0.3.0).
  `prosemirror_yjs_html::ProseMirror::tiptap()` gives the same HTML as the
  editor's `getHTML()`, from the rule set that used to live only in Ruby, and
  `lexical_yjs_html::Lexical::new()` is the same shape for core Lexical. Both
  take your own node types as a function (`.node`) or as rules (`.rule`,
  `.rules`), list the types nothing covers (`unknown_types`), and read a
  document as plain text, one line per block (`to_text`). The existing
  functions are unchanged, and so is the gem: `Y::Tiptap` still uses its
  Ruby rule set.

- `yrby-core` 0.1.0, a new crate: yrby's sync and storage rules as plain
  Rust functions, for servers that aren't Ruby. It classifies frames, works
  on state vectors and diffs over encoded updates, compacts a snapshot and
  its log, signs grants, and has a document engine that stores a change
  before relaying it. It checks what a client sent before `yrs` decodes it.
  The gem's extension doesn't use it yet.

## [0.10.0] - 2026-11-26

### Added

- `Y::Doc#read_text_delta(name)` reads a `Y.Text` root with its formatting:
  the runs of text with their attributes, and the embeds, as a JSON array
  string. It is what `ytext.toDelta()` returns in JavaScript. `read_text`
  gives the characters alone, which is not enough for an editor that keeps
  rich text in a plain `Y.Text` (Quill, or Trix through y-trix).

- `Y::Trix` renders a Trix document shared with the
  [y-trix](https://github.com/jpcamara/y-trix) binding to the HTML Trix
  saves: `Y::Trix.new(doc).to_html`. Blocks and how they nest, text
  attributes, links, line breaks, Trix's handling of spaces, right to left
  text and attachments come out as Trix writes them, checked against
  documents captured from real editors. Content from the document is
  escaped and filtered, and the HTML of a content attachment is left out
  unless `content:` says how to make it safe.

## [0.9.1] - 2026-11-08

### Changed

- yrby builds against yrs 0.28.1. An insert into a text no longer recounts
  the UTF-16 length of each string before it, so appending to a long text
  costs about the same at any length: 80k one-character appends took 2.5 s
  and now take 48 ms.

### Experimental

- `Y::Doc#edit` returns the document's own writes and never a peer's. The
  document keeps the update of every local transaction until an edit returns
  it, merged into one, so a write made outside an edit, from another thread
  or fiber, or in a block that raised comes with the next edit. Before this,
  the edit returned everything the document gained while the block ran, so
  an update applied from a peer meanwhile was sent again as the edit's own,
  and a caller had to lock the document to keep them apart. Each edit takes
  everything unsent at once, so the updates edits return have no gaps
  between them. A peer's update doesn't wait for an edit.

- `Y::Map#set_text(key, content = "")` stores a new `Y.Text` at a key and
  returns its live `Y::Text`. `Y::Array#push_text(content = "")` and
  `#insert_text(index, content = "")` do the same in a list. Before this,
  Ruby could edit a nested `Y.Text` a browser made but couldn't make one,
  so a server couldn't set up a form whose fields merge typing.

## yrby-client 0.7.1 - 2026-11-03

### Fixed

- yrby-client: `connect()` restores the presence that `disconnect()` removed,
  unless the app set or cleared presence in between. Before this, a `renew()`
  (which document sessions call with a renewed grant) or a manual reconnect
  left the local awareness state `null`, and y-protocols ignores
  `setLocalStateField` while it is `null`, so the user stayed invisible to
  peers until reload.

## [0.9.0] - 2026-11-03

### Experimental

These are new, and they may change in a minor release. See
[docs/experimental.md](docs/experimental.md).

- Live handles that write to a document from Ruby: `Doc#get_map`,
  `get_array`, `get_text`, and `get_xml_text` return `Y::Map`, `Y::Array`,
  `Y::Text`, and `Y::XmlText`. A write is a CRDT edit, so a person editing the
  same document keeps their change. A handle stays on the shared type it was
  made for while others edit around it, and releases the GVL like `Doc`.
  Indexes are Ruby characters, and negative indexes count from the end as in
  Ruby. `push`, `<<`, and `insert` return the receiver, and `each`
  without a block an Enumerator, as Ruby's own do.
- `Doc#edit { }` runs a block that writes to the document and returns the
  update its writes produced, or nil when it wrote nothing. It is the unit a
  process saves and sends as it writes.
- `Y::Lexical` and `Y::Lexxy` write Lexical's node shape: `append_paragraph`,
  `append_heading`, `append_list`, `append_quote`, `append_code`,
  `append_markdown`, `insert_paragraph`, `append_text`, `replace_runs`, and
  `delete_block`.
  Text takes formatted runs (`bold:`, `italic:`, `code:`, `link:`, and so on).
  What Ruby writes renders the same as what a person typed. Each helper
  writes its block in one transaction. `XmlText#push_xml_text` and
  `insert_xml_text` take the new block's content, and `append` and
  `replace` write content into a block.
- `append_markdown` writes a link to a script as plain text.
- `Y::Anchor`, from `XmlText#anchor`, is a block's identity as a value to
  store or send. `Doc#block_at` and `Doc#find` resolve it.
  `relative_position(index)` builds the Yjs caret shape editors put in
  awareness, and `Text#index_at(position)` resolves one.
- `Doc#apply_update_changes(update, root)` applies an update and returns the
  ordinals of the top-level blocks it touched. It reads the blocks and
  applies the update in one transaction, so another thread's write doesn't
  show up in the result.
- `Y::Awareness` builds and reads presence frames, and `Doc#client_id` returns
  the id a document writes under.

### Changed

- yrby and the renderer crates are on yrs 0.28. yrs 0.28 replaced the number
  variants of `Any` with `Any::Number(Number::Int | Number::Float)`. Because
  the crates take yrs types, this is a breaking release for them:
  `lexical-yjs-html` 0.2.0, `prosemirror-yjs-html` 0.2.0, and
  `yjs-html-core` 0.2.0 need yrs 0.28.

### Fixed

- The Lexical and ProseMirror renderers (and the `lexical-yjs-html` and
  `prosemirror-yjs-html` 0.2.1 crates) refuse a link to a script: Lexical
  sends it to `about:blank` and ProseMirror empties its `href`, as each
  editor does.
- A `Timeout`, `Thread#raise`, or `Thread#kill` that arrives during a
  native call raises once the call returns. Before, Ruby could jump over
  the extension's Rust frames without running their cleanup.

## yrby-client 0.7.0 - 2026-10-08

This release updates yrby-client only. The gems are unchanged.

### Added

- yrby-client: `<yrby-document>` has a read-only `current` property that
  returns the `yrby:synced` detail of the bound session, or undefined when
  nothing is bound. A binding that loads after the event fired can bind from
  it.
- yrby-client: `<yrby-document>` has a `retry()` method that acquires the
  document again after its session blocked or was discarded, without changing
  whether the page is live. It works from a lease abort handler or right after
  `session.discard()`, so a binding can replace a broken document with a fresh
  session. It replaces calling `activate()`, which is internal to the Turbo
  adapter.
- yrby-client: `YrbyDocumentElement.consumer` accepts a function that returns
  a consumer or a promise of one. The element calls it when it first needs a
  consumer and reuses the result. A function that throws or rejects is called
  again on the next attempt, and assigning a different value replaces the
  result.

## [0.8.1] - 2026-10-03

### Added

- `unknown_types` on `Y::Lexical` and `Y::ProseMirror`, and so on `Y::Lexxy`
  and `Y::Tiptap`. It lists the node types in a document that neither the
  built-in schema nor a rule handles, which are the ones `to_html` can't fully
  render. Render a real document from your editor in a test and assert the list
  is empty.
- The renderer crates export `escape_text` and `escape_attr` for callers that
  build their own markup (`lexical-yjs-html` 0.1.4, `prosemirror-yjs-html`
  0.1.5).

### Changed

- The demo app and the render-parity test run on Lexxy 1.0. `Y::Lexxy`
  output matches Lexxy 1.0's own `value`, including image alt text edited
  after the document syncs.

### Fixed

- The Lexical renderers keep the text of an unknown inline wrapper, such as a
  mark with no rule. The text renders without the wrapper. Before, the whole
  node rendered as nothing, so its text was missing from the HTML.
- `Y::Lexxy`'s list-item rule escapes the stored `__checked` and `__value`
  attributes. Collaborators write those attributes, and a crafted value could
  break out of the HTML attribute. Normal values (booleans and integers) render
  the same as before.
- The crate READMEs' callback examples escape the values they insert, and both
  READMEs describe how unknown node types render.

## [0.8.0] - 2026-10-01

This release ships alongside yrby-client 0.6.0, and the client entries below
are for that version.

### Added

- `Doc#read_array(name)` returns a `Y.Array` root as a JSON string, for
  documents whose content lives in an array.

### Changed

- yrby-client document elements now use shared document sessions scoped to
  the consumer. A session tracks pending delivery separately from the editors
  attached to it, and each editor binding gets an abort signal for cleanup. A
  clean remount after a delay reloads from the server. `doc` and `provider`
  are unavailable until the session is acquired and while it is retargeting.
  Turbo no longer serializes CRDT state into cached HTML. Turbolinks 5 works
  the same way, with its before-cache, render, load, and preview signals
  handled alongside Turbo's.
- Managed sessions expose their delivery status and hold rejected work until
  you call `retry()` or `discard()`. Each session uses its own subscription
  nonce, so acknowledgment sequences from different sessions don't mix.
  Provider status events now include a `pending` flag.
- The element accepts a `refresh` attribute. If a subscription is rejected
  and `refresh` is set, the session fetches that URL once, expects
  `{ "grant": ... }` back, and resubscribes with the new grant, keeping the
  same document and pending edits. A failed fetch or a second rejection
  blocks the session as before. The session doesn't renew grants on a timer.

- `YProtocolSession` and `ReliableSync` renamed their transport hooks to read
  as commands. `onConnect()`, `onDisconnect()`, and `ack()`/`onAck()` are now
  `resume()`, `pause()`, and `acknowledge(id)`, and `ReliableSync`'s
  `onTick()` is now `retransmit()`. `onStatusChange` keeps the `on` prefix
  because it's the only one that registers a listener. `ReliableSync#pending`
  returns an independent snapshot with its own copy of the update bytes, and
  enqueueing copies the buffer you pass in.
- A grant refresh request now times out after 15 seconds and blocks the
  session. Previously the session stayed offline indefinitely. If a consumer
  throws while resubscribing with a renewed grant, that now blocks the
  session too, where it used to be an unhandled rejection.
- When a status listener throws, the error goes to `onError`, and the other
  listeners and the cable callback that fired it still run. The provider also
  reports failures in awareness events and unsubscribe. A throwing callback
  can't interrupt presence removal or leave the awareness timer running. If
  the error handler itself throws, the error goes to the console.

### Fixed

- ActionCable providers now ignore callbacks from subscriptions that have
  been replaced, so a late disconnect or rejection can't stop the new
  subscription from delivering edits. Synchronous consumer callbacks wait
  until subscription creation returns, and managed sessions use distinct
  subscription identifiers so old ACKs stay separate.

## [0.7.1] - 2026-08-19

### Fixed

- `Y::ProseMirror` and `Y::Tiptap` keep marks shared by adjacent text
  runs open across them, the way ProseMirror's own serializer does:
  bold then bold-italic renders as `<strong>a<em>b</em></strong>`, not
  as two sibling `<strong>` wraps. A mark whose attributes differ
  between runs never merges. Found by the new cross-renderer
  verification, which checks the renderers against a live Tiptap
  editor, `@tiptap/html`'s static `generateHTML`, `tiptap-php`,
  Lexical's `$generateHtmlFromNodes`, and Payload CMS's
  `convertLexicalToHTML` on a shared corpus.

## [0.7.0] - 2026-08-11

### Added

- `Y::Decoder` ships in the core gem and loads with `require "y"`. It was
  scaffolded as a separate `yrby-decoder` gem, but it is 66 lines of pure
  Ruby over `Doc#read_text` / `read_xml`, requires the native core either
  way, and the separate gem was never published, so the split left the
  module in no gem at all. The `yrby-decoder` name is retired unused.

### Changed

- `Doc#handle_sync_message` answers a SyncStep1 with the doc's full state,
  pending included, matching Y.js's `encodeStateAsUpdate`. It previously
  served integrated-only state. A peer parks a served pending struct the
  same way the doc did and heals it when the missing dependency arrives
  from its sender's ack-driven retransmit. `compacted_state_update` still
  excludes pending, so compaction cannot freeze a gap into a snapshot.

### Fixed

- **`Doc#update_advances?` no longer misreads a gappy merged update carrying
  novel content as a no-op.** A crafted frame can hide an internal gap behind
  a Skip block while its post-gap blocks still integrate (yrs plants a Skip
  hole in the store). That moves neither the doc's public state vector nor
  pending, so the probe comparison reported genuinely novel content as
  "doesn't advance"; `update_ready?` accepted the frame and the doc applied
  it, but it was never recorded to the durable log or broadcast. Any
  insertion past the update's own (Skip-capped) `state_vector()` now
  conservatively reports as advancing. Not reachable through standard Yjs
  providers (a client's own updates and diffs are gap-free), so this closes
  a hostile-input hole, not a real-world regression.

## [0.6.1] - 2026-08-04

### Fixed

- `Y::Lexxy` emits the attachment tag the node was created with instead of
  a hardcoded `<action-text-attachment>`. Lexxy makes the tag configurable
  (`Lexxy.configure`'s `attachmentTagName`, paired with
  `ActionText::Attachment.tag_name` in Rails), and each attachment node
  stores its tag, so a custom-tag app's rendered HTML now matches its
  editor. A stored value that doesn't look like a tag name falls back to
  the default; documents from before the tag was stored render unchanged.

## [0.6.0] - 2026-07-11

### Added

- **Custom render rules for `Y::Lexical` and `Y::ProseMirror`.** Both
  renderers now take a block registering rules per node type:
  `rules.node "callout", tag: "aside"` for markup-as-data, a Ruby block for
  logic, plus `nodes:`/`marks:` keywords as the equivalent data form, to
  render node types the pinned schemas don't know or to override how a
  built-in renders.
  Declarative rules (`tag`/`attrs`/`text`/`contains`, with templates mixing
  literals and attribute references) render natively at full speed. Callback
  rules run a Ruby block per node, receiving its type, attributes,
  already-rendered children, and `child_types` (its element/block children by
  type, the structural facts behind gallery counts and nested-list classes).
  The block runs after the document read has finished, never while the doc is
  locked, so it can safely read or write the same doc. Blocks are proven
  sufficient for whole schemas: the gem's own editor schemas (`Y::Lexxy`,
  `Y::Tiptap`) ship through this API, and the fixture tests hold their
  output byte-identical to a live editor's. With no callback rules the
  render path is unchanged, byte for byte. See "Custom nodes and marks" in
  the README.
- **`Y::Lexical#node_types` / `Y::ProseMirror#node_types`: schema
  discovery.** Ask a real document which node types it holds and what they
  look like: counts, attribute names as stored, child types, whether text
  runs appear, and whether a builtin or one of your rules already handles
  each ("handled" nil marks what still needs a rule). Editors store names
  you'd never guess; this is how you find them.
- `Y::RenderRules.escape_text` / `escape_attr`: the exact escaping the
  native renderers use, for blocks that build markup from stored values
  (ERB's `html_escape` also rewrites apostrophes, which breaks byte parity
  with editor output).

### Changed

- **Lexical rendering is now two classes: `Y::Lexical` (core Lexical) and
  `Y::Lexxy` (core plus the Lexxy schema as render rules).** Stock Lexical
  has no canonical serializer, so the editor-specific class carries the
  editor's name; `Y::Lexxy.new(doc).to_html` is the byte-parity call for
  Lexxy/Rails apps, and `Y::Lexical` is the base any other Lexical editor
  extends with its own rules. The
  native side renders core structure (paragraphs, headings, quotes, code,
  lists, tables, links, the full text-format model. Lexxy's own node types
  (attachments, galleries, `early_escape_code`, `horizontal_divider`) and its
  decorations of core nodes (the table figure wrapper, header-cell styling,
  the nested-list-item class) are rules applied beneath the app's, on the
  same extension API; the gem's Lexxy support is the API's first consumer.
  Output is unchanged: the fixture tests still hold `to_html` byte-identical
  to a live editor's serialized value, now through the extension path. An
  unknown Lexical container also degrades better: its block children render
  without an invented wrapper instead of being dropped.
- **ProseMirror rendering gets the same split: `Y::ProseMirror` (core
  ProseMirror) and `Y::Tiptap` (core plus Tiptap's extension nodes as render
  rules).** `Y::Tiptap.new(doc).to_html` is the byte-parity call for Tiptap
  apps. The native side renders prosemirror-schema-basic plus the
  prosemirror-tables family; Tiptap's extension nodes (task lists, mentions,
  the details family) are `Y::Tiptap::NODES` rules. Marks stay native in the
  base class: mark rendering (nesting order, `textStyle` CSS, `code`
  exclusivity) runs through text-run machinery node rules don't reach, so
  `Y::ProseMirror` still renders Tiptap's full mark set and `rules.mark`
  overrides individual marks. Output through `Y::Tiptap` is unchanged, held
  byte-identical to a live editor's `getHTML()` by the fixture tests.

## [0.5.0] - 2026-07-08

### Added

- **`Y::Lexical`: render Lexical/Lexxy documents to HTML.**
  `Y::Lexical.new(doc).to_html` turns a Lexxy document into HTML on the server,
  with no Node process or headless editor. The output is identical to the HTML
  a `lexxy-editor` submits to Rails; the tests check it byte-for-byte against a
  document captured from a real editor. It covers the whole Lexxy 0.9.x node
  set: headings, every text format, links, bullet/numbered/check/nested lists,
  quotes, code blocks, horizontal rules, tables with header cells, image galleries, and
  ActionText attachments. Unknown nodes fall back to a plain paragraph, and a
  root that isn't Lexical (a ProseMirror document, say) returns `nil`. This is
  what `tiptap-php` does for ProseMirror JSON, applied to the Yjs structure.
- `read_xml` now pulls text out of attachments too: a mention's text goes
  inline, and an upload adds its caption, alt text, or filename. Before, both
  were dropped.

## [0.4.0] - 2026-07-07

### Added

- **`Y::ProseMirror`: render ProseMirror/Tiptap documents to HTML.**
  `Y::ProseMirror.new(doc).to_html` turns a Tiptap document into HTML on the
  server, with no Node process or headless editor. The output matches Tiptap's
  own `getHTML()`; the tests check it byte-for-byte against a document captured
  from a real editor. It follows `ueberdosis/tiptap-php` and reads both name
  styles editors use: Tiptap's `bulletList`/`bold` and prosemirror-schema-basic's
  `bullet_list`/`strong`. Covers paragraphs, headings, blockquotes,
  bullet/ordered/task lists, code blocks, links, images, mentions, details,
  hard breaks, horizontal rules, tables, text styles (color, font family), and
  every text mark. A table renders as semantic `<table><tbody>` without the
  editor's column-width styling. A root that isn't ProseMirror (a Lexical
  document, say) returns `nil`.

## [0.3.1] - 2026-07-01

Fixes from a full source review.

### Fixed

- **`Doc#update_ready?` is now exact.** It previously checked only the
  per-client clock lower bound, but yrs's real integration gate also requires
  every block referenced by an item's origin / right-origin / parent (which
  routinely belong to *other* clients) and post-Skip blocks in a merged update
  sit above the lower bound. An update could pass the clock check yet park as
  pending; downstream, `update_advances?` then misread the parked update as an
  already-applied retry (pending doesn't move a state vector) and the sync
  channel **acked and dropped real content**. `update_ready?` now
  trial-integrates on a throwaway probe seeded with the doc's integrated state
  (the clock check remains as a cheap pre-filter), so a cross-client-origin gap
  is correctly rejected for a resync. `update_advances?` also gained defense in
  depth: an update that would park reports as advancing, never as a duplicate.
- **`Doc#read_text` could deadlock the process.** It opened a second read
  transaction while still holding the first (a chained temporary); yrs's lock is
  write-preferring, so a concurrent writer between the two acquisitions
  deadlocked reader-vs-writer inside the GVL-released (uninterruptible) region.
  Now uses a single transaction.
- **TOCTOU in gap-free encoding.** The pending check and the encode ran in
  separate transactions, so a concurrent gappy `apply_update` between them could
  make `handle_sync_message`/`compacted_state_update` serve pending structs
  anyway. Both now happen under one transaction.
- `read_xml`: Lexical soft line breaks and tabs now come through as `\n`/`\t`
  instead of vanishing (`"foo⏎bar"` no longer extracts as `"foobar"`).

### Changed

- `update_advances?` skips its full-document probe when the update carries
  blocks beyond the doc's state vector (a novel update trivially advances);
  the common case no longer pays O(doc) per frame.
- The gem no longer packages the `yrby-decoder` gem's files (they ship in that
  gem; the duplicate copy could shadow a newer standalone release), and now
  ships `Cargo.lock` so source builds compile the exact crate graph CI tested.

## [0.3.0] - 2026-07-01

### Fixed

- **Sync no longer serves un-integrable pending structs.** When a doc holds a
  *pending* struct (a gappy update whose causally-prior update is missing, e.g.
  legacy data recorded before the `update_ready?` gate existed), its integrated
  state vector is empty but `encode_state_as_update` merges the pending bytes back
  in. Answering a peer's `SyncStep1` with that state handed the peer content it
  couldn't integrate, so it parked the same pending forever and the empty-SV /
  non-empty-content mismatch drove endless resync traffic (observed as a browser
  re-sending frames several times a second). `handle_sync_message` now answers
  `SyncStep1` with **integrated-only** state, so a server never serves a struct it
  can't integrate itself. Neutralizes existing poisoned server state on deploy;
  no migration needed. The server's own pending is untouched and still heals if
  the missing dependency later arrives (only then does the content become
  visible in sync). Live delta relay (`Update` frames) is unchanged.

### Added

- `Doc#pending?`: true if the doc holds un-integrable pending structs or a
  pending delete set (content waiting on a missing causally-prior update).
- `Doc#compacted_state_update`: like `encode_state_as_update` (full state) but
  **gap-free**: excludes pending structs/delete set. Use it when persisting or
  serving state other peers will apply. Non-destructive; the doc keeps its
  pending (so it can still heal), and `encode_state_as_update` stays lossless for
  raw-update recovery.

## [0.2.3] - 2026-07-01

### Fixed

- `Doc#update_advances?` is now exact for **delete-bearing** updates, so an
  already-applied pure-delete retry no longer reports as advancing. Previously any
  update carrying a delete set returned `true` (record it) because deletes don't
  move the state vector, so the cheap state-vector probe couldn't prove a
  duplicate. A lost-ack retry of a deletion the server had already integrated was
  therefore re-recorded and re-broadcast every time. For delete-bearing updates we
  now compare the full encoded document state (which includes the delete set)
  before vs. after a trial apply on an isolated probe: a genuinely new deletion
  changes it (`true`); an already-applied retry re-encodes identically (`false`).
  Insert/format-only updates keep the cheaper state-vector path, so only
  delete-bearing frames (a minority) pay for the exact comparison. The exactly-
  once guarantee is unchanged in the safe direction: a real deletion is never
  dropped.

  This lets `yrby-actioncable` (and any caller gating `on_change` on
  `update_advances?`) settle a duplicate pure-delete frame as `:applied` (acked,
  but not stored or relayed), so apps no longer need an app-level
  encode-and-compare guard around their durable writes.

## [0.2.2] - 2026-06-30

### Fixed

- `Doc#read_xml` now recovers text from **nested** Lexical/Lexxy blocks. Lexical
  embeds child blocks (list items, table cells, nested lists) as `Y.XmlText`
  embeds that `get_string` silently drops, so lists and tables previously came
  back empty. `read_xml` now walks the embeds: text runs build a line, inline
  children (links) join it, and nested block children flush and recurse, so a
  document with headings, formatted text, links, bullet/numbered/check/nested
  lists, blockquotes, code blocks and tables extracts every piece of text.
  Lexical decorator elements (horizontal rule, image) are skipped instead of
  emitting their `<UNDEFINED …>` serialization. ProseMirror handling is
  unchanged.

## [0.2.1] - 2026-06-29

### Changed
- **Internal:** renamed the native extension crate `y_ruby` → `yrby` (now loads
  from `lib/y/yrby.bundle`). No public API change: `require "y"` and `Y::Doc`
  are unchanged.

## [0.2.0] - 2026-06-28

First release. The public Ruby interface is the top-level module **`Y`**
(`Y::Doc`, `Y::Error`, `Y::VERSION`), loaded with `require "y"`, mirroring the
`y-rb` gem's `Y::Doc` interface.

### Added
- Native `Doc#read_text` and `Doc#read_map` readers: reconstruct plain text and
  a JSON map from the stored CRDT state in-process, server-side, with no Node or
  subprocess.

### Notes
- y-crdt wrapper over Rust `yrs` 0.27.2 (magnus/rb-sys), with the full
  y-websocket sync protocol + Awareness, thread-safe (`Send`/`Sync`,
  GVL released around CRDT work). Precompiled platform gems are published
  alongside the source gem so `gem install yrby` needs no Rust toolchain.
