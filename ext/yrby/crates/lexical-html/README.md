# lexical-yjs-html

Renders a [Lexical](https://lexical.dev) document to HTML and plain text from
its Yjs representation, using [yrs](https://crates.io/crates/yrs), with no
browser or Node. It covers core Lexical (paragraphs, headings, quotes, code
blocks, lists, tables, links, and the full text-format model) and the
[Lexxy](https://github.com/basecamp/lexxy) editor's schema. The tests pin the
output byte-for-byte to fixtures captured from a live Lexxy editor.

## Usage

```toml
[dependencies]
lexical-yjs-html = "0.2"
yrs = { version = "0.28", features = ["sync"] }
```

The input is a Yjs update: bytes from a durable store, from a provider, or
from `Y.encodeStateAsUpdate` in the browser. Load it into a `yrs::Doc`, then
ask a renderer for HTML or plain text.

```rust,no_run
use lexical_yjs_html::Lexical;
use yrs::updates::decoder::Decode;
use yrs::{Doc, Transact, Update};

let update_bytes: Vec<u8> = std::fs::read("document.bin").unwrap();

let doc = Doc::new();
doc.transact_mut()
    .apply_update(Update::decode_v1(&update_bytes).unwrap())
    .unwrap();

let lexxy = Lexical::lexxy();
let html = lexxy.to_html(&doc);
// => Some("<h1>Heading One</h1><p>…</p>"), or None when the document has no
//    "root" or the root isn't Lexical-shaped (a ProseMirror document).
let text = lexxy.to_text(&doc);
// => Some("Heading One\n…"), one line per block, for search and previews.
```

Lexical has no standard HTML output, because each editor built on it sets up
its own. `Lexical::lexxy()` is core Lexical plus every node in
[Lexxy](https://github.com/basecamp/lexxy) 1.0, and its output matches the
value a `lexxy-editor` submits byte for byte on the fixture documents.
Uploads and mentions come out as `<action-text-attachment>` elements.
`Lexical::new()` is core Lexical alone, for another Lexical editor to add its
own rules to.

`to_html` and `to_text` read the `"root"` root, Lexical's standard name for
collaboration. One doc can hold several roots, so
`to_html_in(&doc, "notepad")` and `to_text_in` take the name your editor
binds.

## Your own nodes

Apps add their own node types. A rule tells the renderer how to draw one,
and your rules are checked first, so a rule can also change how a built-in
node renders.

```rust,no_run
use lexical_yjs_html::{escape_attr, Content, Lexical};

let lexxy = Lexical::lexxy().node("video_embed", Content::None, |node| {
    // Lexical's own props keep their "__" prefix. Collaborators write these
    // attribute values, so escape them.
    let src = node.text("__src").unwrap_or_default();
    format!(r#"<video src="{}"></video>"#, escape_attr(&src))
});
```

`.rules(Rules::parse(json)?)` adds rules written as data, in the JSON form
described below. `lexxy.unknown_types(&doc)` lists the node types in a
document that nothing covers yet. A renderer is cheap to clone and safe to
share between threads, so build it once. A function rule runs after the
document read has finished, never while the document is locked.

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
let fragment = txn.get_xml_fragment("root").expect("Lexical's default root");
let html = lexical_yjs_html::render(&txn, &fragment);
// Core Lexical only, with no rules.
let text = lexical_yjs_html::text(&txn, &fragment);
```

## Declarative rules

A rule tells the renderer how to draw a node type the built-in schema does
not know. A rule is a tag, attribute templates, and a content slot.
Declarative rules render inside the document transaction. Nothing calls
back into your code.

```rust,no_run
use yrs::{Doc, Transact, ReadTxn};
use lexical_yjs_html::{flatten, render_segments, Rules};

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
let fragment = txn.get_xml_fragment("root").expect("root");
let segments = render_segments(&txn, &fragment, &rules).expect("Lexical-shaped");
let html = flatten(segments).into_html().expect("no callback rules");
// A stored <callout kind="warning"> renders as
// <aside class="callout callout--warning">…</aside>
```

An attribute template joins literal parts (`lit`) and stored-attribute
references (`ref`). An attribute that resolves empty is omitted. `content`
is `"inline"` for formatted text, `"blocks"` for child block nodes, or
`"none"` for a leaf. `"inline"` is the default. `"void": true` skips the
closing tag. A rule for a built-in type replaces how that type renders.
This crate has no marks tier. Lexical keeps formatting inside its text
model, and the renderer handles that natively.
[`prosemirror-yjs-html`](https://crates.io/crates/prosemirror-yjs-html) has
the marks side.

## Callback rules

A rule marked `callback` hands the node to your code. Use it for nodes that
need logic or a database lookup. Deferred nodes come back as segments with
their type, their stored attributes as JSON, and their children already
rendered. The render never runs your code. You splice the result in after
it returns.

```rust,no_run
use yrs::{Doc, Transact, ReadTxn};
use lexical_yjs_html::{escape_attr, escape_text, render_segments, Rules, Segment};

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
                        let id = attrs["__id"].as_str().unwrap_or("unknown");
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
let fragment = txn.get_xml_fragment("root").expect("root");
let segments = render_segments(&txn, &fragment, &rules).expect("Lexical-shaped");
let html = splice(segments);
```

`Rules`, `Segment`, and `flatten` are re-exported here.
[`yjs-html-core`](https://crates.io/crates/yjs-html-core) is an internal
implementation crate.

## Schema discovery

Editors store types and attributes under their own names. Lexical prefixes
its own props with `__`. `collect_node_types` reports what a real document
holds:

```rust,no_run
use yrs::{Doc, Transact, ReadTxn};
use lexical_yjs_html::{collect_node_types, is_builtin};

let doc = Doc::new();
let txn = doc.transact();
let fragment = txn.get_xml_fragment("root").expect("root");
for (node_type, info) in collect_node_types(&txn, &fragment).unwrap_or_default() {
    println!(
        "{node_type}: {} seen, attrs {:?}, children {:?}, text: {}, built in: {}",
        info.count, info.attrs, info.children, info.text, is_builtin(&node_type),
    );
}
```

Any type where `is_builtin` is false needs a rule. Without one, the renderer
still outputs what it can. An unknown container or inline wrapper, such as a
mark, renders its children without its own markup, so its text stays. An
unknown decorator renders nothing, so content kept only in its attributes is
missing from the HTML. To find the types that still need rules, render a real
document through `collect_node_types`.

## License

MIT. Developed in [yrby](https://github.com/jpcamara/yrby), where it backs
`Y::Lexical` and `Y::Lexxy`.
