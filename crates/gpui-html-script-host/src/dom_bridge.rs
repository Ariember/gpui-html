//! A bridge owns exactly one engine document for one generation. Element removal
//! detaches nodes without freeing their slots. The JS context and every key it
//! contains die together, so a detached handle cannot address a reused slot.
mod forms;
mod geometry;
mod id_index;

use blitz_dom::{BaseDocument, LocalName, QualName, local_name, ns};
use forms::ActivationResult;
use gpui_html_engine::Document;
use gpui_html_protocol::{HtmlError, HtmlTheme, MAX_HTML, Viewport, ipc::Hello};
use id_index::IdIndex;
use serde::Deserialize;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
};
use style::{
    context::QuirksMode,
    dom_apis::{element_closest, element_matches},
};

pub type Shared = Rc<RefCell<Dom>>;
type DomResult<T> = Result<T, &'static str>;

const MAX_REPLACE_CHILDREN: usize = 4096;

#[derive(Deserialize)]
#[serde(untagged)]
enum ReplaceItem {
    Element(usize),
    Text(String),
}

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
            | "textarea"
            | "select"
            | "option"
            | "optgroup"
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
    layout_dirty: bool,
    forced_relayouts: usize,
    mutation_bytes: usize,
    viewport: Viewport,
    theme: HtmlTheme,
    id_index: IdIndex,
    deselected_selects: HashSet<usize>,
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
        let mut id_index = IdIndex::build(doc);
        let mut deselected_selects = HashSet::new();
        let normalized =
            forms::normalize_initial_controls(doc, &mut id_index, &mut deselected_selects);
        Ok((
            Rc::new(RefCell::new(Self {
                document,
                epochs: HashMap::new(),
                dirty: normalized,
                layout_dirty: normalized,
                forced_relayouts: 0,
                mutation_bytes: 0,
                viewport: hello.viewport,
                theme: hello.theme.clone(),
                id_index,
                deselected_selects,
            })),
            scripts,
        ))
    }

    pub fn set_viewport(&mut self, viewport: Viewport, theme: &HtmlTheme) -> Result<(), HtmlError> {
        if [viewport.width, viewport.height, viewport.scale]
            .iter()
            .any(|n| !n.is_finite() || *n <= 0.)
            || !viewport.scroll_x.is_finite()
            || !viewport.scroll_y.is_finite()
            || !(0.5..=3.).contains(&viewport.zoom)
            || viewport.width > 65536.
            || viewport.height > 65536.
        {
            return Err(HtmlError::InvalidConfig("CSS viewport".into()));
        }
        let layout_changed = (viewport.width, viewport.height)
            != (self.viewport.width, self.viewport.height)
            || self.theme != *theme;
        if layout_changed {
            if self.dirty {
                self.document.invalidate();
                self.dirty = false;
            }
            self.document.resolve(&viewport, theme)?;
            self.layout_dirty = false;
            self.theme = theme.clone();
        }
        self.viewport = viewport;
        Ok(())
    }

    pub fn flush(&mut self) {
        self.forced_relayouts = 0;
        if self.dirty {
            self.document.invalidate();
            self.dirty = false;
            self.layout_dirty = false;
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
        if op == "rect" {
            let rect = geometry::bounding_rect(
                &mut self.document,
                &mut self.layout_dirty,
                &mut self.forced_relayouts,
                &self.viewport,
                id,
            )?;
            return serde_json::to_string(&rect)
                .map(Some)
                .map_err(|_| "Invalid geometry");
        }
        let doc = self.document.blitz();
        match op {
            "byId" => {
                return Ok(self.id_index.get(doc, name).map(|i| i.to_string()));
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
            "options" => {
                if !forms::is_select(element) {
                    return Ok(None);
                }
                return Ok(Some(
                    forms::select_options(doc, id)
                        .into_iter()
                        .map(|i| i.to_string())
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
                    .filter(|name| {
                        *name != "gpui-no-selection"
                            && !name.bytes().any(|b| b.is_ascii_uppercase())
                    })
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
            "connected" => return Ok(node.flags.is_in_document().then(|| "1".into())),
            "disabled" => return Ok(forms::is_control_disabled(doc, id).then(|| "1".into())),
            "getChecked" => return Ok(forms::is_checked(element).then(|| "1".into())),
            "getValue" => {
                let val = if forms::is_select(element) {
                    forms::select_value(doc, id, &self.deselected_selects)
                } else if forms::is_option(element) {
                    forms::option_value(doc, id)
                } else if forms::is_checkable(element) {
                    element
                        .attr(local_name!("value"))
                        .unwrap_or("on")
                        .to_owned()
                } else {
                    element.attr(local_name!("value")).unwrap_or("").to_owned()
                };
                return Ok(Some(val));
            }
            "getSelectedIndex" => {
                if !forms::is_select(element) {
                    return Ok(None);
                }
                let index = forms::selected_option_index(doc, id, &self.deselected_selects)
                    .map_or(-1_isize, |i| i as isize);
                return Ok(Some(index.to_string()));
            }
            "getSelected" => {
                if !forms::is_option(element) {
                    return Ok(None);
                }
                let selected = if let Some(select_id) = forms::owning_select(doc, id) {
                    let options = forms::select_options(doc, select_id);
                    forms::selected_option_index(doc, select_id, &self.deselected_selects)
                        .and_then(|i| options.get(i).copied())
                        == Some(id)
                } else {
                    element.has_attr(local_name!("selected"))
                };
                return Ok(Some(if selected { "1" } else { "0" }.into()));
            }
            "activateControl" => {
                if self.mutation_bytes + 8 > MAX_HTML * 2 {
                    return Err("DOM mutation budget");
                }
                let (result, mutated) = forms::activate_control(doc, id, &mut self.id_index);
                if mutated {
                    self.mutation_bytes += 8;
                    self.dirty = true;
                    self.layout_dirty = true;
                }
                return match result {
                    ActivationResult::None => Ok(None),
                    ActivationResult::Disabled => Ok(Some("disabled".into())),
                    ActivationResult::Activated(snapshot) => serde_json::to_string(&snapshot)
                        .map(Some)
                        .map_err(|_| "Invalid control state"),
                };
            }
            "selectOption" => {
                if !forms::is_select(element) {
                    return Err("Unsupported event");
                }
                let index = parse_decimal_index(value)?;
                if forms::is_control_disabled(doc, id) {
                    return Ok(None);
                }
                let options = forms::select_options(doc, id);
                let Some(&opt_id) = options.get(index) else {
                    return Ok(None);
                };
                if forms::is_option_disabled(doc, opt_id) {
                    return Ok(None);
                }
                let prev = forms::selected_option_index(doc, id, &self.deselected_selects);
                if prev == Some(index) {
                    if forms::apply_select_index(doc, id, Some(index), &mut self.deselected_selects)
                    {
                        self.dirty = true;
                        self.layout_dirty = true;
                    }
                    return Ok(None);
                }
                if self.mutation_bytes + value.len() + 8 > MAX_HTML * 2 {
                    return Err("DOM mutation budget");
                }
                forms::apply_select_index(doc, id, Some(index), &mut self.deselected_selects);
                self.mutation_bytes += value.len() + 8;
                self.dirty = true;
                self.layout_dirty = true;
                return Ok(Some("1".into()));
            }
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
        let is_connected = node.flags.is_in_document();
        let tag = element.name.local.clone();
        match op {
            "write" | "clear" => {
                let allowed_type = name == "type"
                    && matches!(tag.as_ref(), "input" | "button")
                    && (op == "clear" || forms::is_safe_type_value(value));
                if !(allowed_type
                    || matches!(
                        name,
                        "id" | "class"
                            | "title"
                            | "value"
                            | "checked"
                            | "selected"
                            | "disabled"
                            | "placeholder"
                            | "hidden"
                            | "role"
                            | "alt"
                            | "name"
                            | "tabindex"
                            | "style"
                    )
                    || name.starts_with("aria-")
                    || name.starts_with("data-"))
                {
                    return Err("Unsupported attribute");
                }
                if name == "style" && op == "write" {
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
                {
                    let mut dom = doc.mutate();
                    if op == "clear" {
                        dom.clear_attribute(id, attr);
                    } else if allowed_type && tag == local_name!("input") {
                        // Match initial layout even when JS supplies mixed-case HTML keywords.
                        dom.set_attribute(id, attr, &value.to_ascii_lowercase());
                    } else {
                        dom.set_attribute(id, attr, value);
                    }
                }
                if name == "id" && is_connected {
                    self.id_index
                        .on_id_change(id, (op == "write").then_some(value));
                } else if name == "checked" {
                    forms::sync_checkbox_special_data(doc, id, op == "write");
                } else if name == "type"
                    && doc
                        .get_node(id)
                        .and_then(|n| n.element_data())
                        .is_some_and(forms::is_checkable)
                {
                    let checked = doc
                        .get_node(id)
                        .and_then(|n| n.element_data())
                        .is_some_and(|e| e.has_attr(local_name!("checked")));
                    forms::sync_checkbox_special_data(doc, id, checked);
                } else if name == "selected" && tag == local_name!("option") {
                    if let Some(select_id) = forms::owning_select(doc, id) {
                        if op == "write" {
                            let pos = forms::select_options(doc, select_id)
                                .iter()
                                .position(|&oid| oid == id);
                            forms::apply_select_index(
                                doc,
                                select_id,
                                pos,
                                &mut self.deselected_selects,
                            );
                        } else {
                            self.deselected_selects.remove(&select_id);
                            forms::sync_select(doc, select_id, &mut self.deselected_selects);
                        }
                    }
                } else if name == "value" && tag == local_name!("option") {
                    if let Some(select_id) = forms::owning_select(doc, id) {
                        forms::sync_select(doc, select_id, &mut self.deselected_selects);
                    }
                } else if name == "disabled"
                    && matches!(tag.as_ref(), "option" | "optgroup")
                    && let Some(select_id) = forms::owning_select(doc, id)
                {
                    forms::sync_select(doc, select_id, &mut self.deselected_selects);
                }
            }
            "setChecked" => {
                forms::set_checked_with_group(doc, id, value == "1", &mut self.id_index);
            }
            "revertControl" => {
                forms::revert_control(doc, id, value)?;
            }
            "setValue" => {
                if tag == local_name!("select") {
                    let found = forms::select_options(doc, id)
                        .into_iter()
                        .position(|oid| forms::option_value(doc, oid) == value);
                    forms::apply_select_index(doc, id, found, &mut self.deselected_selects);
                } else {
                    let attr = QualName::new(None, ns!(), local_name!("value"));
                    doc.mutate().set_attribute(id, attr, value);
                    if tag == local_name!("option")
                        && let Some(select_id) = forms::owning_select(doc, id)
                    {
                        forms::sync_select(doc, select_id, &mut self.deselected_selects);
                    }
                }
            }
            "setSelectedIndex" => {
                if tag != local_name!("select") {
                    return Ok(None);
                }
                let index = value.parse::<i64>().map_err(|_| "Invalid option index")?;
                let target = (index >= 0).then_some(index as usize);
                forms::apply_select_index(doc, id, target, &mut self.deselected_selects);
            }
            "setSelected" => {
                if tag != local_name!("option") {
                    return Ok(None);
                }
                let want = value == "1";
                if let Some(select_id) = forms::owning_select(doc, id) {
                    if want {
                        let pos = forms::select_options(doc, select_id)
                            .iter()
                            .position(|&oid| oid == id);
                        forms::apply_select_index(
                            doc,
                            select_id,
                            pos,
                            &mut self.deselected_selects,
                        );
                    } else {
                        doc.mutate().clear_attribute(
                            id,
                            QualName::new(None, ns!(), local_name!("selected")),
                        );
                        self.deselected_selects.remove(&select_id);
                        forms::sync_select(doc, select_id, &mut self.deselected_selects);
                    }
                } else {
                    let attr = QualName::new(None, ns!(), local_name!("selected"));
                    let mut dom = doc.mutate();
                    if want {
                        dom.set_attribute(id, attr, "");
                    } else {
                        dom.clear_attribute(id, attr);
                    }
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
                        detach(&mut dom, child, &mut self.epochs, &mut self.id_index);
                    }
                    if !value.is_empty() {
                        let text = dom.create_text_node(value);
                        dom.append_children(id, &[text]);
                    }
                }
                if tag == local_name!("select") {
                    forms::sync_select(doc, id, &mut self.deselected_selects);
                } else if tag == local_name!("option")
                    && let Some(select_id) = forms::owning_select(doc, id)
                {
                    forms::sync_select(doc, select_id, &mut self.deselected_selects);
                }
            }
            "append" => {
                let child = name.parse::<usize>().map_err(|_| "Expected child node")?;
                insert_child(
                    doc,
                    id,
                    child,
                    None,
                    &mut self.epochs,
                    &mut self.id_index,
                    &mut self.deselected_selects,
                )?;
            }
            "insertBefore" => {
                let child = name.parse::<usize>().map_err(|_| "Expected child node")?;
                let reference = if value.is_empty() {
                    None
                } else {
                    Some(
                        value
                            .parse::<usize>()
                            .map_err(|_| "Expected reference node")?,
                    )
                };
                if !insert_child(
                    doc,
                    id,
                    child,
                    reference,
                    &mut self.epochs,
                    &mut self.id_index,
                    &mut self.deselected_selects,
                )? {
                    return Ok(None);
                }
            }
            "replaceChildren" => {
                replace_children(
                    doc,
                    id,
                    value,
                    &mut self.epochs,
                    &mut self.id_index,
                    &mut self.deselected_selects,
                )?;
            }
            "remove" => {
                if tag == local_name!("body") {
                    return Err("Cannot detach body");
                }
                let old_select = select_scope_for_parent(doc, node.parent);
                if node.parent.is_some() {
                    detach(&mut doc.mutate(), id, &mut self.epochs, &mut self.id_index);
                }
                if let Some(select_id) = old_select {
                    forms::sync_select(doc, select_id, &mut self.deselected_selects);
                }
            }
            _ => return Err("Unsupported DOM operation"),
        }
        self.mutation_bytes += value.len() + name.len();
        self.dirty = true;
        self.layout_dirty = true;
        Ok(None)
    }
}

fn parse_decimal_index(value: &str) -> DomResult<usize> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Invalid option index");
    }
    value.parse::<usize>().map_err(|_| "Invalid option index")
}

fn select_scope_for_parent(doc: &BaseDocument, parent: Option<usize>) -> Option<usize> {
    let pid = parent?;
    let el = doc.get_node(pid)?.element_data()?;
    if forms::is_select(el) {
        Some(pid)
    } else if forms::is_optgroup(el) {
        forms::owning_select(doc, pid)
    } else {
        None
    }
}

// Invalidate even a remove + append in one JS task, invisible to layout.
fn detach(
    doc: &mut blitz_dom::DocumentMutator<'_>,
    id: usize,
    epochs: &mut HashMap<usize, u64>,
    id_index: &mut IdIndex,
) {
    let mut stack = vec![id];
    while let Some(index) = stack.pop() {
        *epochs.entry(index).or_insert(1) += 1;
        id_index.on_disconnect(index);
        stack.extend(doc.child_ids(index));
    }
    doc.remove_node(id);
}

fn insert_child(
    doc: &mut BaseDocument,
    parent: usize,
    child: usize,
    reference: Option<usize>,
    epochs: &mut HashMap<usize, u64>,
    id_index: &mut IdIndex,
    deselected_selects: &mut HashSet<usize>,
) -> DomResult<bool> {
    check_append(doc, parent, child)?;
    if let Some(ref_id) = reference {
        if doc.get_node(ref_id).and_then(|n| n.parent) != Some(parent) {
            return Err("Reference node is not a child");
        }
        if child == ref_id {
            return Ok(false);
        }
    }
    let old_select = select_scope_for_parent(doc, doc.get_node(child).and_then(|n| n.parent));
    let new_select = select_scope_for_parent(doc, Some(parent));
    {
        let mut dom = doc.mutate();
        if dom.parent_id(child).is_some() {
            detach(&mut dom, child, epochs, id_index);
        }
        match reference {
            Some(ref_id) => dom.insert_nodes_before(ref_id, &[child]),
            None => dom.append_children(parent, &[child]),
        }
    }
    if doc
        .get_node(parent)
        .is_some_and(|n| n.flags.is_in_document())
    {
        id_index.on_attach_subtree(doc, child);
    }
    if let Some(sid) = old_select {
        forms::sync_select(doc, sid, deselected_selects);
    }
    if let Some(sid) = new_select
        && Some(sid) != old_select
    {
        forms::sync_select(doc, sid, deselected_selects);
    }
    Ok(true)
}

fn replace_children(
    doc: &mut BaseDocument,
    parent: usize,
    payload: &str,
    epochs: &mut HashMap<usize, u64>,
    id_index: &mut IdIndex,
    deselected_selects: &mut HashSet<usize>,
) -> DomResult<()> {
    let items: Vec<ReplaceItem> =
        serde_json::from_str(payload).map_err(|_| "Expected element or string")?;
    if items.len() > MAX_REPLACE_CHILDREN {
        return Err("DOM argument limit");
    }
    let new_text_nodes = items
        .iter()
        .filter(|item| matches!(item, ReplaceItem::Text(_)))
        .count();
    if doc.tree().len().saturating_add(new_text_nodes) > 50_000 {
        return Err("DOM node limit");
    }
    for item in &items {
        if let ReplaceItem::Element(cid) = *item {
            check_append(doc, parent, cid)?;
        }
    }

    // Match DOM DocumentFragment semantics: repeated element arguments move to
    // their last position instead of duplicating a child slot.
    let mut seen = HashSet::new();
    let mut keep = vec![true; items.len()];
    for (idx, item) in items.iter().enumerate().rev() {
        if let ReplaceItem::Element(cid) = *item
            && !seen.insert(cid)
        {
            keep[idx] = false;
        }
    }
    let final_items: Vec<ReplaceItem> = items
        .into_iter()
        .zip(keep)
        .filter_map(|(item, k)| k.then_some(item))
        .collect();

    let mut affected_selects = HashSet::new();
    if let Some(sid) = select_scope_for_parent(doc, Some(parent)) {
        affected_selects.insert(sid);
    }
    for item in &final_items {
        if let ReplaceItem::Element(cid) = *item
            && let Some(sid) =
                select_scope_for_parent(doc, doc.get_node(cid).and_then(|n| n.parent))
        {
            affected_selects.insert(sid);
        }
    }

    let existing = doc.tree()[parent].children.clone();
    {
        let mut dom = doc.mutate();
        for old_child in existing {
            detach(&mut dom, old_child, epochs, id_index);
        }
        for item in &final_items {
            match item {
                ReplaceItem::Element(cid) => {
                    if dom.parent_id(*cid).is_some() {
                        detach(&mut dom, *cid, epochs, id_index);
                    }
                    dom.append_children(parent, &[*cid]);
                }
                ReplaceItem::Text(text) => {
                    let tid = dom.create_text_node(text);
                    dom.append_children(parent, &[tid]);
                }
            }
        }
    }

    if doc
        .get_node(parent)
        .is_some_and(|n| n.flags.is_in_document())
    {
        for item in &final_items {
            if let ReplaceItem::Element(cid) = *item {
                id_index.on_attach_subtree(doc, cid);
            }
        }
    }
    for sid in affected_selects {
        forms::sync_select(doc, sid, deselected_selects);
    }
    Ok(())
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
