//! A ProseMirror document as plain text, for search indexes and previews.

use yrs::types::text::YChange;
use yrs::{Any, Out, ReadTxn, Text, Xml, XmlElementRef, XmlFragment, XmlFragmentRef, XmlOut};

use crate::is_prosemirror_shaped;

/// How deep the walk follows nested nodes. Real documents nest a handful of
/// levels. Anything deeper is left out.
const MAX_DEPTH: usize = 256;

/// The text of a ProseMirror root, one line per text block, or `None` when
/// the root isn't ProseMirror-shaped.
///
/// A paragraph, heading, code block, list item paragraph, or table cell
/// paragraph each becomes one line, so words never run together across
/// blocks. A hard break is a newline inside its line. A Tiptap mention reads
/// as its suggestion character and label. Formatting is dropped.
pub fn text<T: ReadTxn>(txn: &T, fragment: &XmlFragmentRef) -> Option<String> {
    if !is_prosemirror_shaped(txn, fragment) {
        return None;
    }
    let mut lines = Vec::new();
    for node in fragment.children(txn) {
        match node {
            XmlOut::Element(e) => block_text(txn, &e, 0, &mut lines),
            XmlOut::Text(t) => {
                let mut line = String::new();
                push_runs(txn, &t, &mut line);
                push_line(line, &mut lines);
            }
            XmlOut::Fragment(_) => {}
        }
    }
    Some(lines.join("\n"))
}

/// A ProseMirror node holds either text and inline nodes, or blocks, never
/// both. A node with a text child is a text block and makes one line. Any
/// other node's children are blocks, each walked on its own.
fn block_text<T: ReadTxn>(txn: &T, e: &XmlElementRef, depth: usize, lines: &mut Vec<String>) {
    if depth >= MAX_DEPTH {
        return;
    }
    if is_text_block(txn, e) {
        let mut line = String::new();
        inline_text(txn, e, depth, &mut line);
        push_line(line, lines);
        return;
    }
    if let Some(text) = leaf_text(txn, e) {
        push_line(text, lines);
        return;
    }
    for child in e.children(txn) {
        if let XmlOut::Element(child) = child {
            block_text(txn, &child, depth + 1, lines);
        }
    }
}

fn inline_text<T: ReadTxn>(txn: &T, e: &XmlElementRef, depth: usize, line: &mut String) {
    for node in e.children(txn) {
        match node {
            XmlOut::Text(t) => push_runs(txn, &t, line),
            XmlOut::Element(child) => {
                if let Some(text) = leaf_text(txn, &child) {
                    line.push_str(&text);
                } else if depth < MAX_DEPTH {
                    inline_text(txn, &child, depth + 1, line);
                }
            }
            XmlOut::Fragment(_) => {}
        }
    }
}

/// The text a childless node stands for, when it stands for any.
fn leaf_text<T: ReadTxn>(txn: &T, e: &XmlElementRef) -> Option<String> {
    let attr = |name: &str| match e.get_attribute(txn, name) {
        Some(Out::Any(Any::String(s))) if !s.is_empty() => Some(s.to_string()),
        _ => None,
    };
    match e.tag().as_ref() {
        "hardBreak" | "hard_break" => Some("\n".to_string()),
        "mention" => {
            let name = attr("label").or_else(|| attr("id"))?;
            let char = attr("mentionSuggestionChar").unwrap_or_else(|| "@".to_string());
            Some(format!("{char}{name}"))
        }
        _ => None,
    }
}

fn is_text_block<T: ReadTxn>(txn: &T, e: &XmlElementRef) -> bool {
    e.children(txn).any(|c| matches!(c, XmlOut::Text(_)))
}

fn push_runs<T: ReadTxn>(txn: &T, t: &yrs::XmlTextRef, line: &mut String) {
    for d in t.diff(txn, YChange::identity) {
        if let Out::Any(Any::String(run)) = &d.insert {
            line.push_str(run);
        }
    }
}

fn push_line(line: String, lines: &mut Vec<String>) {
    // A block holding only a hard break or spaces adds no line.
    if !line.trim().is_empty() {
        lines.push(line);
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
        let fragment = txn.get_xml_fragment("default").unwrap();
        text(&txn, &fragment).unwrap()
    }

    #[test]
    fn each_block_is_a_line_with_no_markup() {
        let text = text_of(include_bytes!("fixtures/prosemirror_tiptap.bin"));
        let lines: Vec<&str> = text.lines().collect();

        assert_eq!(lines[0], "Heading One");
        assert!(lines.contains(&"Heading Six"));
        assert!(lines.contains(&"A quote paragraph."));
        assert!(lines.contains(&"nested a"), "a nested list item is a line");
        assert!(lines.contains(&"five"));
        assert!(
            text.contains("escapes: <tag> & \"quote\" done"),
            "text is as typed, not escaped"
        );
        assert!(text.contains("line1\nline2"), "a hard break is a newline");
        assert!(!text.contains("<p>") && !text.contains("</"));
    }

    #[test]
    fn table_cells_and_mentions_read_as_text() {
        let table = text_of(include_bytes!("fixtures/prosemirror_table.bin"));
        assert!(!table.is_empty() && !table.contains('<'));

        let mentions = text_of(include_bytes!("fixtures/prosemirror_mention.bin"));
        assert!(mentions.contains("@Alice"));
        assert!(mentions.contains("@u7"), "no label falls back to the id");
    }

    #[test]
    fn an_empty_root_is_empty_text() {
        let doc = Doc::new();
        let root = doc.get_or_insert_xml_fragment("default");
        let txn = doc.transact();

        assert_eq!(text(&txn, &root).as_deref(), Some(""));
    }
}
