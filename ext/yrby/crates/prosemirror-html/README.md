# prosemirror-yjs-html

Renders a [ProseMirror](https://prosemirror.net) document to HTML and plain
text from its Yjs representation, using [yrs](https://crates.io/crates/yrs),
with no browser or Node. It covers prosemirror-schema-basic, the
prosemirror-tables family, and [Tiptap](https://tiptap.dev)'s extension
nodes. It reads both naming styles editors use: Tiptap's `bulletList` and
`bold`, and prosemirror-schema-basic's `bullet_list` and `strong`. The tests
pin the output byte-for-byte to fixtures captured from a live Tiptap editor.

## Usage

```toml
[dependencies]
prosemirror-yjs-html = "0.2"
yrs = { version = "0.28", features = ["sync"] }
```

The input is a Yjs update: bytes from a durable store, from a provider, or
from `Y.encodeStateAsUpdate` in the browser. Load it into a `yrs::Doc`, then
ask a renderer for HTML or plain text.

```rust,no_run
use prosemirror_yjs_html::ProseMirror;
use yrs::updates::decoder::Decode;
use yrs::{Doc, Transact, Update};

let update_bytes: Vec<u8> = std::fs::read("document.bin").unwrap();

let doc = Doc::new();
doc.transact_mut()
    .apply_update(Update::decode_v1(&update_bytes).unwrap())
    .unwrap();

let tiptap = ProseMirror::tiptap();
let html = tiptap.to_html(&doc);
// => Some("<h1>Heading One</h1><p>…</p>"), or None when the document has no
//    "default" root or the root isn't ProseMirror-shaped (a Lexical document).
let text = tiptap.to_text(&doc);
// => Some("Heading One\n…"), one line per block, for search and previews.
```

`ProseMirror::tiptap()` is core ProseMirror plus Tiptap's extension nodes:
task lists, mentions, and the details family. Its output matches a Tiptap
editor's own `getHTML()` byte for byte on the fixture documents. Tables come
out as a plain `<table><tbody>`, without the column widths Tiptap's editor
adds on screen. `ProseMirror::new()` is core ProseMirror alone, for an editor
that isn't Tiptap.

`to_html` and `to_text` read the `"default"` root, the one Tiptap's
Collaboration extension uses. One doc can hold several roots, so
`to_html_in(&doc, "content")` and `to_text_in` take the name your editor
binds.

## Your own nodes and marks

Apps add their own node types. A rule tells the renderer how to draw one,
and your rules are checked first, so a rule can also change how a built-in
node renders.

```rust,no_run
use prosemirror_yjs_html::{escape_attr, Content, ProseMirror, Rules};

let tiptap = ProseMirror::tiptap()
    // A function, for a node that needs logic. `node.content` is the node's
    // children, already rendered.
    .node("callout", Content::Blocks, |node| {
        let kind = node.text("kind").unwrap_or_default();
        // Collaborators write these attribute values, so escape them.
        format!(
            r#"<aside class="callout callout--{}">{}</aside>"#,
            escape_attr(&kind),
            node.content
        )
    })
    // Or markup as data, in the JSON form described below.
    .rules(
        Rules::parse(
            r#"{"marks": {"comment": {"tag": "span",
                "attrs": [["data-comment-id", [{"ref": "id"}]]]}}}"#,
        )
        .unwrap(),
    );
```

`tiptap.unknown_types(&doc)` lists the node types in a document that nothing
covers yet. A renderer is cheap to clone and safe to share between threads,
so build it once. A function rule runs after the document read has finished,
never while the document is locked.

## Lower level: transactions and segments

The rest of this page is the layer underneath, for callers that hold their
own transaction or want to fill in callback nodes themselves.

```rust,no_run
use yrs::updates::decoder::Decode;
use yrs::{Doc, ReadTxn, Transact, Update};

let update_bytes: Vec<u8> = std::fs::read("document.bin").unwrap();

let doc = Doc::new();
doc.transact_mut()
    .apply_update(Update::decode_v1(&update_bytes).unwrap())
    .unwrap();

let txn = doc.transact();
let fragment = txn.get_xml_fragment("default").expect("Tiptap's default root");
let html = prosemirror_yjs_html::render(&txn, &fragment);
// Core ProseMirror only, with no rules.
let text = prosemirror_yjs_html::text(&txn, &fragment);
```

## Declarative rules

A rule tells the renderer how to draw a node type the built-in schema does
not know. A rule is a tag, attribute templates, and a content slot.
Declarative rules render inside the document transaction with no callback.

```rust,no_run
use yrs::{Doc, Transact, ReadTxn};
use prosemirror_yjs_html::{flatten, render_segments, Rules};

let rules = Rules::parse(
    r#"{
      "nodes": {
        "callout": {
          "tag": "aside",
          "attrs": [["class", [{"lit": "callout callout--"}, {"ref": "kind"}]]],
          "content": "blocks"
        }
      }
    }"#,
).unwrap();

let doc = Doc::new();
let txn = doc.transact();
let fragment = txn.get_xml_fragment("default").expect("default");
let segments = render_segments(&txn, &fragment, &rules).expect("ProseMirror-shaped");
let html = flatten(segments).into_html().expect("no callback rules");
// A stored <callout kind="warning"> renders as
// <aside class="callout callout--warning">…</aside>
```

An attribute template joins literal parts (`lit`) and stored-attribute
references (`ref`). An attribute that resolves empty is omitted. `content`
is `"inline"` for formatted text, `"blocks"` for child block nodes, or
`"none"` for a leaf. `"inline"` is the default. `"void": true` skips the
closing tag. A rule for a built-in type replaces how that type renders.

## Mark rules

A ProseMirror document has nodes and marks. Nodes are structure:
paragraphs, lists, tables. Marks annotate runs of text: bold, links,
comments. A mark rule registers under `"marks"` and wraps the text runs
that carry it.

```rust,no_run
use yrs::{Doc, Transact, ReadTxn};
use prosemirror_yjs_html::{flatten, render_segments, Rules};

let rules = Rules::parse(
    r#"{
      "marks": {
        "comment": {
          "tag": "span",
          "attrs": [["data-comment-id", [{"ref": "id"}]]]
        }
      }
    }"#,
).unwrap();

let doc = Doc::new();
let txn = doc.transact();
let fragment = txn.get_xml_fragment("default").expect("default");
let segments = render_segments(&txn, &fragment, &rules).expect("ProseMirror-shaped");
let html = flatten(segments).into_html().expect("no callback rules");
// A run stored with the comment mark renders as
// <span data-comment-id="c42">…</span>, wrapped outside the built-in marks.
```

Built-in marks nest in a fixed order. Subscript and superscript are
innermost, then highlight, underline, strike, italic, bold, a `textStyle`
span, and link on the outside. `code` renders alone among the formatting
marks, matching Tiptap's Code mark. A custom mark wraps outside every
built-in. Several custom marks on one run nest alphabetically by name, so
output never depends on registration order. A rule for a built-in mark name
(`"bold"`) replaces its markup and keeps its exclusivity behavior.

## Callback rules

A rule marked `callback` hands the node to your code. Use it for nodes that
need logic or a database lookup. Deferred nodes come back as segments with
their type, their stored attributes as JSON, and their children already
rendered. The render never runs your code. You splice the result in after
it returns.

```rust,no_run
use yrs::{Doc, Transact, ReadTxn};
use prosemirror_yjs_html::{escape_attr, escape_text, render_segments, Rules, Segment};

fn splice(segments: Vec<Segment>) -> String {
    segments
        .into_iter()
        .map(|segment| match segment {
            Segment::Html(html) => html,
            Segment::Deferred { node_type, attrs_json, content, .. } => {
                let children = splice(content);
                match node_type.as_str() {
                    "mention" => {
                        let attrs: serde_json::Value =
                            serde_json::from_str(&attrs_json).unwrap();
                        let id = attrs["id"].as_str().unwrap_or("unknown");
                        // Collaborators write these attribute values, so
                        // escape everything you insert.
                        format!(
                            r#"<a class="mention" href="/users/{}">@{}</a>"#,
                            escape_attr(id),
                            escape_text(id)
                        )
                    }
                    _ => children,
                }
            }
        })
        .collect()
}

let rules = Rules::parse(r#"{"nodes": {"mention": {"callback": true}}}"#).unwrap();

let doc = Doc::new();
let txn = doc.transact();
let fragment = txn.get_xml_fragment("default").expect("default");
let segments = render_segments(&txn, &fragment, &rules).expect("ProseMirror-shaped");
let html = splice(segments);
```

`Rules`, `Segment`, and `flatten` are re-exported here.
[`yjs-html-core`](https://crates.io/crates/yjs-html-core) is an internal
implementation crate.

## Schema discovery

Editors store types and attributes under their own names. Rhino Editor's
strike mark, for example, is `rhino-strike`. `collect_node_types` reports
what a real document holds:

```rust,no_run
use yrs::{Doc, Transact, ReadTxn};
use prosemirror_yjs_html::{collect_node_types, is_builtin};

let doc = Doc::new();
let txn = doc.transact();
let fragment = txn.get_xml_fragment("default").expect("default");
for (node_type, info) in collect_node_types(&txn, &fragment).unwrap_or_default() {
    println!(
        "{node_type}: {} seen, attrs {:?}, children {:?}, text: {}, built in: {}",
        info.count, info.attrs, info.children, info.text, is_builtin(&node_type),
    );
}
```

Any type where `is_builtin` is false needs a rule. Without one, the renderer
still outputs what it can. An unknown node renders its text and child blocks
without its own markup. A node that keeps its content only in its attributes
renders nothing. An unknown mark is skipped, so its text renders unformatted.
To find the types that still need rules, render a real document through
`collect_node_types`.

## License

MIT. Developed in [yrby](https://github.com/jpcamara/yrby), where it backs
`Y::ProseMirror` and `Y::Tiptap`.
