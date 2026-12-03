//! [`Lexical`]: a renderer you set up once and point at documents.

use yjs_html_core::{Content, Node, NodeRule, RuleSet, Rules};
use yrs::{Doc, ReadTxn, Transact, XmlFragmentRef};

use crate::{collect_node_types, is_builtin, render_segments, text};

/// Renders Lexical documents to HTML and plain text.
///
/// It covers core Lexical: paragraphs, headings, quotes, code, lists, tables,
/// links, and text formatting. Lexical has no standard HTML output of its
/// own, because each editor built on it sets up its own nodes and its own
/// export. So an editor's own node types come in as rules. Rules you add are
/// checked first, so they can add a node type or change how a built-in one
/// renders.
///
/// ```
/// use lexical_yjs_html::Lexical;
/// use yrs::Doc;
///
/// let doc = Doc::new(); // load your stored update into it
/// let lexical = Lexical::new();
/// let html = lexical.to_html(&doc); // None: this document has no "root" yet
/// # assert!(html.is_none());
/// ```
#[derive(Clone, Default)]
pub struct Lexical {
    set: RuleSet,
}

impl Lexical {
    /// Lexical's standard root name for collaboration.
    pub const ROOT: &'static str = "root";

    /// Core Lexical, with no rules.
    pub fn new() -> Self {
        Self::default()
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
    /// any stored value you put in it ([`crate::escape_text`],
    /// [`crate::escape_attr`]).
    pub fn node(
        mut self,
        node_type: &str,
        content: Content,
        render: impl Fn(&Node) -> String + Send + Sync + 'static,
    ) -> Self {
        self.set.callback(node_type, content, render);
        self
    }

    /// Adds a whole set of rules, such as one parsed from JSON with
    /// [`Rules::parse`].
    pub fn rules(mut self, rules: Rules) -> Self {
        self.set.extend(rules);
        self
    }

    /// The document's `"root"` as HTML. `None` when the document has no such
    /// root or the root isn't Lexical-shaped, such as a ProseMirror document.
    pub fn to_html(&self, doc: &Doc) -> Option<String> {
        self.to_html_in(doc, Self::ROOT)
    }

    /// [`Lexical::to_html`] for another root name. Some editors name the root
    /// after the editor instance.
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

    /// The document's `"root"` as plain text, one line per block, for search
    /// indexes and previews. `None` in the same cases as
    /// [`Lexical::to_html`].
    pub fn to_text(&self, doc: &Doc) -> Option<String> {
        self.to_text_in(doc, Self::ROOT)
    }

    /// [`Lexical::to_text`] for another root name.
    pub fn to_text_in(&self, doc: &Doc, root: &str) -> Option<String> {
        let txn = doc.transact();
        let fragment = txn.get_xml_fragment(root)?;
        text(&txn, &fragment)
    }

    /// The node types in the document that neither the built-in schema nor a
    /// rule covers, sorted. An unknown container or inline wrapper renders
    /// its children without markup of its own, so its text stays. An unknown
    /// decorator renders nothing. Empty when everything is covered, and when
    /// [`Lexical::to_html`] would return `None`.
    pub fn unknown_types(&self, doc: &Doc) -> Vec<String> {
        self.unknown_types_in(doc, Self::ROOT)
    }

    /// [`Lexical::unknown_types`] for another root name.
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

#[cfg(test)]
mod tests {
    use super::*;
    use yjs_html_core::AttrPart;
    use yrs::updates::decoder::Decode;
    use yrs::{Update, XmlElementPrelim, XmlFragment, XmlTextPrelim};

    fn doc_from(bytes: &[u8]) -> Doc {
        let doc = Doc::new();
        doc.transact_mut()
            .apply_update(Update::decode_v1(bytes).unwrap())
            .unwrap();
        doc
    }

    /// The fixtures were captured from a Lexxy editor, so they hold node
    /// types core Lexical doesn't know.
    fn full() -> Doc {
        doc_from(include_bytes!("fixtures/lexxy_full.bin"))
    }

    #[test]
    fn to_html_is_the_core_rendering() {
        for (bin, html) in [
            (
                &include_bytes!("fixtures/lexxy_full.bin")[..],
                include_str!("fixtures/lexxy_full.core.html"),
            ),
            (
                &include_bytes!("fixtures/lexxy_torture.bin")[..],
                include_str!("fixtures/lexxy_torture.core.html"),
            ),
            (
                &include_bytes!("fixtures/lexxy_gallery.bin")[..],
                include_str!("fixtures/lexxy_gallery.core.html"),
            ),
        ] {
            assert_eq!(
                Lexical::new().to_html(&doc_from(bin)).unwrap(),
                html.trim_end()
            );
        }
    }

    #[test]
    fn rendering_with_a_transaction_you_hold() {
        let doc = full();
        let txn = doc.transact();
        let fragment = txn.get_xml_fragment("root").unwrap();

        assert_eq!(
            Lexical::new().render(&txn, &fragment).unwrap(),
            include_str!("fixtures/lexxy_full.core.html").trim_end()
        );
    }

    #[test]
    fn a_missing_root_and_a_foreign_document_give_none() {
        let lexical = Lexical::new();
        assert_eq!(lexical.to_html(&Doc::new()), None);
        assert_eq!(lexical.to_text(&Doc::new()), None);
        assert!(lexical.unknown_types(&Doc::new()).is_empty());

        // ProseMirror stores each block as a Y.XmlElement named for its type.
        let prosemirror = Doc::new();
        let root = prosemirror.get_or_insert_xml_fragment("default");
        let mut txn = prosemirror.transact_mut();
        let block = root.insert(&mut txn, 0, XmlElementPrelim::empty("paragraph"));
        block.insert(&mut txn, 0, XmlTextPrelim::new("hi"));
        drop(txn);
        assert_eq!(lexical.to_html_in(&prosemirror, "default"), None);
        assert_eq!(lexical.to_text_in(&prosemirror, "default"), None);
    }

    #[test]
    fn an_editors_own_nodes_are_unknown_until_a_rule_covers_them() {
        let doc = full();
        let core = Lexical::new();
        let unknown = core.unknown_types(&doc);
        assert!(unknown.contains(&"horizontal_divider".to_string()));
        assert!(unknown.contains(&"custom_action_text_attachment".to_string()));
        assert!(!core.to_html(&doc).unwrap().contains("<hr>"));

        // One rule as data, one as a function.
        let ruled = Lexical::new()
            .rule(
                "horizontal_divider",
                NodeRule::Declarative {
                    tag: "hr".to_string(),
                    void: true,
                    attrs: Vec::new(),
                    text: None,
                    content: Content::None,
                },
            )
            .node("custom_action_text_attachment", Content::None, |node| {
                format!(
                    r#"<span class="mention">{}</span>"#,
                    crate::escape_text(&node.text("plainText").unwrap_or_default())
                )
            });
        let html = ruled.to_html(&doc).unwrap();
        assert!(html.contains("<hr>"));
        assert!(html.contains(r#"<span class="mention">@Alice</span>"#));
        let unknown = ruled.unknown_types(&doc);
        assert!(!unknown.contains(&"horizontal_divider".to_string()));
        assert!(!unknown.contains(&"custom_action_text_attachment".to_string()));
    }

    #[test]
    fn rules_parsed_from_json_work_the_same() {
        let doc = full();
        let from_json = Lexical::new().rules(
            Rules::parse(r#"{"nodes": {"horizontal_divider": {"tag": "hr", "void": true}}}"#)
                .unwrap(),
        );
        let built = Lexical::new().rule(
            "horizontal_divider",
            NodeRule::Declarative {
                tag: "hr".to_string(),
                void: true,
                attrs: Vec::<(String, Vec<AttrPart>)>::new(),
                text: None,
                content: Content::Inline,
            },
        );

        assert_eq!(from_json.to_html(&doc), built.to_html(&doc));
        assert!(from_json.to_html(&doc).unwrap().contains("<hr>"));
    }
}
