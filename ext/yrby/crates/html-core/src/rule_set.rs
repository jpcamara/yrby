//! Rules together with the functions that finish their callback nodes.
//!
//! [`Rules`] is what the renderer reads inside the document transaction. A
//! [`RuleSet`] adds the other half: for each node type marked as a callback,
//! the function that turns the node into markup once the render has returned.
//! The renderer crates build their editor presets (Tiptap, Lexxy) from one.

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::{Content, MarkRule, NodeRule, Rules, Segment};

/// What a callback receives: one node of a callback type, read from the
/// document, with its children already rendered.
///
/// `attrs` keys are as stored, so Lexical's own props keep their `__` prefix.
/// `child_types` lists the node's element or block children by type, in
/// document order. It answers what `attrs` and `content` can't: how many
/// images a gallery holds, whether a list item holds a nested list.
#[derive(Debug, Clone)]
pub struct Node {
    pub node_type: String,
    pub attrs: Map<String, Value>,
    pub content: String,
    pub child_types: Vec<String>,
}

impl Node {
    /// A stored attribute as the text it would have in markup: a string as
    /// it is, a number or boolean printed. `None` when the attribute is unset
    /// or null. Collaborators write these values, so escape the result
    /// before putting it into markup.
    pub fn text(&self, name: &str) -> Option<String> {
        match self.attrs.get(name)? {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        }
    }

    /// Whether a stored attribute is the boolean `true`.
    pub fn is_true(&self, name: &str) -> bool {
        self.attrs.get(name) == Some(&Value::Bool(true))
    }

    /// A stored attribute as a number, when it is one.
    pub fn number(&self, name: &str) -> Option<f64> {
        self.attrs.get(name)?.as_f64()
    }
}

/// A function that renders one callback node. Its return value is spliced in
/// as it is, so it is trusted markup.
pub type Callback = Arc<dyn Fn(&Node) -> String + Send + Sync>;

/// Render rules and the callbacks that go with them.
#[derive(Default, Clone)]
pub struct RuleSet {
    rules: Rules,
    callbacks: HashMap<String, Callback>,
}

impl RuleSet {
    pub fn new() -> Self {
        Self::default()
    }

    /// The rules the renderer reads.
    pub fn rules(&self) -> &Rules {
        &self.rules
    }

    /// Registers a declarative rule for a node type, replacing any rule or
    /// callback the type already had.
    pub fn rule(&mut self, node_type: &str, rule: NodeRule) {
        self.callbacks.remove(node_type);
        self.rules.nodes.insert(node_type.to_string(), rule);
    }

    /// Registers a callback for a node type, replacing any rule the type
    /// already had. `content` says what renders into [`Node::content`].
    pub fn callback(
        &mut self,
        node_type: &str,
        content: Content,
        render: impl Fn(&Node) -> String + Send + Sync + 'static,
    ) {
        self.rules
            .nodes
            .insert(node_type.to_string(), NodeRule::Callback { content });
        self.callbacks
            .insert(node_type.to_string(), Arc::new(render));
    }

    /// Registers a mark rule (ProseMirror only).
    pub fn mark(&mut self, name: &str, rule: MarkRule) {
        self.rules.marks.insert(name.to_string(), rule);
    }

    /// Adds every rule in `rules`, such as a set parsed from JSON with
    /// [`Rules::parse`]. A rule for a type that already has one replaces it.
    /// A callback rule added this way keeps a callback already registered for
    /// its type. If the type has none, the node renders as its children.
    pub fn extend(&mut self, rules: Rules) {
        for (node_type, rule) in rules.nodes {
            if !matches!(rule, NodeRule::Callback { .. }) {
                self.callbacks.remove(&node_type);
            }
            self.rules.nodes.insert(node_type, rule);
        }
        self.rules.marks.extend(rules.marks);
    }

    /// Whether a rule covers this node type.
    pub fn covers(&self, node_type: &str) -> bool {
        self.rules.nodes.contains_key(node_type)
    }

    /// Turns a render's segments into the finished markup, running the
    /// callback for each deferred node. Children finish first, so a
    /// callback's [`Node::content`] is complete even when callback nodes
    /// nest. Call it after the document transaction has closed, so no
    /// callback runs while the document is locked.
    pub fn finish(&self, segments: Vec<Segment>) -> String {
        let mut out = String::new();
        for segment in segments {
            match segment {
                Segment::Html(html) => out.push_str(&html),
                Segment::Deferred {
                    node_type,
                    attrs_json,
                    child_types,
                    content,
                } => {
                    let content = self.finish(content);
                    match self.callbacks.get(&node_type) {
                        Some(callback) => {
                            let attrs = match serde_json::from_str(&attrs_json) {
                                Ok(Value::Object(attrs)) => attrs,
                                _ => Map::new(),
                            };
                            out.push_str(&callback(&Node {
                                node_type,
                                attrs,
                                content,
                                child_types,
                            }));
                        }
                        // A callback rule nobody registered a function for
                        // keeps the node's content instead of dropping it.
                        None => out.push_str(&content),
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deferred(node_type: &str, attrs_json: &str, content: Vec<Segment>) -> Segment {
        Segment::Deferred {
            node_type: node_type.into(),
            attrs_json: attrs_json.into(),
            child_types: vec!["image".into(), "image".into()],
            content,
        }
    }

    #[test]
    fn finish_runs_callbacks_from_the_inside_out() {
        let mut set = RuleSet::new();
        set.callback("box", Content::Blocks, |node| {
            format!(
                "<div data-n=\"{}\">{}</div>",
                node.child_types.len(),
                node.content
            )
        });
        set.callback("name", Content::None, |node| {
            node.text("label").unwrap_or_default()
        });

        let html = set.finish(vec![
            Segment::Html("<p>a</p>".into()),
            deferred(
                "box",
                "{}",
                vec![
                    Segment::Html("hi ".into()),
                    deferred("name", r#"{"label":"Ada"}"#, vec![]),
                ],
            ),
        ]);

        assert_eq!(html, "<p>a</p><div data-n=\"2\">hi Ada</div>");
    }

    #[test]
    fn a_callback_rule_without_a_function_keeps_the_content() {
        let mut set = RuleSet::new();
        set.extend(Rules::parse(r#"{"nodes": {"box": {"callback": true}}}"#).unwrap());

        let html = set.finish(vec![deferred(
            "box",
            "{}",
            vec![Segment::Html("kept".into())],
        )]);

        assert_eq!(html, "kept");
    }

    #[test]
    fn a_declarative_rule_replaces_a_callback() {
        let mut set = RuleSet::new();
        set.callback("box", Content::Blocks, |_| "callback".into());
        set.extend(Rules::parse(r#"{"nodes": {"box": {"tag": "aside"}}}"#).unwrap());

        assert!(matches!(
            set.rules().nodes.get("box"),
            Some(NodeRule::Declarative { .. })
        ));
        assert_eq!(set.finish(vec![deferred("box", "{}", vec![])]), "");
    }

    #[test]
    fn node_attributes_read_as_markup_text() {
        let node = Node {
            node_type: "n".into(),
            attrs: serde_json::from_str(r#"{"s":"x","n":3,"f":1.5,"t":true,"z":null}"#).unwrap(),
            content: String::new(),
            child_types: vec![],
        };

        assert_eq!(node.text("s").as_deref(), Some("x"));
        assert_eq!(node.text("n").as_deref(), Some("3"));
        assert_eq!(node.text("f").as_deref(), Some("1.5"));
        assert_eq!(node.text("t").as_deref(), Some("true"));
        assert_eq!(node.text("z"), None);
        assert_eq!(node.text("missing"), None);
        assert!(node.is_true("t"));
        assert!(!node.is_true("s"));
        assert_eq!(node.number("n"), Some(3.0));
    }
}
