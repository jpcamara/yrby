//! [`Lexical`]: a renderer you set up once and point at documents, with
//! Lexxy's schema available as a preset.

use serde_json::Value;
use yjs_html_core::{AttrPart, Content, Node, NodeRule, RuleSet, Rules};
use yrs::{Doc, ReadTxn, Transact, XmlFragmentRef};

use crate::{collect_node_types, escape_attr, is_builtin, render_segments, text};

/// Renders Lexical documents to HTML and plain text.
///
/// [`Lexical::new`] covers core Lexical: paragraphs, headings, quotes, code,
/// lists, tables, links, and text formatting. Lexical has no standard HTML
/// output of its own, because each editor built on it sets up its own.
/// [`Lexical::lexxy`] adds [Lexxy](https://github.com/basecamp/lexxy)'s
/// schema, and its output matches the value a `lexxy-editor` submits byte for
/// byte on the fixture documents. Rules you add are checked first, so they
/// can add a node type or change how a built-in one renders.
///
/// ```
/// use lexical_yjs_html::Lexical;
/// use yrs::Doc;
///
/// let doc = Doc::new(); // load your stored update into it
/// let lexxy = Lexical::lexxy();
/// let html = lexxy.to_html(&doc); // None: this document has no "root" yet
/// # assert!(html.is_none());
/// ```
#[derive(Clone, Default)]
pub struct Lexical {
    set: RuleSet,
}

impl Lexical {
    /// Lexical's standard root name for collaboration.
    pub const ROOT: &'static str = "root";

    /// Core Lexical, with no editor-specific nodes.
    pub fn new() -> Self {
        Self::default()
    }

    /// Core Lexical plus every node in Lexxy 1.0: its quote, code block,
    /// list item and table nodes, horizontal rules, image galleries, and
    /// Action Text attachments. Uploads and mentions come out as
    /// `<action-text-attachment>` elements, or the tag stored on the node
    /// when Lexxy was configured with another. An upload still in progress
    /// renders nothing.
    pub fn lexxy() -> Self {
        let mut set = RuleSet::new();
        // Lexxy puts a quote's text in a paragraph inside the quote block.
        set.rule("quote", element("blockquote", Content::Blocks));
        set.rule(
            "early_escape_code",
            NodeRule::Declarative {
                tag: "pre".to_string(),
                void: false,
                attrs: vec![(
                    "data-language".to_string(),
                    vec![AttrPart::Ref("language".to_string())],
                )],
                text: None,
                content: Content::Inline,
            },
        );
        set.rule(
            "horizontal_divider",
            NodeRule::Declarative {
                tag: "hr".to_string(),
                void: true,
                attrs: Vec::new(),
                text: None,
                content: Content::Inline,
            },
        );
        // (sic: Lexxy's spelling)
        set.callback(
            "provisonal_paragraph",
            Content::Inline,
            provisional_paragraph,
        );
        set.callback("image_gallery", Content::Inline, gallery);
        set.callback("table", Content::Blocks, table);
        set.callback("wrapped_table_node", Content::Blocks, table);
        set.callback("tablecell", Content::Blocks, table_cell);
        set.callback("listitem", Content::Blocks, list_item);
        set.callback("early_escape_listitem", Content::Blocks, list_item);
        set.callback("action_text_attachment", Content::Inline, upload);
        set.callback("action_text_attachment_upload", Content::Inline, |_| {
            // Only the uploader's browser can finish an upload in progress,
            // so it is never finished content.
            String::new()
        });
        set.callback("custom_action_text_attachment", Content::Inline, mention);
        Lexical { set }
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
    /// [`escape_attr`]).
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

    /// [`Lexical::to_html`] for another root name. Lexxy names the root after
    /// the editor.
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

fn element(tag: &str, content: Content) -> NodeRule {
    NodeRule::Declarative {
        tag: tag.to_string(),
        void: false,
        attrs: Vec::new(),
        text: None,
        content,
    }
}

/// A placeholder for the caret. An empty one exports to nothing.
fn provisional_paragraph(node: &Node) -> String {
    if node.content.is_empty() {
        String::new()
    } else {
        format!("<p>{}</p>", node.content)
    }
}

/// Adjacent previewable images. The class carries the image count, which is
/// Action Text's convention.
fn gallery(node: &Node) -> String {
    format!(
        r#"<div class="attachment-gallery attachment-gallery--{}">{}</div>"#,
        node.child_types.len(),
        node.content
    )
}

/// Lexxy wraps tables in a styled figure.
fn table(node: &Node) -> String {
    format!(
        r#"<figure class="lexxy-content__table-wrapper"><table><tbody>{}</tbody></table></figure>"#,
        node.content
    )
}

/// The class and background match Lexxy's own export of a header cell.
fn table_cell(node: &Node) -> String {
    let header = node
        .number("__headerState")
        .is_some_and(|state| state > 0.0);
    if !header {
        return format!("<td>{}</td>", node.content);
    }
    format!(
        r#"<th class="lexxy-content__table-cell--header" style="background-color: rgb(242, 243, 245);">{}</th>"#,
        node.content
    )
}

/// Attribute order follows Lexxy's export. A checked item puts aria-checked
/// before value. An item holding a nested list adds the nested-item class
/// after value.
fn list_item(node: &Node) -> String {
    let mut out = String::from("<li");
    if let Some(checked) = node.text("__checked") {
        out.push_str(&format!(r#" aria-checked="{}""#, escape_attr(&checked)));
    }
    let value = match node.attrs.get("__value") {
        None | Some(Value::Null | Value::Bool(false)) => "1".to_string(),
        Some(_) => node.text("__value").unwrap_or_default(),
    };
    out.push_str(&format!(r#" value="{}""#, escape_attr(&value)));
    if node.child_types.iter().any(|ty| ty == "list") {
        out.push_str(r#" class="lexxy-nested-listitem""#);
    }
    format!("{out}>{}</li>", node.content)
}

/// An upload, in the shape Action Text reads back. Attribute order and
/// presence follow Lexxy's exportDOM: unset values are left out,
/// `previewable` appears only when true, and `presentation="gallery"` always
/// does.
fn upload(node: &Node) -> String {
    let tag = attachment_tag(node);
    let mut out = format!("<{tag}");
    out.push_str(&attachment_attr(node, "sgid", "sgid"));
    if node.is_true("previewable") {
        out.push_str(r#" previewable="true""#);
    }
    for (html_name, stored) in [
        ("url", "src"),
        ("alt", "altText"),
        ("caption", "caption"),
        ("content-type", "contentType"),
        ("filename", "fileName"),
        ("filesize", "fileSize"),
        ("width", "width"),
        ("height", "height"),
    ] {
        out.push_str(&attachment_attr(node, html_name, stored));
    }
    format!(r#"{out} presentation="gallery"></{tag}>"#)
}

/// A content attachment, such as a mention or an embed. `content` carries
/// the escaped inner HTML. The node's plain text is not exported.
fn mention(node: &Node) -> String {
    let tag = attachment_tag(node);
    let mut out = format!("<{tag}");
    out.push_str(&attachment_attr(node, "sgid", "sgid"));
    out.push_str(&attachment_attr(node, "content", "innerHtml"));
    out.push_str(&attachment_attr(node, "content-type", "contentType"));
    format!("{out}></{tag}>")
}

/// Lexxy's attachment tag is configurable, and each attachment node stores
/// the tag it was created with. The stored value is document data, not
/// markup, so anything that doesn't look like a tag name falls back to
/// Action Text's default.
fn attachment_tag(node: &Node) -> String {
    let tag = node.text("tagName").unwrap_or_default();
    let mut chars = tag.chars();
    let named = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-');
    if named {
        tag
    } else {
        "action-text-attachment".to_string()
    }
}

/// An unset value is skipped. A stored empty string still appears.
fn attachment_attr(node: &Node, html_name: &str, stored: &str) -> String {
    match node.text(stored) {
        Some(value) => format!(r#" {html_name}="{}""#, escape_attr(&value)),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yrs::updates::decoder::Decode;
    use yrs::{Update, XmlElementPrelim, XmlFragment, XmlTextPrelim};

    fn doc_from(bytes: &[u8]) -> Doc {
        let doc = Doc::new();
        doc.transact_mut()
            .apply_update(Update::decode_v1(bytes).unwrap())
            .unwrap();
        doc
    }

    /// The editor's value has no trailing newline. The fixture file does.
    fn captured(html: &str) -> &str {
        html.strip_suffix('\n').unwrap_or(html)
    }

    /// Each pair was captured from one live Lexxy editor: the `.bin` is its
    /// synced Yjs state and the `.html` is `lexxy-editor.value`.
    #[test]
    fn lexxy_matches_the_editors_own_value_byte_for_byte() {
        for (bin, html) in [
            (
                &include_bytes!("fixtures/lexxy_full.bin")[..],
                include_str!("fixtures/lexxy_full.html"),
            ),
            (
                &include_bytes!("fixtures/lexxy_torture.bin")[..],
                include_str!("fixtures/lexxy_torture.html"),
            ),
            (
                &include_bytes!("fixtures/lexxy_styles.bin")[..],
                include_str!("fixtures/lexxy_styles.html"),
            ),
            (
                &include_bytes!("fixtures/lexxy_gallery.bin")[..],
                include_str!("fixtures/lexxy_gallery.html"),
            ),
        ] {
            let doc = doc_from(bin);
            assert_eq!(Lexical::lexxy().to_html(&doc).unwrap(), captured(html));
            assert!(Lexical::lexxy().unknown_types(&doc).is_empty());
        }
    }

    #[test]
    fn lexxy_renders_galleries_and_attachments() {
        let gallery = Lexical::lexxy()
            .to_html(&doc_from(include_bytes!("fixtures/lexxy_gallery.bin")))
            .unwrap();
        assert!(gallery.contains(r#"<div class="attachment-gallery attachment-gallery--3">"#));

        let full = Lexical::lexxy()
            .to_html(&doc_from(include_bytes!("fixtures/lexxy_full.bin")))
            .unwrap();
        assert!(full.contains("<action-text-attachment"));
        assert!(full.contains(r#"presentation="gallery"></action-text-attachment>"#));
    }

    #[test]
    fn core_lexical_leaves_lexxys_nodes_unknown() {
        let doc = doc_from(include_bytes!("fixtures/lexxy_full.bin"));

        assert!(!Lexical::new().unknown_types(&doc).is_empty());
        assert_eq!(
            Lexical::new().to_html(&doc).unwrap(),
            captured(include_str!("fixtures/lexxy_full.core.html"))
        );
    }

    #[test]
    fn a_missing_root_and_a_foreign_document_give_none() {
        let lexxy = Lexical::lexxy();
        assert_eq!(lexxy.to_html(&Doc::new()), None);
        assert_eq!(lexxy.to_text(&Doc::new()), None);
        assert!(lexxy.unknown_types(&Doc::new()).is_empty());

        // ProseMirror stores each block as a Y.XmlElement named for its type.
        let prosemirror = Doc::new();
        let root = prosemirror.get_or_insert_xml_fragment("default");
        let mut txn = prosemirror.transact_mut();
        let block = root.insert(&mut txn, 0, XmlElementPrelim::empty("paragraph"));
        block.insert(&mut txn, 0, XmlTextPrelim::new("hi"));
        drop(txn);
        assert_eq!(lexxy.to_html_in(&prosemirror, "default"), None);
        assert_eq!(lexxy.to_text_in(&prosemirror, "default"), None);
    }

    fn node(attrs: &str) -> Node {
        Node {
            node_type: "action_text_attachment".into(),
            attrs: serde_json::from_str(attrs).unwrap(),
            content: String::new(),
            child_types: Vec::new(),
        }
    }

    #[test]
    fn the_attachment_tag_is_the_stored_one_when_it_is_a_tag_name() {
        assert_eq!(
            attachment_tag(&node(r#"{"tagName": "custom-attachment"}"#)),
            "custom-attachment"
        );
        assert_eq!(attachment_tag(&node("{}")), "action-text-attachment");
        assert_eq!(
            attachment_tag(&node(r#"{"tagName": "x onload=alert(1)"}"#)),
            "action-text-attachment"
        );
        assert_eq!(
            attachment_tag(&node(r#"{"tagName": "1st"}"#)),
            "action-text-attachment"
        );

        let custom = node(r#"{"tagName": "my-attachment", "sgid": "abc"}"#);
        assert!(upload(&custom).starts_with(r#"<my-attachment sgid="abc""#));
        assert!(mention(&custom).ends_with("</my-attachment>"));
    }

    #[test]
    fn an_apps_rule_replaces_a_lexxy_one() {
        let doc = doc_from(include_bytes!("fixtures/lexxy_full.bin"));
        let lexxy = Lexical::lexxy().node("custom_action_text_attachment", Content::None, |_| {
            "<span class=\"mention\"></span>".to_string()
        });

        let html = lexxy.to_html(&doc).unwrap();
        assert!(html.contains("<span class=\"mention\"></span>"));
    }

    #[test]
    fn rendering_with_a_transaction_you_hold() {
        let doc = doc_from(include_bytes!("fixtures/lexxy_full.bin"));
        let txn = doc.transact();
        let fragment = txn.get_xml_fragment("root").unwrap();

        assert_eq!(
            Lexical::lexxy().render(&txn, &fragment).unwrap(),
            captured(include_str!("fixtures/lexxy_full.html"))
        );
    }
}
