//! A bridge owns exactly one engine document for one generation. Element removal
//! detaches nodes without freeing their slots. The JS context and every key it
//! contains die together, so a detached handle cannot address a reused slot.
use blitz_dom::{BaseDocument, LocalName, QualName, ns};
use gpui_html_engine::Document;
use gpui_html_protocol::{HtmlError, MAX_HTML, ipc::Hello};
use std::{cell::RefCell, collections::HashMap, rc::Rc};
use style::{
    context::QuirksMode,
    dom_apis::{element_closest, element_matches},
};

pub type Shared = Rc<RefCell<Dom>>;
type DomResult<T> = Result<T, &'static str>;

fn movable(tag: &str) -> bool {
    matches!(
        tag,
        "div"
            | "p"
            | "span"
            | "b"
            | "strong"
            | "em"
            | "i"
            | "code"
            | "pre"
            | "ul"
            | "ol"
            | "li"
            | "br"
            | "button"
            | "input"
            | "label"
            | "section"
            | "article"
            | "h1"
            | "h2"
            | "h3"
    )
}

pub struct Dom {
    pub document: Document,
    pub epochs: HashMap<usize, u64>,
    dirty: bool,
    mutation_bytes: usize,
}

impl Dom {
    pub fn parse(source: &str, hello: &Hello) -> Result<(Shared, Vec<String>), HtmlError> {
        let mut document = Document::new(source, &hello.viewport, &hello.theme)?;
        let doc = document.blitz();
        let mut scripts = Vec::new();
        for id in doc
            .query_selector_all("script")
            .map_err(|_| HtmlError::ScriptDenied)?
        {
            let node = doc.get_node(id).ok_or(HtmlError::ScriptDenied)?;
            let element = node.element_data().ok_or(HtmlError::ScriptDenied)?;
            let ty = element
                .attr(LocalName::from("type"))
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if element.name.ns != ns!(html)
                || element.attr(LocalName::from("src")).is_some()
                || !matches!(
                    ty.as_str(),
                    "" | "text/javascript" | "application/javascript"
                )
            {
                continue;
            }
            let mut parent = node.parent;
            let mut inert = false;
            while let Some(n) = parent.and_then(|i| doc.get_node(i)) {
                if let Some(el) = n.element_data()
                    && (el.name.ns != ns!(html)
                        || matches!(el.name.local.as_ref(), "template" | "noscript"))
                {
                    inert = true;
                    break;
                }
                parent = n.parent;
            }
            if !inert {
                scripts.push(node.text_content());
            }
        }
        Ok((
            Rc::new(RefCell::new(Self {
                document,
                epochs: HashMap::new(),
                dirty: false,
                mutation_bytes: 0,
            })),
            scripts,
        ))
    }

    pub fn flush(&mut self) {
        if self.dirty {
            self.document.invalidate();
            self.dirty = false;
        }
    }

    // No host services or I/O are available here. Bound both retained mutations
    // (including detached nodes) and each individual synchronous operation.
    pub fn call(
        &mut self,
        op: &str,
        id: usize,
        name: &str,
        value: &str,
    ) -> DomResult<Option<String>> {
        if name.len() > 1024 || value.len() > 64 * 1024 {
            return Err("DOM argument limit");
        }
        let doc = self.document.blitz();
        match op {
            "byId" => {
                // Blitz 0.2 caches ids on attach but not on every id mutation.
                let ids = doc
                    .query_selector_all("[id]")
                    .map_err(|_| "Invalid selector")?;
                return Ok(ids
                    .into_iter()
                    .find(|&i| doc.get_node(i).and_then(|n| n.attr("id".into())) == Some(name))
                    .map(|i| i.to_string()));
            }
            "query" => {
                return Ok(Some(
                    doc.query_selector_all(name)
                        .map_err(|_| "Invalid selector")?
                        .into_iter()
                        .map(|i| i.to_string())
                        .collect::<Vec<_>>()
                        .join(","),
                ));
            }
            "create" => {
                if !movable(name) {
                    return Err("Unsupported element");
                }
                if doc.tree().len() >= 50_000 {
                    return Err("DOM node limit");
                }
                let key = doc
                    .mutate()
                    .create_element(QualName::new(None, ns!(html), name.into()), Vec::new());
                return Ok(Some(key.to_string()));
            }
            _ => {}
        }
        let node = doc.get_node(id).ok_or("Stale node")?;
        let element = node.element_data().ok_or("Expected element")?;
        match op {
            "read" => return Ok(node.attr(LocalName::from(name)).map(str::to_owned)),
            "text" => return Ok(Some(node.text_content())),
            "children" => {
                return Ok(Some(
                    node.children
                        .iter()
                        .filter(|&&child| doc.tree()[child].is_element())
                        .map(usize::to_string)
                        .collect::<Vec<_>>()
                        .join(","),
                ));
            }
            "first" => {
                return Ok(node
                    .children
                    .iter()
                    .find(|&&child| doc.tree()[child].is_element())
                    .map(usize::to_string));
            }
            "next" => {
                let Some((parent, index)) = node.parent.zip(node.child_index()) else {
                    return Ok(None);
                };
                return Ok(doc.tree()[parent].children[index + 1..]
                    .iter()
                    .find(|&&child| doc.tree()[child].is_element())
                    .map(usize::to_string));
            }
            "matches" | "closest" => {
                // Match directly against the node, including detached subtrees.
                // Blitz constructs its stylist in NoQuirks mode.
                let list = doc
                    .try_parse_selector_list(name)
                    .map_err(|_| "Invalid selector")?;
                let found = if op == "closest" {
                    element_closest(node, &list, QuirksMode::NoQuirks)
                } else {
                    element_matches(&node, &list, QuirksMode::NoQuirks).then_some(node)
                };
                return Ok(found.map(|n| n.id.to_string()));
            }
            "dataKeys" => {
                let names = element
                    .attrs()
                    .iter()
                    .filter_map(|attr| attr.name.local.as_ref().strip_prefix("data-"))
                    .filter(|name| !name.bytes().any(|b| b.is_ascii_uppercase()))
                    .collect::<Vec<_>>();
                return serde_json::to_string(&names)
                    .map(Some)
                    .map_err(|_| "Invalid dataset");
            }
            "parent" => {
                return Ok(node
                    .parent
                    .filter(|&i| doc.get_node(i).is_some_and(|n| n.is_element()))
                    .map(|i| i.to_string()));
            }
            "tag" => return Ok(Some(element.name.local.to_string())),
            _ => {}
        }
        if element.name.ns != ns!(html)
            || matches!(
                element.name.local.as_ref(),
                "script"
                    | "style"
                    | "link"
                    | "base"
                    | "meta"
                    | "html"
                    | "head"
                    | "template"
                    | "iframe"
            )
        {
            return Err("Read-only element");
        }
        if self.mutation_bytes + value.len() + name.len() > MAX_HTML * 2 {
            return Err("DOM mutation budget");
        }
        match op {
            "write" | "clear" => {
                if !(matches!(
                    name,
                    "id" | "class"
                        | "title"
                        | "value"
                        | "checked"
                        | "disabled"
                        | "placeholder"
                        | "hidden"
                        | "role"
                        | "alt"
                        | "name"
                        | "tabindex"
                        | "style"
                ) || name.starts_with("aria-")
                    || name.starts_with("data-"))
                {
                    return Err("Unsupported attribute");
                }
                if name == "style" {
                    let s = value.to_ascii_lowercase();
                    if s.contains("url")
                        || s.contains('@')
                        || s.contains('\\')
                        || s.contains("/*")
                        || s.contains("image-set")
                    {
                        return Err("External style resource disabled");
                    }
                }
                let attr = QualName::new(None, ns!(), name.into());
                let mut dom = doc.mutate();
                if op == "clear" {
                    if name == "checked" {
                        dom.set_attribute(id, attr.clone(), "false");
                    }
                    dom.clear_attribute(id, attr);
                } else {
                    dom.set_attribute(id, attr, value);
                }
            }
            "replace" => {
                let children = node.children.clone();
                if children.len() == 1
                    && doc
                        .get_node(children[0])
                        .is_some_and(|n| n.text_data().is_some())
                {
                    doc.mutate().set_node_text(children[0], value);
                } else {
                    if doc.tree().len() >= 50_000 {
                        return Err("DOM node limit");
                    }
                    let mut dom = doc.mutate();
                    for child in children {
                        detach(&mut dom, child, &mut self.epochs);
                    }
                    if !value.is_empty() {
                        let text = dom.create_text_node(value);
                        dom.append_children(id, &[text]);
                    }
                }
            }
            "append" => {
                let child = name.parse::<usize>().map_err(|_| "Expected child node")?;
                check_append(doc, id, child)?;
                let mut dom = doc.mutate();
                if dom.parent_id(child).is_some() {
                    detach(&mut dom, child, &mut self.epochs);
                }
                dom.append_children(id, &[child]);
            }
            "remove" => {
                if element.name.local.as_ref() == "body" {
                    return Err("Cannot detach body");
                }
                if node.parent.is_some() {
                    detach(&mut doc.mutate(), id, &mut self.epochs);
                }
            }
            _ => return Err("Unsupported DOM operation"),
        }
        self.mutation_bytes += value.len() + name.len();
        self.dirty = true;
        Ok(None)
    }
}

// Invalidate even a remove + append in one JS task, invisible to layout.
fn detach(doc: &mut blitz_dom::DocumentMutator<'_>, id: usize, epochs: &mut HashMap<usize, u64>) {
    let mut stack = vec![id];
    while let Some(index) = stack.pop() {
        *epochs.entry(index).or_insert(1) += 1;
        stack.extend(doc.child_ids(index));
    }
    doc.remove_node(id);
}

fn check_append(doc: &BaseDocument, parent: usize, child: usize) -> DomResult<()> {
    let el = doc
        .get_node(child)
        .and_then(|n| n.element_data())
        .ok_or("Expected child")?;
    if el.name.ns != ns!(html) || !movable(el.name.local.as_ref()) {
        return Err("Unsupported child");
    }
    let mut current = Some(parent);
    let mut depth = 0;
    while let Some(index) = current {
        if index == child {
            return Err("DOM cycle");
        }
        depth += 1;
        current = doc.get_node(index).ok_or("Stale node")?.parent;
    }
    let mut stack = vec![(child, depth)];
    while let Some((id, d)) = stack.pop() {
        if d > 128 {
            return Err("DOM depth limit");
        }
        let node = doc.get_node(id).ok_or("Stale node")?;
        stack.extend(node.children.iter().map(|&i| (i, d + 1)));
    }
    Ok(())
}
