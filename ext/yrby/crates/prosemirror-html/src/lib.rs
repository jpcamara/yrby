//! HTML for ProseMirror and Tiptap documents, rendered from the Yjs
//! structure the editor syncs. No Node process and no headless editor.
//!
//! The y-prosemirror binding stores a document in a `Y.XmlFragment`. Block
//! nodes are `Y.XmlElement`s: the tag is the node type and the attributes
//! are the node attrs. Text is `Y.XmlText`, and each run's formatting
//! attributes are its marks. Node and mark names come from the editor's
//! schema, so both spellings are accepted: Tiptap's camelCase (`bulletList`,
//! `bold`) and prosemirror-schema-basic's snake_case (`bullet_list`,
//! `strong`).
//!
//! This renders core ProseMirror: the prosemirror-schema-basic node set plus
//! the prosemirror-tables family. That is paragraphs, headings, blockquotes,
//! code blocks, bullet and ordered lists, images, hard breaks, horizontal
//! rules, and tables as semantic `<table><tbody>…`, without the
//! `<colgroup>` and `min-width` styling an editor view injects.
//!
//! Tiptap's extension nodes (task lists, mentions, the details family) are a
//! rule set on top, built with the same rules applications use:
//! [`ProseMirror::tiptap`] here, and `Y::Tiptap` in the Ruby gem. The output
//! follows `ueberdosis/tiptap-php`. With Tiptap's rules it matches Tiptap's
//! own `getHTML()` byte for byte on the captured fixtures, which the tests
//! in `renderer.rs` hold. Where a fixture contains Tiptap-only nodes, the
//! tests in this file pin core output as goldens.
//!
//! Marks stay native on purpose. Mark serialization is text-run machinery
//! (nesting order, textStyle's CSS, code's exclusivity) that the rule system
//! cannot express. The built-in set covers schema-basic's marks and
//! Tiptap's, nested outermost-first: link, a textStyle span, bold, italic,
//! strike, underline, highlight, then subscript and superscript. `code`
//! excludes the other formatting marks, so a code run is `<code>` alone. A
//! link still wraps it (see `render_run`).
//!
//! A node type with no rule still renders its text and child blocks, just
//! unwrapped.
//!
//! Applications register custom nodes and marks as rules keyed by node type
//! and mark name (see `render_rules`). A node rule is consulted before the
//! built-in arms, so it can extend the schema or replace a built-in. A mark
//! rule claims its mark from the built-in wraps and wraps outside
//! everything, link included. Declarative rules render here. Callback rules
//! emit `Segment::Deferred` for the caller to fill in after the render
//! returns.

// README examples are living code: compile-checked on every cargo test.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
mod readme_examples {}

// The full rules surface, re-exported: depend on this crate alone;
// yjs-html-core is an internal implementation crate.
pub use yjs_html_core::*;

mod renderer;
mod text;
pub use renderer::ProseMirror;
pub use text::text;

use yrs::types::Attrs;
use yrs::types::text::YChange;
use yrs::{
    Any, GetString, Number, Out, ReadTxn, Text, Xml, XmlElementRef, XmlFragment, XmlFragmentRef,
    XmlOut, XmlTextRef,
};

// The block tree is walked on a heap stack, so depth can't overflow the
// native call stack; this caps the work a pathological document can demand.
const MAX_DEPTH: usize = 1024;

/// A unit of block work on the traversal stack. `Open` renders a node (pushing its
/// block children as more work); `Close` and `CloseOwned` emit a container's
/// end tag once its children are done (built-in containers close with fixed
/// strings; rule containers close with their computed tag). `EndDeferred` seals
/// a callback node: it pops the emitter frame its children rendered into and
/// emits the deferred segment.
enum Work {
    Open(XmlElementRef, usize),
    Close(&'static str),
    CloseOwned(String),
    EndDeferred {
        node_type: String,
        attrs_json: String,
        child_types: Vec<String>,
    },
}

/// Render a ProseMirror/Tiptap-shaped XML root to segments, or `None` when the
/// root isn't ProseMirror-shaped. ProseMirror blocks are plain Y.XmlElement
/// tags; a Lexical root (Y.XmlText children carrying a `__type`) is a
/// different schema and returns `None` instead of a garbled render.
pub fn render_segments<T: ReadTxn>(
    txn: &T,
    fragment: &XmlFragmentRef,
    rules: &Rules,
) -> Option<Vec<Segment>> {
    if !is_prosemirror_shaped(txn, fragment) {
        return None;
    }
    let mut em = Emitter::new();
    for node in fragment.children(txn) {
        match node {
            XmlOut::Element(e) => render_block_tree(txn, &e, &mut em, rules),
            // y-prosemirror never writes a bare text run at the root, but a
            // crafted doc can; render it rather than drop it.
            XmlOut::Text(t) => render_text_runs(txn, &t, &mut em, rules),
            // Fragments can't nest as children in yrs, so this arm shouldn't
            // be reachable; it exists because the match must be exhaustive,
            // and escaping the text is the safe degradation.
            XmlOut::Fragment(f) => em.push_str(&escape_text(&f.get_string(txn))),
        }
    }
    Some(em.into_segments())
}

/// Rule-free rendering to a plain string — the simplest way to use this
/// crate standalone, and the fixture-parity surface the tests pin. With no
/// callback rules, segments always flatten.
pub fn render<T: ReadTxn>(txn: &T, fragment: &XmlFragmentRef) -> Option<String> {
    render_segments(txn, fragment, &Rules::empty()).map(|segs| {
        yjs_html_core::flatten(segs)
            .into_html()
            .expect("no callback rules registered")
    })
}

/// The node types the built-in arms cover (both Tiptap and schema-basic
/// spellings). Everything else needs a rule.
pub fn is_builtin(ty: &str) -> bool {
    matches!(
        ty,
        "paragraph"
            | "heading"
            | "codeBlock"
            | "code_block"
            | "blockquote"
            | "bulletList"
            | "bullet_list"
            | "orderedList"
            | "ordered_list"
            | "listItem"
            | "list_item"
            | "table"
            | "tableRow"
            | "table_row"
            | "tableHeader"
            | "table_header"
            | "tableCell"
            | "table_cell"
            | "horizontalRule"
            | "horizontal_rule"
            | "image"
            | "hardBreak"
            | "hard_break"
    )
}

/// Walk the document and record what each node type actually looks like —
/// the discovery aid behind `Y::ProseMirror#node_types`. It records facts:
/// counts, attribute names, child element types, and whether text runs were
/// seen. The inline-vs-blocks distinction itself is editor-schema knowledge
/// the storage never serializes, so the rule author reads it off the child
/// types and text flags.
pub fn collect_node_types<T: ReadTxn>(txn: &T, fragment: &XmlFragmentRef) -> Option<TypeMap> {
    if !is_prosemirror_shaped(txn, fragment) {
        return None;
    }
    let mut map = TypeMap::new();
    for node in fragment.children(txn) {
        if let XmlOut::Element(e) = node {
            observe(txn, &e, &mut map, 0);
        }
    }
    Some(map)
}

fn observe<T: ReadTxn>(txn: &T, e: &XmlElementRef, map: &mut TypeMap, depth: usize) {
    let ty = e.tag().to_string();
    let info = map.entry(ty.clone()).or_default();
    info.count += 1;
    for (key, _) in e.attributes(txn) {
        info.attrs.insert(key.to_string());
    }
    if depth >= MAX_DEPTH {
        return;
    }
    for child in e.children(txn) {
        match child {
            XmlOut::Text(_) => map.get_mut(&ty).expect("just inserted").text = true,
            XmlOut::Element(el) => {
                map.get_mut(&ty)
                    .expect("just inserted")
                    .children
                    .insert(el.tag().to_string());
                observe(txn, &el, map, depth + 1);
            }
            XmlOut::Fragment(_) => {}
        }
    }
}

/// A root is ProseMirror-shaped when it's empty or its first child is a block
/// element with no `__type` (Lexical stamps `__type` on every node; ProseMirror
/// uses the node type as the element tag).
fn is_prosemirror_shaped<T: ReadTxn>(txn: &T, fragment: &XmlFragmentRef) -> bool {
    match fragment.children(txn).next() {
        Some(XmlOut::Element(e)) => e.get_attribute(txn, "__type").is_none(),
        Some(_) => false, // Lexical stores blocks as XmlText
        None => true,     // empty document
    }
}

/// Walk one top-level block and everything under it on a heap stack.
fn render_block_tree<T: ReadTxn>(txn: &T, root: &XmlElementRef, em: &mut Emitter, rules: &Rules) {
    let mut stack: Vec<Work> = vec![Work::Open(root.clone(), 0)];
    while let Some(work) = stack.pop() {
        match work {
            Work::Close(tag) => em.push_str(tag),
            Work::CloseOwned(tag) => em.push_str(&tag),
            Work::EndDeferred {
                node_type,
                attrs_json,
                child_types,
            } => {
                let content = em.end_frame();
                em.emit_deferred(node_type, attrs_json, child_types, content);
            }
            Work::Open(node, depth) => open_block(txn, &node, depth, em, &mut stack, rules),
        }
    }
}

/// Render one block. A registered rule wins over the built-in arms (so apps
/// can extend the schema or override a built-in). Text blocks (paragraph,
/// heading, code) render in full on the spot; container blocks emit their
/// opening tag and defer their children (and matching `Close`) to the stack.
fn open_block<T: ReadTxn>(
    txn: &T,
    e: &XmlElementRef,
    depth: usize,
    em: &mut Emitter,
    stack: &mut Vec<Work>,
    rules: &Rules,
) {
    if let Some(rule) = rules.nodes.get(e.tag().as_ref()) {
        open_rule_block(txn, e, rule, depth, em, stack, rules);
        return;
    }
    match e.tag().as_ref() {
        "paragraph" => {
            em.push_str("<p>");
            render_inline(txn, e, 0, em, rules);
            em.push_str("</p>");
        }
        "heading" => {
            let level = num_attr(txn, e, "level").unwrap_or(1).clamp(1, 6);
            let tag = ['1', '2', '3', '4', '5', '6'][(level - 1) as usize];
            em.push_str("<h");
            em.push(tag);
            em.push('>');
            render_inline(txn, e, 0, em, rules);
            em.push_str("</h");
            em.push(tag);
            em.push('>');
        }
        "codeBlock" | "code_block" => {
            em.push_str("<pre><code");
            if let Some(lang) = str_attr(txn, e, "language").filter(|l| !l.is_empty()) {
                em.push_str(" class=\"language-");
                em.push_str(&escape_attr(&lang));
                em.push('"');
            }
            em.push('>');
            em.push_str(&escape_text(&code_text(txn, e)));
            em.push_str("</code></pre>");
        }
        "blockquote" => open_container(
            txn,
            e,
            depth,
            "<blockquote>",
            "</blockquote>",
            em,
            stack,
            rules,
        ),
        "bulletList" | "bullet_list" => {
            open_container(txn, e, depth, "<ul>", "</ul>", em, stack, rules)
        }
        "orderedList" | "ordered_list" => {
            match num_attr(txn, e, "start") {
                Some(start) if start != 1 => {
                    em.push_str("<ol start=\"");
                    em.push_str(&start.to_string());
                    em.push_str("\">");
                }
                _ => em.push_str("<ol>"),
            }
            push_block_children(txn, e, depth, "</ol>", em, stack, rules);
        }
        "listItem" | "list_item" => {
            open_container(txn, e, depth, "<li>", "</li>", em, stack, rules)
        }
        "table" => {
            em.push_str("<table><tbody>");
            push_block_children(txn, e, depth, "</tbody></table>", em, stack, rules);
        }
        "tableRow" | "table_row" => {
            open_container(txn, e, depth, "<tr>", "</tr>", em, stack, rules)
        }
        "tableHeader" | "table_header" => open_cell(txn, e, depth, "th", "</th>", em, stack, rules),
        "tableCell" | "table_cell" => open_cell(txn, e, depth, "td", "</td>", em, stack, rules),
        "horizontalRule" | "horizontal_rule" => em.push_str("<hr>"),
        "image" => render_image(txn, e, em),
        "hardBreak" | "hard_break" => em.push_str("<br>"),
        // Unknown block: keep its content rather than dropping it. If it holds
        // child blocks, render them with no wrapper; otherwise treat it as a
        // text block.
        _ => {
            if has_element_child(txn, e) {
                // Renders its direct text runs, then the children, with no
                // invented wrapper tags.
                push_block_children(txn, e, depth, "", em, stack, rules);
            } else {
                em.begin_frame();
                render_inline(txn, e, 0, em, rules);
                let inline = em.end_frame();
                if !inline.is_empty() {
                    em.push_str("<p>");
                    em.append(inline);
                    em.push_str("</p>");
                }
            }
        }
    }
}

/// Render a block through a registered rule. Declarative rules emit the tag,
/// resolved attributes, and template text here; callback rules capture their
/// children into a frame and defer the markup to the caller.
#[allow(clippy::too_many_arguments)]
fn open_rule_block<T: ReadTxn>(
    txn: &T,
    e: &XmlElementRef,
    rule: &NodeRule,
    depth: usize,
    em: &mut Emitter,
    stack: &mut Vec<Work>,
    rules: &Rules,
) {
    let ty = e.tag().to_string();
    let (tag, void, attrs, text, content) = match rule {
        NodeRule::Callback { content } => {
            em.begin_frame();
            // Children render into the frame; EndDeferred seals it. Blocks go
            // via the stack (pushed above the marker, so they complete
            // first); inline content renders now.
            stack.push(Work::EndDeferred {
                node_type: ty,
                attrs_json: xml_attrs_json(txn, e),
                child_types: element_child_types(txn, e),
            });
            match content {
                Content::Inline => render_inline(txn, e, 0, em, rules),
                Content::Blocks => {
                    render_stray_text(txn, e, em, rules);
                    if depth < MAX_DEPTH {
                        for child in element_children(txn, e).into_iter().rev() {
                            stack.push(Work::Open(child, depth + 1));
                        }
                    }
                }
                Content::None => {}
            }
            return;
        }
        NodeRule::Declarative {
            tag,
            void,
            attrs,
            text,
            content,
        } => (tag, *void, attrs, text, *content),
    };

    em.push('<');
    em.push_str(tag);
    for (name, parts) in attrs {
        if let Some(value) = resolve_parts(parts, |r| xml_ref_attr(txn, e, r)) {
            em.push(' ');
            em.push_str(name);
            em.push_str("=\"");
            em.push_str(&escape_attr(&value));
            em.push('\"');
        }
    }
    em.push('>');
    if void {
        return;
    }
    if let Some(text) = text {
        if let Some(value) = resolve_parts(text, |r| xml_ref_attr(txn, e, r)) {
            em.push_str(&escape_text(&value));
        }
    }
    match content {
        Content::Inline => {
            render_inline(txn, e, 0, em, rules);
            em.push_str("</");
            em.push_str(tag);
            em.push('>');
        }
        Content::Blocks => {
            render_stray_text(txn, e, em, rules);
            stack.push(Work::CloseOwned(format!("</{tag}>")));
            if depth < MAX_DEPTH {
                for child in element_children(txn, e).into_iter().rev() {
                    stack.push(Work::Open(child, depth + 1));
                }
            }
        }
        Content::None => {
            em.push_str("</");
            em.push_str(tag);
            em.push('>');
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn open_container<T: ReadTxn>(
    txn: &T,
    e: &XmlElementRef,
    depth: usize,
    open: &str,
    close: &'static str,
    em: &mut Emitter,
    stack: &mut Vec<Work>,
    rules: &Rules,
) {
    em.push_str(open);
    push_block_children(txn, e, depth, close, em, stack, rules);
}

/// A table cell: `<th>`/`<td>` carrying colspan/rowspan (default 1, always
/// emitted, matching Tiptap).
#[allow(clippy::too_many_arguments)]
fn open_cell<T: ReadTxn>(
    txn: &T,
    e: &XmlElementRef,
    depth: usize,
    tag: &str,
    close: &'static str,
    em: &mut Emitter,
    stack: &mut Vec<Work>,
    rules: &Rules,
) {
    em.push('<');
    em.push_str(tag);
    em.push_str(" colspan=\"");
    em.push_str(&num_attr(txn, e, "colspan").unwrap_or(1).to_string());
    em.push_str("\" rowspan=\"");
    em.push_str(&num_attr(txn, e, "rowspan").unwrap_or(1).to_string());
    em.push_str("\">");
    push_block_children(txn, e, depth, close, em, stack, rules);
}

/// Defer a node's child *elements* onto the stack, closing tag below them, so
/// they render in order and the tag closes after. Any direct text runs render
/// first: schema-valid documents never put bare text in a container, but a
/// crafted one can, and dropping it would lose content. Past `MAX_DEPTH` the
/// children are dropped but the tag still closes, keeping the output well
/// formed.
#[allow(clippy::too_many_arguments)]
fn push_block_children<T: ReadTxn>(
    txn: &T,
    e: &XmlElementRef,
    depth: usize,
    close: &'static str,
    em: &mut Emitter,
    stack: &mut Vec<Work>,
    rules: &Rules,
) {
    render_stray_text(txn, e, em, rules);
    stack.push(Work::Close(close));
    if depth >= MAX_DEPTH {
        return;
    }
    for child in element_children(txn, e).into_iter().rev() {
        stack.push(Work::Open(child, depth + 1));
    }
}

/// Direct text runs jammed into a container (schema-valid documents have
/// none); rendered rather than dropped.
fn render_stray_text<T: ReadTxn>(txn: &T, e: &XmlElementRef, em: &mut Emitter, rules: &Rules) {
    for node in e.children(txn) {
        if let XmlOut::Text(t) = node {
            render_text_runs(txn, &t, em, rules);
        }
    }
}

fn element_children<T: ReadTxn>(txn: &T, e: &XmlElementRef) -> Vec<XmlElementRef> {
    e.children(txn)
        .filter_map(|c| match c {
            XmlOut::Element(el) => Some(el),
            _ => None,
        })
        .collect()
}

/// The node type (tag) of every element child, in document order — handed to
/// callback rules as `node.child_types` for the structural facts `attrs` and
/// the rendered content can't answer.
fn element_child_types<T: ReadTxn>(txn: &T, e: &XmlElementRef) -> Vec<String> {
    element_children(txn, e)
        .iter()
        .map(|el| el.tag().to_string())
        .collect()
}

/// Render a text block's inline content: text runs (with their marks) and
/// inline element nodes (hard breaks, inline images). A registered
/// rule wins over the built-in inline nodes here too. An unknown inline node
/// keeps its text instead of vanishing; `depth` caps that recursion on a
/// crafted nest of unknowns.
fn render_inline<T: ReadTxn>(
    txn: &T,
    e: &XmlElementRef,
    depth: usize,
    em: &mut Emitter,
    rules: &Rules,
) {
    for node in e.children(txn) {
        match node {
            XmlOut::Text(t) => render_text_runs(txn, &t, em, rules),
            XmlOut::Element(child) => {
                if let Some(rule) = rules.nodes.get(child.tag().as_ref()) {
                    render_rule_inline(txn, &child, rule, depth, em, rules);
                    continue;
                }
                match child.tag().as_ref() {
                    "hardBreak" | "hard_break" => em.push_str("<br>"),
                    "image" => render_image(txn, &child, em),
                    _ => {
                        if depth < MAX_DEPTH {
                            render_inline(txn, &child, depth + 1, em, rules);
                        }
                    }
                }
            }
            XmlOut::Fragment(_) => {}
        }
    }
}

/// A rule node in inline position (inside a text block). Unlike Lexical's
/// childless decorators, a ProseMirror inline node can hold real content, so
/// the content slot renders — as inline content, since there are no blocks
/// inside a text block (a blocks content slot behaves like inline here).
fn render_rule_inline<T: ReadTxn>(
    txn: &T,
    e: &XmlElementRef,
    rule: &NodeRule,
    depth: usize,
    em: &mut Emitter,
    rules: &Rules,
) {
    let (tag, void, attrs, text, content) = match rule {
        NodeRule::Callback { content } => {
            em.begin_frame();
            if *content != Content::None && depth < MAX_DEPTH {
                render_inline(txn, e, depth + 1, em, rules);
            }
            let captured = em.end_frame();
            em.emit_deferred(
                e.tag().to_string(),
                xml_attrs_json(txn, e),
                element_child_types(txn, e),
                captured,
            );
            return;
        }
        NodeRule::Declarative {
            tag,
            void,
            attrs,
            text,
            content,
        } => (tag, *void, attrs, text, *content),
    };
    em.push('<');
    em.push_str(tag);
    for (name, parts) in attrs {
        if let Some(value) = resolve_parts(parts, |r| xml_ref_attr(txn, e, r)) {
            em.push(' ');
            em.push_str(name);
            em.push_str("=\"");
            em.push_str(&escape_attr(&value));
            em.push('\"');
        }
    }
    em.push('>');
    if void {
        return;
    }
    if let Some(text) = text {
        if let Some(value) = resolve_parts(text, |r| xml_ref_attr(txn, e, r)) {
            em.push_str(&escape_text(&value));
        }
    }
    if content != Content::None && depth < MAX_DEPTH {
        render_inline(txn, e, depth + 1, em, rules);
    }
    em.push_str("</");
    em.push_str(tag);
    em.push('>');
}

/// Emit the formatted runs of a Y.XmlText, keeping marks shared by
/// adjacent runs open across them: `bold` then `bold italic` renders as
/// `<strong>a<em>b</em></strong>`, the way the editor's DOM serializer
/// keeps an active mark open into the next run, not as two sibling
/// `<strong>` wraps. Sharing is by identical opening tag, so a mark whose
/// attributes differ between runs (a different href, a different style)
/// never merges.
fn render_text_runs<T: ReadTxn>(txn: &T, t: &XmlTextRef, em: &mut Emitter, rules: &Rules) {
    let mut open: Vec<(String, String)> = Vec::new();
    for d in t.diff(txn, YChange::identity) {
        if let Out::Any(Any::String(s)) = &d.insert {
            let stack = run_stack(d.attributes.as_deref(), rules);
            let shared = open
                .iter()
                .zip(stack.iter())
                .take_while(|(a, b)| a == b)
                .count();
            for (_, close) in open.split_off(shared).into_iter().rev() {
                em.push_str(&close);
            }
            for (open_tag, _) in &stack[shared..] {
                em.push_str(open_tag);
            }
            open = stack;
            em.push_str(&escape_text(s));
        }
    }
    for (_, close) in open.into_iter().rev() {
        em.push_str(&close);
    }
}

/// The run's mark wrappers as (open tag, close tag) pairs, outermost
/// first: registered custom marks (reverse-alphabetical, so the last name
/// alphabetically is outermost), link, the textStyle span, then bold,
/// italic, strike, underline, highlight, and innermost
/// subscript/superscript — or `code` alone in their place.
fn run_stack(marks: Option<&Attrs>, rules: &Rules) -> Vec<(String, String)> {
    let Some(marks) = marks else {
        return Vec::new();
    };
    // Innermost first, reversed at the end.
    let mut stack: Vec<(String, String)> = Vec::new();
    let tag = |t: &str| (format!("<{t}>"), format!("</{t}>"));
    if has(marks, &["code"], rules) {
        stack.push(tag("code"));
    } else if !marks.contains_key("code") {
        // (A claimed `code` lands here too — on the run, but skipped by the
        // else-if: the rule replaces the wrap, via the custom marks below,
        // and code's exclusivity over the other formatting marks holds.)
        if has(marks, &["subscript", "sub"], rules) {
            stack.push(tag("sub"));
        } else if has(marks, &["superscript", "sup"], rules) {
            stack.push(tag("sup"));
        }
        if has(marks, &["highlight"], rules) {
            stack.push(tag("mark"));
        }
        if has(marks, &["underline", "u"], rules) {
            stack.push(tag("u"));
        }
        if has(marks, &["strike", "s"], rules) {
            stack.push(tag("s"));
        }
        if has(marks, &["italic", "em"], rules) {
            stack.push(tag("em"));
        }
        if has(marks, &["bold", "strong"], rules) {
            stack.push(tag("strong"));
        }
        if !rules.marks.contains_key("textStyle") {
            if let Some(Any::Map(style)) = marks.get("textStyle") {
                let css = text_style_css(style);
                if !css.is_empty() {
                    stack.push((
                        format!("<span style=\"{}\">", escape_attr(&css)),
                        "</span>".to_string(),
                    ));
                }
            }
        }
    }
    if !rules.marks.contains_key("link") {
        if let Some(Any::Map(link)) = marks.get("link") {
            stack.push((link_open(link), "</a>".to_string()));
        }
    }
    if !rules.marks.is_empty() {
        let code = marks.contains_key("code");
        let mut names: Vec<&str> = rules
            .marks
            .keys()
            .map(String::as_str)
            .filter(|name| marks.contains_key(*name))
            .filter(|name| !code || matches!(*name, "code" | "link"))
            .collect();
        names.sort_unstable();
        for name in names {
            let rule = &rules.marks[name];
            stack.push((
                custom_mark_open(rule, marks.get(name)),
                format!("</{}>", rule.tag),
            ));
        }
    }
    stack.reverse();
    stack
}

/// The opening tag for a registered custom mark. Custom marks sit outside
/// everything; a code run keeps its exclusivity under overrides too: only
/// the `code` and `link` claims themselves may wrap it, matching what the
/// built-in wraps allow.
fn custom_mark_open(rule: &MarkRule, value: Option<&Any>) -> String {
    let mut out = String::from("<");
    out.push_str(&rule.tag);
    for (attr, parts) in &rule.attrs {
        if let Some(v) = resolve_parts(parts, |r| mark_ref_attr(value, r)) {
            out.push(' ');
            out.push_str(attr);
            out.push_str("=\"");
            out.push_str(&escape_attr(&v));
            out.push('\"');
        }
    }
    out.push('>');
    out
}

/// An attribute reference on a custom mark: y-prosemirror stores mark attrs
/// as a map under the mark's name (bool `true` when the mark has none).
fn mark_ref_attr(value: Option<&Any>, name: &str) -> Option<String> {
    match value {
        Some(Any::Map(map)) => any_attr_string(map.get(name)?),
        _ => None,
    }
}

/// The `style` string for a textStyle mark (Tiptap's Color/FontFamily/etc.
/// extensions all store their value as a textStyle attribute). Attributes are
/// camelCase CSS property names; unset ones sit in the map as explicit nulls.
/// Keys sort alphabetically, which is the order Tiptap serializes (color
/// before font-family). Hex colors convert to rgb() because that's how they
/// come back out of the browser's style attribute; other values pass through.
fn text_style_css(style: &std::collections::HashMap<String, Any>) -> String {
    let mut pairs: Vec<_> = style
        .iter()
        .filter_map(|(k, v)| match v {
            Any::String(s) => Some((k, s.as_ref())),
            _ => None,
        })
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(b.0));
    let mut css = String::new();
    for (key, value) in pairs {
        if !css.is_empty() {
            css.push(' ');
        }
        // camelCase -> kebab-case: fontFamily -> font-family.
        for ch in key.chars() {
            if ch.is_ascii_uppercase() {
                css.push('-');
                css.push(ch.to_ascii_lowercase());
            } else {
                css.push(ch);
            }
        }
        css.push_str(": ");
        css.push_str(&hex_to_rgb(value).unwrap_or_else(|| value.to_string()));
        css.push(';');
    }
    css
}

/// `#rgb`/`#rrggbb` -> `rgb(r, g, b)`, matching the browser's style-attribute
/// serialization. Anything else (named colors, rgb()/hsl(), fonts) is None.
fn hex_to_rgb(value: &str) -> Option<String> {
    let hex = value.strip_prefix('#')?;
    // len() and the slices below are byte-based; non-ASCII input would panic
    // on a char boundary. Real hex never is, crafted input passes through.
    if !hex.is_ascii() {
        return None;
    }
    let (r, g, b) = match hex.len() {
        3 => {
            let d = |i: usize| u8::from_str_radix(&hex[i..=i].repeat(2), 16);
            (d(0).ok()?, d(1).ok()?, d(2).ok()?)
        }
        6 => {
            let d = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16);
            (d(0).ok()?, d(2).ok()?, d(4).ok()?)
        }
        _ => return None,
    };
    Some(format!("rgb({r}, {g}, {b})"))
}

/// The schemes a link may use, as Tiptap's link mark allows them. It
/// renders a link with any other scheme with an empty `href`, since a
/// `javascript:` link would run in the page.
const LINK_SCHEMES: [&str; 10] = [
    "http", "https", "ftp", "ftps", "mailto", "tel", "callto", "sms", "cid", "xmpp",
];

/// `<a>` with Tiptap's attribute order (target, rel, class, href, title),
/// skipping any that are absent or null.
fn link_open(link: &std::collections::HashMap<String, Any>) -> String {
    let mut out = String::from("<a");
    for key in ["target", "rel", "class", "href", "title"] {
        if let Some(Any::String(v)) = link.get(key) {
            let unsafe_href = key == "href"
                && url_scheme(v).is_some_and(|scheme| !LINK_SCHEMES.contains(&scheme.as_str()));
            out.push(' ');
            out.push_str(key);
            out.push_str("=\"");
            out.push_str(&escape_attr(if unsafe_href { "" } else { v }));
            out.push('"');
        }
    }
    out.push('>');
    out
}

/// `<img>` with attribute order src, alt, title, skipping absent/null ones.
fn render_image<T: ReadTxn>(txn: &T, e: &XmlElementRef, em: &mut Emitter) {
    em.push_str("<img");
    for (attr, html) in [("src", "src"), ("alt", "alt"), ("title", "title")] {
        if let Some(v) = str_attr(txn, e, attr) {
            em.push(' ');
            em.push_str(html);
            em.push_str("=\"");
            em.push_str(&escape_attr(&v));
            em.push('"');
        }
    }
    em.push('>');
}

/// A mark is present and not claimed by a registered rule for that stored
/// name (a rule overrides the built-in wrap).
fn has(marks: &Attrs, keys: &[&str], rules: &Rules) -> bool {
    keys.iter()
        .any(|k| marks.contains_key(*k) && !rules.marks.contains_key(*k))
}

fn has_element_child<T: ReadTxn>(txn: &T, e: &XmlElementRef) -> bool {
    e.children(txn).any(|c| matches!(c, XmlOut::Element(_)))
}

/// The concatenated text of a code block (no marks — code is plain text).
fn code_text<T: ReadTxn>(txn: &T, e: &XmlElementRef) -> String {
    let mut s = String::new();
    for node in e.children(txn) {
        if let XmlOut::Text(t) = node {
            for d in t.diff(txn, YChange::identity) {
                if let Out::Any(Any::String(run)) = &d.insert {
                    s.push_str(run);
                }
            }
        }
    }
    s
}

fn str_attr<T: ReadTxn>(txn: &T, e: &XmlElementRef, name: &str) -> Option<String> {
    match e.get_attribute(txn, name) {
        Some(Out::Any(Any::String(s))) => Some(s.to_string()),
        _ => None,
    }
}

fn num_attr<T: ReadTxn>(txn: &T, e: &XmlElementRef, name: &str) -> Option<i64> {
    match e.get_attribute(txn, name) {
        Some(Out::Any(Any::Number(Number::Int(n)))) => Some(n),
        Some(Out::Any(Any::Number(Number::Float(n)))) => Some(n as i64),
        _ => None,
    }
}

/// Text-content escaping, matching the browser serializer: `&`, `<`, `>`.
/// Public for splice callers. Values read from a deferred segment's
/// attributes come from collaborators, so escape anything you put into
/// markup.
pub fn escape_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Attribute-value escaping: text escaping plus `"`. Public for splice
/// callers, for document values interpolated into attribute positions.
pub fn escape_attr(s: &str) -> String {
    escape_text(s).replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_to_an_unsafe_scheme_has_an_empty_href() {
        let link = |href: &str| {
            link_open(&std::collections::HashMap::from([(
                "href".to_string(),
                Any::from(href),
            )]))
        };
        assert_eq!(
            link("https://example.com"),
            r#"<a href="https://example.com">"#
        );
        assert_eq!(link("ftp://example.com"), r#"<a href="ftp://example.com">"#);
        assert_eq!(link("javascript:alert(1)"), r#"<a href="">"#);
    }
    use std::collections::HashMap;
    use std::sync::Arc;
    use yrs::updates::decoder::Decode;
    use yrs::{Doc, Transact, Update, XmlElementPrelim, XmlTextPrelim};

    fn doc_from(bytes: &[u8]) -> Doc {
        let doc = Doc::new();
        doc.transact_mut()
            .apply_update(Update::decode_v1(bytes).unwrap())
            .unwrap();
        doc
    }

    fn marks(keys: &[&str]) -> Attrs {
        let mut a = Attrs::new();
        for k in keys {
            a.insert((*k).into(), Any::Bool(true));
        }
        a
    }

    /// Single-run rendering for the mark unit tests: the run's full
    /// open/close stack around the escaped text.
    fn render_run(text: &str, marks: Option<&Attrs>, rules: &Rules) -> String {
        let stack = run_stack(marks, rules);
        let mut html: String = stack.iter().map(|(open, _)| open.as_str()).collect();
        html.push_str(&escape_text(text));
        for (_, close) in stack.iter().rev() {
            html.push_str(close);
        }
        html
    }

    fn run(text: &str, marks: Option<&Attrs>) -> String {
        render_run(text, marks, &Rules::empty())
    }

    #[test]
    fn adjacent_runs_share_their_common_outer_marks() {
        use yrs::{Text, XmlFragment};
        let doc = Doc::new();
        let f = doc.get_or_insert_xml_fragment("default");
        let mut txn = doc.transact_mut();
        let p = f.insert(&mut txn, 0, XmlElementPrelim::empty("paragraph"));
        let t = p.insert(&mut txn, 0, XmlTextPrelim::new(""));
        let bold = marks(&["bold"]);
        let bold_em = marks(&["bold", "italic"]);
        t.insert_with_attributes(&mut txn, 0, "nested ", bold.clone());
        t.insert_with_attributes(&mut txn, 7, "deep", bold_em);
        t.insert_with_attributes(&mut txn, 11, " tail", bold);
        drop(txn);
        let txn = doc.transact();
        assert_eq!(
            render(&txn, &f).unwrap(),
            "<p><strong>nested <em>deep</em> tail</strong></p>",
            "shared outer marks stay open across adjacent runs"
        );
    }

    /// Core rendering of the captured Tiptap document, pinned as a golden
    /// (`.core.html`). The task list renders through the unknown-container
    /// fallback here (unwrapped children); the external truth — byte parity
    /// with the editor's own `getHTML()` — is held in `renderer.rs`, where
    /// `ProseMirror::tiptap` completes the schema. The fixture covers headings, every
    /// mark and combination, links, escaping, blockquote, nested bullet and
    /// ordered lists (with a `start`), a task list, code blocks with and
    /// without a language, a hard break, a horizontal rule, an image, and
    /// the trailing empty paragraph Tiptap keeps.
    #[test]
    fn core_rendering_of_the_tiptap_fixture_is_pinned() {
        let doc = doc_from(include_bytes!("fixtures/prosemirror_tiptap.bin"));
        let txn = doc.transact();
        let frag = txn.get_xml_fragment("default").unwrap();
        assert_eq!(
            render(&txn, &frag).unwrap(),
            include_str!("fixtures/prosemirror_tiptap.core.html")
        );
    }

    /// A table renders as tiptap-php's semantic form — `<table><tbody>` with
    /// colspan/rowspan cells — dropping the `<colgroup>`/`min-width` styling
    /// Tiptap's editor view adds (and which isn't in the CRDT).
    #[test]
    fn renders_a_table_as_semantic_html() {
        let doc = doc_from(include_bytes!("fixtures/prosemirror_table.bin"));
        let txn = doc.transact();
        let frag = txn.get_xml_fragment("default").unwrap();
        assert_eq!(
            render(&txn, &frag).unwrap(),
            include_str!("fixtures/prosemirror_table.html")
        );
    }

    #[test]
    fn marks_nest_in_tiptaps_serializer_order() {
        assert_eq!(run("x", None), "x");
        assert_eq!(run("x", Some(&marks(&["bold"]))), "<strong>x</strong>");
        assert_eq!(run("x", Some(&marks(&["italic"]))), "<em>x</em>");
        // bold wraps italic.
        assert_eq!(
            run("x", Some(&marks(&["italic", "bold"]))),
            "<strong><em>x</em></strong>"
        );
        // code excludes every other mark.
        assert_eq!(run("x", Some(&marks(&["code", "bold"]))), "<code>x</code>");
        // Full compatible stack, innermost sub to outermost bold.
        assert_eq!(
            run(
                "x",
                Some(&marks(&[
                    "bold",
                    "italic",
                    "strike",
                    "underline",
                    "highlight",
                    "subscript"
                ]))
            ),
            "<strong><em><s><u><mark><sub>x</sub></mark></u></s></em></strong>"
        );
        // Escaping happens before wrapping.
        assert_eq!(run("<&>", None), "&lt;&amp;&gt;");
    }

    #[test]
    fn renders_a_link_run_with_tiptaps_attribute_order() {
        let mut link = HashMap::new();
        link.insert(
            "href".to_string(),
            Any::String("https://e.com?a=1&b=2".into()),
        );
        link.insert("target".to_string(), Any::String("_blank".into()));
        link.insert("rel".to_string(), Any::String("noopener".into()));
        let mut a = Attrs::new();
        a.insert("link".into(), Any::Map(Arc::new(link)));
        assert_eq!(
            run("site", Some(&a)),
            "<a target=\"_blank\" rel=\"noopener\" href=\"https://e.com?a=1&amp;b=2\">site</a>"
        );

        // class and title (Link's remaining attrs) keep Tiptap's serialized
        // order: target, rel, class, href, title. Null-valued attrs skip.
        let mut link = HashMap::new();
        link.insert("href".to_string(), Any::String("https://d.example".into()));
        link.insert("class".to_string(), Any::String("doc-link".into()));
        link.insert("title".to_string(), Any::String("A Doc".into()));
        link.insert("target".to_string(), Any::Null);
        let mut a = Attrs::new();
        a.insert("link".into(), Any::Map(Arc::new(link)));
        assert_eq!(
            run("the doc", Some(&a)),
            "<a class=\"doc-link\" href=\"https://d.example\" title=\"A Doc\">the doc</a>"
        );
    }

    /// Core rendering of the captured mention document, pinned as a golden
    /// (`.core.html`). Mention is a Tiptap extension node — an atom with no
    /// children — so core renders it to nothing; parity with the editor's
    /// `getHTML()` is held in `renderer.rs` by `ProseMirror::tiptap`. The fixture
    /// holds one mention with a label, one with only an id, and a link
    /// carrying class and title.
    #[test]
    fn core_rendering_of_the_mention_fixture_is_pinned() {
        let doc = doc_from(include_bytes!("fixtures/prosemirror_mention.bin"));
        let txn = doc.transact();
        let frag = txn.get_xml_fragment("default").unwrap();
        assert_eq!(
            render(&txn, &frag).unwrap(),
            include_str!("fixtures/prosemirror_mention.core.html")
        );
    }

    /// textStyle (captured from Tiptap's Color/FontFamily extensions): hex
    /// colors come back out of the browser as rgb(), rgb() strings pass
    /// through, font-family joins the same span, and the span wraps outside
    /// bold.
    #[test]
    fn renders_the_captured_textstyle_document_byte_for_byte() {
        let doc = doc_from(include_bytes!("fixtures/prosemirror_textstyle.bin"));
        let txn = doc.transact();
        let frag = txn.get_xml_fragment("default").unwrap();
        assert_eq!(
            render(&txn, &frag).unwrap(),
            include_str!("fixtures/prosemirror_textstyle.html")
        );
    }

    #[test]
    fn text_style_converts_hex_and_kebab_cases_keys() {
        let mut style = HashMap::new();
        style.insert("color".to_string(), Any::String("#ff0000".into()));
        style.insert(
            "fontFamily".to_string(),
            Any::String("Georgia, serif".into()),
        );
        style.insert("fontSize".to_string(), Any::Null); // unset: skipped
        assert_eq!(
            text_style_css(&style),
            "color: rgb(255, 0, 0); font-family: Georgia, serif;"
        );

        assert_eq!(hex_to_rgb("#0f8"), Some("rgb(0, 255, 136)".to_string()));
        assert_eq!(hex_to_rgb("rebeccapurple"), None);
        assert_eq!(hex_to_rgb("#12345"), None);
        // Multibyte input must pass through, not panic on a byte-slice
        // boundary ("日" is one char, three bytes — it enters the 3 arm).
        assert_eq!(hex_to_rgb("#日"), None);
        assert_eq!(hex_to_rgb("#日本"), None);
    }

    /// A known container with bare text jammed directly into it (schema-valid
    /// documents never do this) keeps the text instead of dropping it.
    #[test]
    fn a_known_container_keeps_stray_direct_text() {
        let doc = Doc::new();
        let frag = doc.get_or_insert_xml_fragment("default");
        {
            let mut txn = doc.transact_mut();
            let bq = frag.push_back(&mut txn, XmlElementPrelim::empty("blockquote"));
            bq.push_back(&mut txn, XmlTextPrelim::new("stray"));
            let p = bq.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
            p.push_back(&mut txn, XmlTextPrelim::new("body"));
        }
        let txn = doc.transact();
        assert_eq!(
            render(&txn, &frag).unwrap(),
            "<blockquote>stray<p>body</p></blockquote>"
        );
    }

    /// prosemirror-schema-basic's `code` mark has no excludes, so a code run
    /// can also carry a link; the link must survive. (Tiptap's Code mark
    /// excludes everything, so this shape only comes from schema-basic docs.)
    #[test]
    fn a_code_run_keeps_its_link() {
        let mut link = HashMap::new();
        link.insert("href".to_string(), Any::String("https://e.com".into()));
        let mut a = Attrs::new();
        a.insert("code".into(), Any::Map(Arc::new(HashMap::new())));
        a.insert("link".into(), Any::Map(Arc::new(link)));
        assert_eq!(
            run("x", Some(&a)),
            "<a href=\"https://e.com\"><code>x</code></a>"
        );
    }

    /// An unknown block holding both text and child blocks keeps the text.
    #[test]
    fn an_unknown_block_with_mixed_content_keeps_its_text() {
        let doc = Doc::new();
        let frag = doc.get_or_insert_xml_fragment("default");
        {
            let mut txn = doc.transact_mut();
            let callout = frag.push_back(&mut txn, XmlElementPrelim::empty("callout"));
            callout.push_back(&mut txn, XmlTextPrelim::new("intro"));
            let p = callout.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
            p.push_back(&mut txn, XmlTextPrelim::new("body"));
        }
        let txn = doc.transact();
        assert_eq!(render(&txn, &frag).unwrap(), "intro<p>body</p>");
    }

    /// An unknown inline node keeps its text instead of vanishing.
    #[test]
    fn an_unknown_inline_node_keeps_its_text() {
        let doc = Doc::new();
        let frag = doc.get_or_insert_xml_fragment("default");
        {
            let mut txn = doc.transact_mut();
            let p = frag.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
            p.push_back(&mut txn, XmlTextPrelim::new("see "));
            let custom = p.push_back(&mut txn, XmlElementPrelim::empty("customInline"));
            custom.push_back(&mut txn, XmlTextPrelim::new("kept"));
            p.push_back(&mut txn, XmlTextPrelim::new(" here"));
        }
        let txn = doc.transact();
        assert_eq!(render(&txn, &frag).unwrap(), "<p>see kept here</p>");
    }

    /// The prosemirror-schema-basic spellings (snake_case nodes, `strong`/`em`
    /// marks) render the same as Tiptap's camelCase.
    #[test]
    fn accepts_prosemirror_basic_schema_names() {
        let doc = Doc::new();
        let frag = doc.get_or_insert_xml_fragment("default");
        {
            let mut txn = doc.transact_mut();
            let bq = frag.push_back(&mut txn, XmlElementPrelim::empty("blockquote"));
            let p = bq.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
            let t = p.push_back(&mut txn, XmlTextPrelim::new("hi bold it"));
            t.format(&mut txn, 3, 4, marks(&["strong"]));
            t.format(&mut txn, 8, 2, marks(&["em"]));
        }
        let txn = doc.transact();
        assert_eq!(
            render(&txn, &frag).unwrap(),
            "<blockquote><p>hi <strong>bold</strong> <em>it</em></p></blockquote>"
        );
    }

    #[test]
    fn a_lexical_shaped_root_is_refused() {
        // A Lexical doc stores blocks as XmlText carrying `__type`. That's a
        // different schema; render must return None, not a garbled document.
        let doc = Doc::new();
        // Create both roots before opening the read transaction:
        // get_or_insert_* opens its own write transaction, which would deadlock
        // against a live read guard.
        let frag = doc.get_or_insert_xml_fragment("root");
        let empty = doc.get_or_insert_xml_fragment("empty");
        {
            let mut txn = doc.transact_mut();
            let block = frag.push_back(&mut txn, XmlTextPrelim::new("hello"));
            block.insert_attribute(&mut txn, "__type", "paragraph");
        }
        let txn = doc.transact();
        assert_eq!(render(&txn, &frag), None);
        // An empty root is fine.
        assert_eq!(render(&txn, &empty).as_deref(), Some(""));
    }

    #[test]
    fn deeply_nested_blocks_do_not_overflow_the_stack() {
        // The walk is on the heap, so nesting that would blow a small native
        // stack under recursion renders fine. Built and rendered on a 512 KiB
        // thread so it can't pass just by having room to spare.
        std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(|| {
                let doc = Doc::new();
                let frag = doc.get_or_insert_xml_fragment("default");
                {
                    let mut txn = doc.transact_mut();
                    let mut cursor =
                        frag.push_back(&mut txn, XmlElementPrelim::empty("blockquote"));
                    for _ in 0..20_000 {
                        cursor = cursor.push_back(&mut txn, XmlElementPrelim::empty("blockquote"));
                    }
                    let p = cursor.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
                    p.push_back(&mut txn, XmlTextPrelim::new("deep"));
                }
                let txn = doc.transact();
                let html = render(&txn, &frag).expect("prosemirror-shaped");
                assert_eq!(
                    html.matches("<blockquote>").count(),
                    html.matches("</blockquote>").count()
                );
                assert!(html.contains("<p>deep</p>") || html.contains("<blockquote>"));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn escaping_matches_the_browser_serializer() {
        assert_eq!(escape_text(r#"<a & "b">"#), r#"&lt;a &amp; "b"&gt;"#);
        assert_eq!(
            escape_attr(r#"<a & "b">"#),
            r#"&lt;a &amp; &quot;b&quot;&gt;"#
        );
    }

    /// A declarative node rule renders natively: tag, attribute refs resolved
    /// from the node's attrs, and a blocks content slot. Rules can also
    /// override a built-in (paragraph here).
    #[test]
    fn a_declarative_rule_renders_and_can_override_a_builtin() {
        let rules = Rules::parse(
            r#"{ "nodes": {
                 "callout": { "tag": "aside",
                              "attrs": [["class", [{"lit": "callout callout--"}, {"ref": "kind"}]]],
                              "content": "blocks" },
                 "paragraph": { "tag": "div", "attrs": [["class", [{"lit": "para"}]]] } } }"#,
        )
        .unwrap();
        let doc = Doc::new();
        let frag = doc.get_or_insert_xml_fragment("default");
        {
            let mut txn = doc.transact_mut();
            let callout = frag.push_back(&mut txn, XmlElementPrelim::empty("callout"));
            callout.insert_attribute(&mut txn, "kind", "warning");
            let p = callout.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
            p.push_back(&mut txn, XmlTextPrelim::new("careful"));
        }
        let txn = doc.transact();
        let segs = render_segments(&txn, &frag, &rules).unwrap();
        assert_eq!(
            yjs_html_core::flatten(segs).into_html().unwrap(),
            "<aside class=\"callout callout--warning\"><div class=\"para\">careful</div></aside>"
        );
    }

    /// A callback rule defers: the node comes back as a Deferred segment with
    /// its attrs as JSON and its children already rendered.
    #[test]
    fn a_callback_rule_emits_a_deferred_segment_with_rendered_content() {
        let rules = Rules::parse(
            r#"{ "nodes": { "videoEmbed": { "callback": true, "content": "blocks" } } }"#,
        )
        .unwrap();
        let doc = Doc::new();
        let frag = doc.get_or_insert_xml_fragment("default");
        {
            let mut txn = doc.transact_mut();
            let intro = frag.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
            intro.push_back(&mut txn, XmlTextPrelim::new("watch:"));
            let video = frag.push_back(&mut txn, XmlElementPrelim::empty("videoEmbed"));
            video.insert_attribute(&mut txn, "src", "https://v.example/1");
            let caption = video.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
            caption.push_back(&mut txn, XmlTextPrelim::new("the caption"));
        }
        let txn = doc.transact();
        let segs = render_segments(&txn, &frag, &rules).unwrap();
        assert_eq!(segs.len(), 2);
        assert!(matches!(&segs[0], Segment::Html(s) if s == "<p>watch:</p>"));
        let Segment::Deferred {
            node_type,
            attrs_json,
            child_types,
            content,
        } = &segs[1]
        else {
            panic!("expected a deferred segment");
        };
        assert_eq!(node_type, "videoEmbed");
        assert_eq!(attrs_json, r#"{"src":"https://v.example/1"}"#);
        assert_eq!(child_types, &["paragraph"]);
        assert!(matches!(&content[0], Segment::Html(s) if s == "<p>the caption</p>"));
    }

    /// Discovery reports facts per type, and an unknown type annotates as
    /// unhandled (null) — the signal a rule author filters for.
    #[test]
    fn node_type_discovery_reports_unknown_types_as_unhandled() {
        let doc = Doc::new();
        let frag = doc.get_or_insert_xml_fragment("default");
        {
            let mut txn = doc.transact_mut();
            let callout = frag.push_back(&mut txn, XmlElementPrelim::empty("callout"));
            callout.insert_attribute(&mut txn, "kind", "warning");
            let p = callout.push_back(&mut txn, XmlElementPrelim::empty("paragraph"));
            p.push_back(&mut txn, XmlTextPrelim::new("body"));
        }
        let txn = doc.transact();
        let map = collect_node_types(&txn, &frag).unwrap();
        let json = yjs_html_core::type_map_json(&map, |ty| {
            if is_builtin(ty) {
                Some("builtin")
            } else {
                None
            }
        });
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["callout"]["handled"], serde_json::Value::Null);
        assert_eq!(v["callout"]["attrs"][0], "kind");
        assert_eq!(v["callout"]["children"][0], "paragraph");
        assert_eq!(v["paragraph"]["handled"], "builtin");
        assert_eq!(v["paragraph"]["text"], true);
    }

    /// A custom mark claims its stored name from the built-ins and wraps
    /// outside everything, attribute refs resolving against the mark's map.
    #[test]
    fn a_custom_mark_overrides_the_builtin_and_wraps_outermost() {
        let rules = Rules::parse(
            r#"{ "marks": {
                 "comment": { "tag": "span", "attrs": [["data-comment-id", [{"ref": "id"}]]] },
                 "bold": { "tag": "b" } } }"#,
        )
        .unwrap();
        let mut comment = HashMap::new();
        comment.insert("id".to_string(), Any::String("c1".into()));
        let mut a = Attrs::new();
        a.insert("bold".into(), Any::Bool(true));
        a.insert("italic".into(), Any::Bool(true));
        a.insert("comment".into(), Any::Map(Arc::new(comment)));
        assert_eq!(
            render_run("x", Some(&a), &rules),
            "<span data-comment-id=\"c1\"><b><em>x</em></b></span>"
        );

        // Overriding code replaces only its tag: the other
        // formatting marks stay excluded.
        let kbd = Rules::parse(r#"{ "marks": { "code": { "tag": "kbd" } } }"#).unwrap();
        let mut a = Attrs::new();
        a.insert("code".into(), Any::Bool(true));
        a.insert("bold".into(), Any::Bool(true));
        assert_eq!(render_run("x", Some(&a), &kbd), "<kbd>x</kbd>");
    }

    /// The exclusivity holds from the other direction too: a claimed
    /// formatting mark must not sneak onto a code run through the custom
    /// wrap when the built-in wrap would have excluded it.
    #[test]
    fn a_claimed_formatting_mark_stays_excluded_on_a_code_run() {
        let rules = Rules::parse(r#"{ "marks": { "bold": { "tag": "b" } } }"#).unwrap();
        let mut a = Attrs::new();
        a.insert("code".into(), Any::Bool(true));
        a.insert("bold".into(), Any::Bool(true));
        assert_eq!(render_run("x", Some(&a), &rules), "<code>x</code>");

        // The link claim is the exception, matching the built-in behavior
        // (schema-basic can produce code+link; the href must survive).
        let link_rule =
            Rules::parse(r#"{ "marks": { "link": { "tag": "a", "attrs": [["href", [{"ref": "href"}]]] }, "bold": { "tag": "b" } } }"#)
                .unwrap();
        let mut link = HashMap::new();
        link.insert("href".to_string(), Any::String("https://e.com".into()));
        let mut a = Attrs::new();
        a.insert("code".into(), Any::Bool(true));
        a.insert("bold".into(), Any::Bool(true));
        a.insert("link".into(), Any::Map(Arc::new(link)));
        assert_eq!(
            render_run("x", Some(&a), &link_rule),
            "<a href=\"https://e.com\"><code>x</code></a>"
        );
    }
}
