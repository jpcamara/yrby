//! [`ProseMirror`]: a renderer you set up once and point at documents, with
//! Tiptap's schema available as a preset.

use yjs_html_core::{AttrPart, Content, MarkRule, Node, NodeRule, RuleSet, Rules};
use yrs::{Doc, ReadTxn, Transact, XmlFragmentRef};

use crate::{collect_node_types, escape_attr, escape_text, is_builtin, render_segments, text};

/// Renders ProseMirror documents to HTML and plain text.
///
/// [`ProseMirror::new`] covers core ProseMirror: prosemirror-schema-basic,
/// the prosemirror-tables family, and the full mark set.
/// [`ProseMirror::tiptap`] adds Tiptap's extension nodes, and its output
/// matches a Tiptap editor's own `getHTML()` byte for byte on the fixture
/// documents. Rules you add are checked first, so they can add a node type or
/// change how a built-in one renders.
///
/// ```
/// use prosemirror_yjs_html::ProseMirror;
/// use yrs::Doc;
///
/// let doc = Doc::new(); // load your stored update into it
/// let tiptap = ProseMirror::tiptap();
/// let html = tiptap.to_html(&doc); // None: this document has no "default" root yet
/// # assert!(html.is_none());
/// ```
#[derive(Clone, Default)]
pub struct ProseMirror {
    set: RuleSet,
}

impl ProseMirror {
    /// The root name Tiptap's Collaboration extension uses.
    pub const ROOT: &'static str = "default";

    /// Core ProseMirror, with no editor-specific nodes.
    pub fn new() -> Self {
        Self::default()
    }

    /// Core ProseMirror plus Tiptap's extension nodes: task lists, mentions,
    /// and the details family. Tiptap's marks (underline, highlight,
    /// subscript, superscript, text style) are part of the core renderer.
    pub fn tiptap() -> Self {
        let mut set = RuleSet::new();
        set.rule(
            "taskList",
            element("ul", &[("data-type", "taskList")], Content::Blocks),
        );
        set.callback("taskItem", Content::Blocks, task_item);
        set.callback("mention", Content::Inline, mention);
        set.callback("details", Content::Blocks, details);
        set.rule("detailsSummary", element("summary", &[], Content::Inline));
        set.rule(
            "detailsContent",
            element("div", &[("data-type", "detailsContent")], Content::Blocks),
        );
        ProseMirror { set }
    }

    /// Adds a declarative rule for a node type: markup as data, rendered
    /// inside the document read.
    pub fn rule(mut self, node_type: &str, rule: NodeRule) -> Self {
        self.set.rule(node_type, rule);
        self
    }

    /// Adds a function that renders a node type. `content` says what renders
    /// into [`Node::content`]: [`Content::Inline`] for formatted text,
    /// [`Content::Blocks`] for child blocks, [`Content::None`] for a leaf.
    /// The function's return value goes into the output as it is, so escape
    /// any stored value you put in it ([`escape_text`], [`escape_attr`]).
    pub fn node(
        mut self,
        node_type: &str,
        content: Content,
        render: impl Fn(&Node) -> String + Send + Sync + 'static,
    ) -> Self {
        self.set.callback(node_type, content, render);
        self
    }

    /// Adds a rule for a mark: a wrapping tag with attributes read from the
    /// mark's own values.
    pub fn mark(mut self, name: &str, rule: MarkRule) -> Self {
        self.set.mark(name, rule);
        self
    }

    /// Adds a whole set of rules, such as one parsed from JSON with
    /// [`Rules::parse`].
    pub fn rules(mut self, rules: Rules) -> Self {
        self.set.extend(rules);
        self
    }

    /// The document's `"default"` root as HTML. `None` when the document has
    /// no such root or the root isn't ProseMirror-shaped, such as a Lexical
    /// document.
    pub fn to_html(&self, doc: &Doc) -> Option<String> {
        self.to_html_in(doc, Self::ROOT)
    }

    /// [`ProseMirror::to_html`] for another root name.
    pub fn to_html_in(&self, doc: &Doc, root: &str) -> Option<String> {
        // The read finishes before any callback runs, so a callback never
        // holds the document.
        let segments = {
            let txn = doc.transact();
            let fragment = txn.get_xml_fragment(root)?;
            render_segments(&txn, &fragment, self.set.rules())?
        };
        Some(self.set.finish(segments))
    }

    /// HTML for a fragment you already hold a transaction on. Callbacks run
    /// while that transaction is open.
    pub fn render<T: ReadTxn>(&self, txn: &T, fragment: &XmlFragmentRef) -> Option<String> {
        render_segments(txn, fragment, self.set.rules()).map(|segments| self.set.finish(segments))
    }

    /// The document's `"default"` root as plain text, one line per block, for
    /// search indexes and previews. `None` in the same cases as
    /// [`ProseMirror::to_html`].
    pub fn to_text(&self, doc: &Doc) -> Option<String> {
        self.to_text_in(doc, Self::ROOT)
    }

    /// [`ProseMirror::to_text`] for another root name.
    pub fn to_text_in(&self, doc: &Doc, root: &str) -> Option<String> {
        let txn = doc.transact();
        let fragment = txn.get_xml_fragment(root)?;
        text(&txn, &fragment)
    }

    /// The node types in the document that neither the built-in schema nor a
    /// rule covers, sorted. An unknown node still renders its text and child
    /// blocks, without markup of its own. Empty when everything is covered,
    /// and when [`ProseMirror::to_html`] would return `None`.
    pub fn unknown_types(&self, doc: &Doc) -> Vec<String> {
        self.unknown_types_in(doc, Self::ROOT)
    }

    /// [`ProseMirror::unknown_types`] for another root name.
    pub fn unknown_types_in(&self, doc: &Doc, root: &str) -> Vec<String> {
        let txn = doc.transact();
        let Some(fragment) = txn.get_xml_fragment(root) else {
            return Vec::new();
        };
        collect_node_types(&txn, &fragment)
            .unwrap_or_default()
            .into_keys()
            .filter(|ty| !is_builtin(ty) && !self.set.covers(ty))
            .collect()
    }
}

/// A declarative rule with fixed attribute values.
fn element(tag: &str, attrs: &[(&str, &str)], content: Content) -> NodeRule {
    NodeRule::Declarative {
        tag: tag.to_string(),
        void: false,
        attrs: attrs
            .iter()
            .map(|(name, value)| (name.to_string(), vec![AttrPart::Lit(value.to_string())]))
            .collect(),
        text: None,
        content,
    }
}

/// Tiptap's TaskItem markup: the `data-checked` flag (false when unset), a
/// label wrapping the checkbox, and the item's body in a div.
fn task_item(node: &Node) -> String {
    let checked = node.is_true("checked");
    let mut out = format!(r#"<li data-checked="{checked}" data-type="taskItem">"#);
    out.push_str(r#"<label><input type="checkbox""#);
    if checked {
        out.push_str(r#" checked="checked""#);
    }
    out.push_str("><span></span></label><div>");
    out.push_str(&node.content);
    out.push_str("</div></li>");
    out
}

/// Tiptap's Mention extension with no app-configured HTMLAttributes: the data
/// attributes that are set, the suggestion character, and the label as the
/// text, or the id when there is no label.
fn mention(node: &Node) -> String {
    let char = match node.attrs.get("mentionSuggestionChar") {
        None | Some(serde_json::Value::Null | serde_json::Value::Bool(false)) => "@".to_string(),
        Some(_) => node.text("mentionSuggestionChar").unwrap_or_default(),
    };
    let mut out = String::from(r#"<span data-type="mention""#);
    for key in ["id", "label"] {
        if let Some(value) = node.text(key) {
            out.push_str(&format!(r#" data-{key}="{}""#, escape_attr(&value)));
        }
    }
    out.push_str(&format!(
        r#" data-mention-suggestion-char="{}">"#,
        escape_attr(&char)
    ));
    out.push_str(&escape_text(&char));
    let name = node.text("label").or_else(|| node.text("id"));
    out.push_str(&escape_text(&name.unwrap_or_default()));
    out.push_str("</span>");
    out
}

/// The details family follows tiptap-php's renderHTML. Tiptap's own
/// extension is Pro-only, so there is no free `getHTML()` to capture.
fn details(node: &Node) -> String {
    let open = if node.is_true("open") {
        r#" open="open""#
    } else {
        ""
    };
    format!("<details{open}>{}</details>", node.content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yrs::updates::decoder::Decode;
    use yrs::{Update, Xml, XmlElementPrelim, XmlFragment, XmlTextPrelim};

    fn doc_from(bytes: &[u8]) -> Doc {
        let doc = Doc::new();
        doc.transact_mut()
            .apply_update(Update::decode_v1(bytes).unwrap())
            .unwrap();
        doc
    }

    /// The pair was captured from one live Tiptap editor: the `.bin` is its
    /// synced Yjs state and the `.html` is its own `getHTML()`.
    #[test]
    fn tiptap_matches_the_editors_own_html_byte_for_byte() {
        let doc = doc_from(include_bytes!("fixtures/prosemirror_tiptap.bin"));
        let expected = include_str!("fixtures/prosemirror_tiptap.html");

        assert_eq!(ProseMirror::tiptap().to_html(&doc).unwrap(), expected);
        assert_eq!(
            ProseMirror::tiptap().to_html_in(&doc, "default").unwrap(),
            expected
        );
    }

    #[test]
    fn tiptap_renders_task_lists() {
        let doc = doc_from(include_bytes!("fixtures/prosemirror_tiptap.bin"));
        let html = ProseMirror::tiptap().to_html(&doc).unwrap();

        assert!(html.contains(
            r#"<li data-checked="true" data-type="taskItem"><label><input type="checkbox" checked="checked">"#
        ));
        assert!(ProseMirror::tiptap().unknown_types(&doc).is_empty());
        assert!(
            ProseMirror::new()
                .unknown_types(&doc)
                .contains(&"taskItem".to_string())
        );
    }

    #[test]
    fn tiptap_renders_mentions() {
        let doc = doc_from(include_bytes!("fixtures/prosemirror_mention.bin"));
        let html = ProseMirror::tiptap().to_html(&doc).unwrap();

        assert_eq!(html, include_str!("fixtures/prosemirror_mention.html"));
        assert!(html.contains(r#"<span data-type="mention" data-id="u42" data-label="Alice""#));
        assert!(html.contains(">@Alice</span>"));
        assert!(
            html.contains(">@u7</span>"),
            "no label falls back to the id"
        );
    }

    #[test]
    fn tiptap_renders_the_details_family() {
        let doc = doc_from(include_bytes!("fixtures/prosemirror_details.bin"));
        let html = ProseMirror::tiptap().to_html(&doc).unwrap();

        assert_eq!(html, include_str!("fixtures/prosemirror_details.html"));
        assert!(html.contains(r#"<details open="open"><summary>More info</summary>"#));
    }

    #[test]
    fn tiptap_renders_tables_and_text_styles() {
        for (bin, html) in [
            (
                &include_bytes!("fixtures/prosemirror_table.bin")[..],
                include_str!("fixtures/prosemirror_table.html"),
            ),
            (
                &include_bytes!("fixtures/prosemirror_textstyle.bin")[..],
                include_str!("fixtures/prosemirror_textstyle.html"),
            ),
        ] {
            assert_eq!(ProseMirror::tiptap().to_html(&doc_from(bin)).unwrap(), html);
        }
    }

    #[test]
    fn a_missing_root_and_a_foreign_document_give_none() {
        let tiptap = ProseMirror::tiptap();
        assert_eq!(tiptap.to_html(&Doc::new()), None);
        assert_eq!(tiptap.to_text(&Doc::new()), None);
        assert!(tiptap.unknown_types(&Doc::new()).is_empty());

        // Lexical stores each block as a Y.XmlText stamped with a __type.
        let lexical = Doc::new();
        let root = lexical.get_or_insert_xml_fragment("root");
        let mut txn = lexical.transact_mut();
        let block = root.insert(&mut txn, 0, XmlTextPrelim::new("hi"));
        block.insert_attribute(&mut txn, "__type", "paragraph");
        drop(txn);
        assert_eq!(tiptap.to_html_in(&lexical, "root"), None);
        assert_eq!(tiptap.to_text_in(&lexical, "root"), None);
    }

    fn doc_with_a_callout() -> Doc {
        let doc = Doc::new();
        let root = doc.get_or_insert_xml_fragment("default");
        let mut txn = doc.transact_mut();
        let callout = root.insert(&mut txn, 0, XmlElementPrelim::empty("callout"));
        callout.insert_attribute(&mut txn, "kind", "warning");
        let paragraph = callout.insert(&mut txn, 0, XmlElementPrelim::empty("paragraph"));
        paragraph.insert(&mut txn, 0, XmlTextPrelim::new("Mind <this>"));
        drop(txn);
        doc
    }

    #[test]
    fn an_apps_rules_add_node_types() {
        let doc = doc_with_a_callout();

        let unknown = ProseMirror::tiptap();
        assert_eq!(unknown.unknown_types(&doc), ["callout"]);
        assert_eq!(unknown.to_html(&doc).unwrap(), "<p>Mind &lt;this&gt;</p>");

        let with_callback = ProseMirror::tiptap().node("callout", Content::Blocks, |node| {
            format!(
                r#"<aside class="callout--{}">{}</aside>"#,
                escape_attr(&node.text("kind").unwrap_or_default()),
                node.content
            )
        });
        assert!(with_callback.unknown_types(&doc).is_empty());
        assert_eq!(
            with_callback.to_html(&doc).unwrap(),
            r#"<aside class="callout--warning"><p>Mind &lt;this&gt;</p></aside>"#
        );

        let from_json = ProseMirror::tiptap().rules(
            Rules::parse(
                r#"{"nodes": {"callout": {"tag": "aside", "content": "blocks",
                    "attrs": [["class", [{"lit": "callout--"}, {"ref": "kind"}]]]}}}"#,
            )
            .unwrap(),
        );
        assert_eq!(
            from_json.to_html(&doc).unwrap(),
            with_callback.to_html(&doc).unwrap()
        );
    }

    #[test]
    fn an_apps_rule_replaces_a_tiptap_one() {
        let doc = doc_from(include_bytes!("fixtures/prosemirror_mention.bin"));
        let tiptap = ProseMirror::tiptap().node("mention", Content::None, |node| {
            format!(
                r#"<a href="/people/{}">{}</a>"#,
                escape_attr(&node.text("id").unwrap_or_default()),
                escape_text(&node.text("label").unwrap_or_default())
            )
        });

        let html = tiptap.to_html(&doc).unwrap();
        assert!(html.contains(r#"<a href="/people/u42">Alice</a>"#));
        assert!(!html.contains("data-type=\"mention\""));
    }

    #[test]
    fn rendering_with_a_transaction_you_hold() {
        let doc = doc_from(include_bytes!("fixtures/prosemirror_tiptap.bin"));
        let txn = doc.transact();
        let fragment = txn.get_xml_fragment("default").unwrap();

        assert_eq!(
            ProseMirror::tiptap().render(&txn, &fragment).unwrap(),
            include_str!("fixtures/prosemirror_tiptap.html")
        );
    }
}
