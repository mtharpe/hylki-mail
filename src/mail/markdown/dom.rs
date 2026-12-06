//! The HTML tree the Markdown writer and `plain_text` walk.

use super::writer::{is_block, is_indent};

/// A parsed element.
#[derive(Debug)]
pub(super) struct Elem {
    pub(super) name: String,
    pub(super) attrs: Vec<(String, String)>,
    pub(super) children: Vec<Node>,
}

#[derive(Debug)]
pub(super) enum Node {
    Text(String),
    Elem(Elem),
}

impl Elem {
    pub(super) fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

/// Parse HTML into a forest the way a browser would (html5ever): unknown
/// tags, unclosed tags and stray closers are all survivable, because this
/// runs over mail bodies and hand-written source, not validated documents.
/// Only the body's content is kept; `<script>`, `<style>` and comments never
/// become text.
pub(super) fn parse(html: &str) -> Vec<Node> {
    use html5ever::tendril::TendrilSink;
    use markup5ever_rcdom::{Handle, NodeData, RcDom};

    fn element_named(parent: &Handle, tag: &str) -> Option<Handle> {
        parent
            .children
            .borrow()
            .iter()
            .find(
                |c| matches!(&c.data, NodeData::Element { name, .. } if name.local.as_ref() == tag),
            )
            .cloned()
    }
    fn children(parent: &Handle, depth: usize) -> Vec<Node> {
        parent
            .children
            .borrow()
            .iter()
            .filter_map(|c| convert(c, depth))
            .collect()
    }
    /// How deep the tree is built. A message is untrusted, and a body nested
    /// tens of thousands of elements deep recursed until the thread's stack
    /// overflowed (here, in the walk over the tree, and in the tree's own
    /// drop). Past this depth the content is left out; nothing a mail has to
    /// say lives that deep.
    const MAX_DEPTH: usize = 256;
    fn convert(handle: &Handle, depth: usize) -> Option<Node> {
        if depth > MAX_DEPTH {
            return None;
        }
        match &handle.data {
            NodeData::Text { contents } => Some(Node::Text(contents.borrow().to_string())),
            NodeData::Element { name, attrs, .. } => {
                let tag = name.local.to_string();
                if tag == "script" || tag == "style" {
                    return None;
                }
                let attrs = attrs
                    .borrow()
                    .iter()
                    .map(|a| (a.name.local.to_string(), a.value.to_string()))
                    .collect();
                Some(Node::Elem(Elem {
                    name: tag,
                    attrs,
                    children: children(handle, depth + 1),
                }))
            }
            _ => None,
        }
    }

    let dom = html5ever::parse_document(RcDom::default(), Default::default()).one(html);
    element_named(&dom.document, "html")
        .and_then(|root| element_named(&root, "body"))
        .map(|body| children(&body, 0))
        .unwrap_or_default()
}

/// An HTML body as plain text, for list previews: its words, a line break
/// for each block and `<br>`, whitespace collapsed as a browser does
/// outside `<pre>`, each line trimmed, and at most one blank line in a row.
pub(crate) fn plain_text(html: &str) -> String {
    text_of(&parse(html), false, &|_| Look::Read)
}

/// How [`text_of`] treats an element.
enum Look {
    Read,
    /// Its text keeps its own white space, as in `<pre>`.
    Verbatim,
    Skip,
}

/// What a message itself says, as plain text, for scanning it: like
/// [`plain_text`], but quoted replies (a `<blockquote>` that is not the
/// composer's Indent) and signatures are left out, and text the reader shows
/// as plain text (a `white-space: pre-wrap` body, `.hylki-plain` parts) keeps
/// its own line breaks.
pub(crate) fn own_plain_text(html: &str) -> String {
    let look = |e: &Elem| {
        let class = e.attr("class").unwrap_or("");
        let has = |name: &str| class.split_whitespace().any(|c| c == name);
        if e.name == "blockquote" && !is_indent(e) || has("gmail_signature") || has("moz-signature")
        {
            Look::Skip
        } else if has("hylki-plain") {
            Look::Verbatim
        } else {
            Look::Read
        }
    };
    let pre = crate::mail::quote::body_is_pre_wrap(html);
    text_of(&parse(html), pre, &look)
}

fn text_of(nodes: &[Node], pre: bool, look: &dyn Fn(&Elem) -> Look) -> String {
    fn walk(nodes: &[Node], pre: bool, look: &dyn Fn(&Elem) -> Look, out: &mut String) {
        for node in nodes {
            match node {
                Node::Text(t) if pre => out.push_str(t),
                Node::Text(t) => {
                    let mut last_space = out.ends_with([' ', '\n']);
                    for c in t.chars() {
                        let space = c.is_whitespace();
                        if !(space && last_space) {
                            out.push(if space { ' ' } else { c });
                        }
                        last_space = space;
                    }
                }
                Node::Elem(e) if e.name == "br" => out.push('\n'),
                Node::Elem(e) => {
                    let verbatim = match look(e) {
                        Look::Skip => continue,
                        Look::Verbatim => true,
                        Look::Read => false,
                    };
                    let block = is_block(&e.name);
                    if block && !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                    walk(&e.children, pre || verbatim || e.name == "pre", look, out);
                    if block {
                        out.push_str(if e.name == "p" { "\n\n" } else { "\n" });
                    }
                }
            }
        }
    }
    let mut text = String::new();
    walk(nodes, pre, look, &mut text);
    let mut out = String::new();
    let mut blank = false;
    for line in text
        .lines()
        .map(|l| l.trim_matches(|c: char| c == ' ' || c == '\u{a0}'))
    {
        if line.is_empty() {
            if !blank && !out.is_empty() {
                out.push('\n');
            }
            blank = true;
        } else {
            out.push_str(line);
            out.push('\n');
            blank = false;
        }
    }
    out.trim().to_string()
}
