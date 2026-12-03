//! A Lexical document as plain text, for search indexes and previews.

use yrs::types::text::YChange;
use yrs::{
    Any, Map, MapRef, Out, ReadTxn, Text, Xml, XmlElementRef, XmlFragment, XmlFragmentRef, XmlOut,
    XmlTextRef,
};

use crate::{is_lexical_shaped, node_type};

/// How deep the walk follows nested nodes. Real documents nest a handful of
/// levels. Anything deeper is left out.
const MAX_DEPTH: usize = 256;

/// The text of a Lexical root, one line per leaf block, or `None` when the
/// root isn't Lexical-shaped.
///
/// Lexical stores every node as a `Y.XmlText` and nests child blocks (list
/// items, table cells, nested lists) inside their parent's text, so reading
/// the root's string leaves them out. This walks them instead. Text runs
/// build a line, links join it, and a nested block ends the line and adds
/// its own, so words never run together across blocks. A soft line break is
/// a newline and a tab is a tab. A Lexxy mention reads as its plain text and
/// an upload as its caption, alt text, or filename. Formatting is dropped.
pub fn text<T: ReadTxn>(txn: &T, fragment: &XmlFragmentRef) -> Option<String> {
    if !is_lexical_shaped(txn, fragment) {
        return None;
    }
    let mut lines = Vec::new();
    for node in fragment.children(txn) {
        match node {
            XmlOut::Text(t) => block_text(txn, &t, 0, &mut lines),
            XmlOut::Element(e) => lines.extend(decorator_text(txn, &e)),
            XmlOut::Fragment(_) => {}
        }
    }
    Some(lines.join("\n"))
}

/// The node types whose text belongs on the surrounding line. Every other
/// nested `Y.XmlText` is a block.
fn is_inline(ty: &str) -> bool {
    matches!(
        ty,
        "text" | "link" | "autolink" | "linebreak" | "tab" | "hashtag" | "mark" | "overflow"
    )
}

fn block_text<T: ReadTxn>(txn: &T, t: &XmlTextRef, depth: usize, lines: &mut Vec<String>) {
    if depth >= MAX_DEPTH {
        return;
    }
    let mut line = String::new();
    for d in t.diff(txn, YChange::identity) {
        match d.insert {
            Out::Any(Any::String(s)) => line.push_str(&s),
            Out::YMap(m) => push_map_char(txn, &m, &mut line),
            Out::YXmlText(child) => {
                let ty = node_type(txn, &child);
                match ty.as_str() {
                    // Lexical stores these two as map embeds. This covers a
                    // document that stores them as nodes.
                    "linebreak" => line.push('\n'),
                    "tab" => line.push('\t'),
                    _ if is_inline(&ty) => inline_text(txn, &child, depth + 1, &mut line),
                    _ => {
                        if !line.is_empty() {
                            lines.push(std::mem::take(&mut line));
                        }
                        block_text(txn, &child, depth + 1, lines);
                    }
                }
            }
            Out::YXmlElement(e) => {
                if let Some(text) = decorator_text(txn, &e) {
                    line.push_str(&text);
                }
            }
            _ => {}
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
}

fn inline_text<T: ReadTxn>(txn: &T, t: &XmlTextRef, depth: usize, line: &mut String) {
    if depth >= MAX_DEPTH {
        return;
    }
    for d in t.diff(txn, YChange::identity) {
        match d.insert {
            Out::Any(Any::String(s)) => line.push_str(&s),
            Out::YXmlText(child) => inline_text(txn, &child, depth + 1, line),
            Out::YMap(m) => push_map_char(txn, &m, line),
            _ => {}
        }
    }
}

/// Two kinds of map sit inside a block: a text node's metadata, which has no
/// text, and nodes such as the line break and the tab, which stand for one
/// character.
fn push_map_char<T: ReadTxn>(txn: &T, map: &MapRef, line: &mut String) {
    if let Some(Out::Any(Any::String(ty))) = map.get(txn, "__type") {
        match ty.as_ref() {
            "linebreak" => line.push('\n'),
            "tab" => line.push('\t'),
            _ => {}
        }
    }
}

/// The readable text of a decorator, when it has any. A mention or embed
/// gives its plain text. An upload gives its caption, alt text, or filename.
/// A divider gives nothing.
fn decorator_text<T: ReadTxn>(txn: &T, e: &XmlElementRef) -> Option<String> {
    let attr = |name: &str| match e.get_attribute(txn, name) {
        Some(Out::Any(Any::String(s))) if !s.is_empty() => Some(s.to_string()),
        _ => None,
    };
    match e.get_attribute(txn, "__type") {
        Some(Out::Any(Any::String(ty))) => match ty.as_ref() {
            "custom_action_text_attachment" => attr("plainText"),
            "action_text_attachment" => attr("caption")
                .or_else(|| attr("altText"))
                .or_else(|| attr("fileName")),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yrs::updates::decoder::Decode;
    use yrs::{Doc, Transact, Update};

    fn text_of(bytes: &[u8]) -> String {
        let doc = Doc::new();
        doc.transact_mut()
            .apply_update(Update::decode_v1(bytes).unwrap())
            .unwrap();
        let txn = doc.transact();
        let fragment = txn.get_xml_fragment("root").unwrap();
        text(&txn, &fragment).unwrap()
    }

    #[test]
    fn nested_blocks_and_attachments_are_read() {
        let full = text_of(include_bytes!("fixtures/lexxy_full.bin"));
        assert!(full.contains("Mention: @Alice done."), "an inline mention");
        assert!(full.contains("The team, 2026"), "an upload's caption");
        assert!(!full.contains("UNDEFINED"), "a divider has no text");
        assert!(
            full.contains("<escaped & \"chars\">"),
            "text is as typed, not escaped"
        );

        let torture = text_of(include_bytes!("fixtures/lexxy_torture.bin"));
        assert!(torture.contains("Level five"), "the deepest list level");
        assert!(torture.contains("你好世界"));
        assert!(torture.contains("@Dave"), "a mention inside a table cell");
    }

    #[test]
    fn a_soft_line_break_is_a_newline() {
        let text = text_of(include_bytes!("fixtures/lexical_linebreak.bin"));
        assert!(text.contains('\n'));
    }

    #[test]
    fn an_empty_root_is_empty_text() {
        let doc = Doc::new();
        let root = doc.get_or_insert_xml_fragment("root");
        let txn = doc.transact();

        assert_eq!(text(&txn, &root).as_deref(), Some(""));
    }
}
