//! A streaming preflight avoids constructing an unbounded DOM or stylesheet.
//! The tokenizer decodes entities and honors script/style raw-text boundaries.
use gpui_html_protocol::{HtmlError, MAX_HTML};
use html5ever::tokenizer::{
    BufferQueue, CharacterTokens, CommentToken, StartTag, TagToken, Token, TokenSink,
    TokenSinkResult, Tokenizer, states::RawKind,
};
use std::cell::RefCell;

const MAX_CSS: usize = 1024 * 1024;
const MAX_NODES: usize = 50_000;
const MAX_DEPTH: usize = 128;

#[derive(Default)]
struct Counters {
    nodes: usize,
    css: usize,
    stack: Vec<html5ever::LocalName>,
    last_text: bool,
    error: Option<HtmlError>,
}
fn check(name: &str, n: usize, limit: usize) -> Result<(), HtmlError> {
    if n > limit {
        Err(HtmlError::ParseLimit(format!("{name}: {n} > {limit}")))
    } else {
        Ok(())
    }
}

struct Preflight(RefCell<Counters>);
impl TokenSink for Preflight {
    type Handle = ();
    fn process_token(&self, token: Token, _: u64) -> TokenSinkResult<()> {
        let mut c = self.0.borrow_mut();
        if c.error.is_some() {
            return TokenSinkResult::Continue;
        }
        let mut result = TokenSinkResult::Continue;
        let is_text = matches!(token, CharacterTokens(_));
        match token {
            TagToken(tag) if tag.kind == StartTag => {
                let name = tag.name.as_ref();
                c.nodes += 1;
                for attr in tag.attrs {
                    if attr.name.local.as_ref() == "style" {
                        c.css += attr.value.len();
                    }
                }
                // Account for the common HTML optional end tags before tracking depth.
                if let Some(parent) = c.stack.last() {
                    let previous: &str = parent.as_ref();
                    if matches!(
                        (previous, name),
                        ("li", "li")
                            | ("p", "p")
                            | ("td" | "th", "td" | "th")
                            | ("tr", "tr")
                            | ("option", "option")
                    ) {
                        c.stack.pop();
                    }
                }
                if !matches!(
                    name,
                    "area"
                        | "base"
                        | "br"
                        | "col"
                        | "embed"
                        | "hr"
                        | "img"
                        | "input"
                        | "link"
                        | "meta"
                        | "param"
                        | "source"
                        | "track"
                        | "wbr"
                ) {
                    result = match name {
                        "script" => TokenSinkResult::RawData(RawKind::ScriptData),
                        "style" | "xmp" | "iframe" | "noembed" | "noframes" => {
                            TokenSinkResult::RawData(RawKind::Rawtext)
                        }
                        "textarea" | "title" => TokenSinkResult::RawData(RawKind::Rcdata),
                        _ => TokenSinkResult::Continue,
                    };
                    c.stack.push(tag.name);
                }
            }
            TagToken(tag) => {
                if let Some(index) = c.stack.iter().rposition(|name| *name == tag.name) {
                    c.stack.truncate(index);
                }
            }
            CharacterTokens(s) => {
                if !c.last_text {
                    c.nodes += 1;
                }
                if c.stack.last().is_some_and(|name| name.as_ref() == "style") {
                    c.css += s.len();
                }
            }
            CommentToken(_) => c.nodes += 1,
            _ => {}
        }
        c.last_text = is_text;
        c.error = check("DOM nodes", c.nodes, MAX_NODES)
            .and_then(|()| check("DOM depth", c.stack.len(), MAX_DEPTH))
            .and_then(|()| check("CSS bytes", c.css, MAX_CSS))
            .err();
        result
    }
}

pub fn validate_html(html: &str) -> Result<(), HtmlError> {
    check("HTML bytes", html.len(), MAX_HTML)?;
    let input = BufferQueue::default();
    input.push_back(html.into());
    let tokenizer = Tokenizer::new(
        Preflight(RefCell::new(Counters::default())),
        Default::default(),
    );
    let _ = tokenizer.feed(&input);
    tokenizer.end();
    tokenizer.sink.0.into_inner().error.map_or(Ok(()), Err)
}

/// HTML tree repair can insert implied elements. Check the resulting graph as
/// well, before recursive layout, including mutations made by the script host.
pub(crate) fn validate_dom(doc: &blitz_dom::BaseDocument) -> Result<usize, HtmlError> {
    check("DOM nodes", doc.tree().len(), MAX_NODES)?;
    let mut pending = vec![(doc.root_node().id, 0)];
    let mut bytes = 0;
    let mut css = 0;
    let mut visited = 0;
    while let Some((id, depth)) = pending.pop() {
        check("DOM depth", depth, MAX_DEPTH)?;
        visited += 1;
        check("DOM nodes", visited, MAX_NODES)?;
        let n = &doc.tree()[id];
        if let Some(text) = n.text_data() {
            bytes += text.content.len();
            if n.parent
                .and_then(|p| doc.get_node(p))
                .and_then(|p| p.element_data())
                .is_some_and(|el| el.name.local.as_ref() == "style")
            {
                css += text.content.len();
            }
        }
        if let Some(el) = n.element_data() {
            css += el
                .attr(blitz_dom::LocalName::from("style"))
                .map_or(0, str::len);
        }
        check("DOM text bytes", bytes, MAX_HTML * 2)?;
        check("CSS bytes", css, MAX_CSS)?;
        pending.extend(n.children.iter().map(|&id| (id, depth + 1)));
    }
    Ok(MAX_CSS - css)
}
