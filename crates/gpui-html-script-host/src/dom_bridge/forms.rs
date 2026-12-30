use super::id_index::IdIndex;
use blitz_dom::{
    BaseDocument, ElementData, LocalName, QualName, RestyleHint, local_name,
    node::SpecialElementData, ns,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

const NO_SELECTION_ATTR: &str = "data-gpui-no-selection";

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub(super) enum ActivationSnapshot {
    Checkbox { was: bool },
    Radio { was: bool, prev: Vec<usize> },
}

pub(super) enum ActivationResult {
    None,
    Disabled,
    Activated(ActivationSnapshot),
}

pub(super) fn is_checkbox(el: &ElementData) -> bool {
    el.name.ns == ns!(html)
        && el.name.local == local_name!("input")
        && el
            .attr(local_name!("type"))
            .is_some_and(|t| t.eq_ignore_ascii_case("checkbox"))
}

pub(super) fn is_radio(el: &ElementData) -> bool {
    el.name.ns == ns!(html)
        && el.name.local == local_name!("input")
        && el
            .attr(local_name!("type"))
            .is_some_and(|t| t.eq_ignore_ascii_case("radio"))
}

pub(super) fn is_checkable(el: &ElementData) -> bool {
    is_checkbox(el) || is_radio(el)
}

pub(super) fn is_select(el: &ElementData) -> bool {
    el.name.ns == ns!(html) && el.name.local == local_name!("select")
}

pub(super) fn is_option(el: &ElementData) -> bool {
    el.name.ns == ns!(html) && el.name.local == local_name!("option")
}

pub(super) fn is_optgroup(el: &ElementData) -> bool {
    el.name.ns == ns!(html) && el.name.local == local_name!("optgroup")
}

pub(super) fn is_form_control(el: &ElementData) -> bool {
    el.name.ns == ns!(html)
        && matches!(
            el.name.local.as_ref(),
            "input" | "button" | "select" | "textarea"
        )
}

pub(super) fn is_safe_type_value(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "text"
            | "password"
            | "email"
            | "number"
            | "search"
            | "tel"
            | "url"
            | "checkbox"
            | "radio"
            | "hidden"
            | "button"
            | "submit"
            | "reset"
    )
}

pub(super) fn is_option_disabled(doc: &BaseDocument, option_id: usize) -> bool {
    let Some(node) = doc.get_node(option_id) else {
        return false;
    };
    let Some(el) = node.element_data().filter(|e| is_option(e)) else {
        return false;
    };
    if el.has_attr(local_name!("disabled")) {
        return true;
    }
    node.parent
        .and_then(|pid| doc.get_node(pid))
        .and_then(|p| p.element_data())
        .is_some_and(|p| is_optgroup(p) && p.has_attr(local_name!("disabled")))
}

pub(super) fn is_control_disabled(doc: &BaseDocument, id: usize) -> bool {
    let Some(node) = doc.get_node(id) else {
        return false;
    };
    let Some(el) = node.element_data() else {
        return false;
    };
    if is_option(el) {
        return is_option_disabled(doc, id);
    }
    if el.has_attr(local_name!("disabled")) {
        return true;
    }
    if !is_form_control(el) {
        return false;
    }
    // HTML disabled fieldset rule: descendants of a disabled <fieldset> are
    // disabled unless they are inside that fieldset's first <legend> child.
    let mut child_id = id;
    let mut current = node.parent;
    while let Some(anc_id) = current {
        let Some(anc) = doc.get_node(anc_id) else {
            break;
        };
        if let Some(anc_el) = anc.element_data()
            && anc_el.name.ns == ns!(html)
            && anc_el.name.local == local_name!("fieldset")
            && anc_el.has_attr(local_name!("disabled"))
        {
            let first_legend = anc.children.iter().copied().find(|&cid| {
                doc.get_node(cid)
                    .and_then(|n| n.element_data())
                    .is_some_and(|e| {
                        e.name.ns == ns!(html) && e.name.local == local_name!("legend")
                    })
            });
            if first_legend != Some(child_id) {
                return true;
            }
        }
        child_id = anc_id;
        current = anc.parent;
    }
    false
}

pub(super) fn is_checked(el: &ElementData) -> bool {
    if is_checkable(el) {
        el.checkbox_input_checked()
            .unwrap_or_else(|| el.has_attr(local_name!("checked")))
    } else {
        el.has_attr(local_name!("checked"))
    }
}

pub(super) fn sync_checkbox_special_data(doc: &mut BaseDocument, id: usize, checked: bool) {
    let parent = doc.get_node(id).and_then(|n| n.parent);
    if let Some(node) = doc.get_node_mut(id) {
        if let Some(el) = node.element_data_mut()
            && is_checkable(el)
        {
            el.special_data = SpecialElementData::CheckboxInput(checked);
        }
        node.set_restyle_hint(RestyleHint::restyle_subtree());
    }
    if let Some(parent_id) = parent
        && let Some(parent_node) = doc.get_node_mut(parent_id)
    {
        parent_node.set_restyle_hint(RestyleHint::restyle_subtree());
    }
}

pub(super) fn set_checked_single(doc: &mut BaseDocument, id: usize, checked: bool) {
    let attr = QualName::new(None, ns!(), local_name!("checked"));
    {
        let mut dom = doc.mutate();
        if checked {
            dom.set_attribute(id, attr, "true");
        } else {
            dom.clear_attribute(id, attr);
        }
    }
    sync_checkbox_special_data(doc, id, checked);
}

fn tree_root(doc: &BaseDocument, mut id: usize) -> usize {
    while let Some(parent) = doc.get_node(id).and_then(|n| n.parent) {
        id = parent;
    }
    id
}

fn form_owner(doc: &BaseDocument, id: usize, id_index: &mut IdIndex) -> Option<usize> {
    let node = doc.get_node(id)?;
    let el = node.element_data()?;
    if node.flags.is_in_document()
        && let Some(form_id) = el.attr(local_name!("form"))
    {
        return id_index.get(doc, form_id).filter(|&fid| {
            doc.get_node(fid)
                .and_then(|n| n.element_data())
                .is_some_and(|e| e.name.ns == ns!(html) && e.name.local == local_name!("form"))
        });
    }
    let mut current = node.parent;
    while let Some(anc_id) = current {
        let anc = doc.get_node(anc_id)?;
        if anc
            .element_data()
            .is_some_and(|e| e.name.ns == ns!(html) && e.name.local == local_name!("form"))
        {
            return Some(anc_id);
        }
        current = anc.parent;
    }
    None
}

pub(super) fn radio_group_peers(
    doc: &BaseDocument,
    id: usize,
    id_index: &mut IdIndex,
) -> Vec<usize> {
    let Some(name) = doc
        .get_node(id)
        .and_then(|n| n.element_data())
        .filter(|e| is_radio(e))
        .and_then(|e| e.attr(local_name!("name")))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
    else {
        return Vec::new();
    };
    let owner = form_owner(doc, id, id_index);
    let root = tree_root(doc, id);
    let mut peers = Vec::new();
    let mut stack = vec![root];
    while let Some(curr) = stack.pop() {
        let Some(node) = doc.get_node(curr) else {
            continue;
        };
        if curr != id
            && let Some(el) = node.element_data()
            && is_radio(el)
            && el.attr(local_name!("name")) == Some(name.as_str())
            && form_owner(doc, curr, id_index) == owner
        {
            peers.push(curr);
        }
        for &child in node.children.iter().rev() {
            stack.push(child);
        }
    }
    peers
}

pub(super) fn set_checked_with_group(
    doc: &mut BaseDocument,
    id: usize,
    checked: bool,
    id_index: &mut IdIndex,
) {
    if checked
        && doc
            .get_node(id)
            .and_then(|n| n.element_data())
            .is_some_and(is_radio)
    {
        for peer in radio_group_peers(doc, id, id_index) {
            if doc
                .get_node(peer)
                .and_then(|n| n.element_data())
                .is_some_and(is_checked)
            {
                set_checked_single(doc, peer, false);
            }
        }
    }
    set_checked_single(doc, id, checked);
}

pub(super) fn activate_control(
    doc: &mut BaseDocument,
    id: usize,
    id_index: &mut IdIndex,
) -> (ActivationResult, bool) {
    let Some(el) = doc.get_node(id).and_then(|n| n.element_data()) else {
        return (ActivationResult::None, false);
    };
    if is_checkbox(el) {
        if is_control_disabled(doc, id) {
            return (ActivationResult::Disabled, false);
        }
        let was = is_checked(el);
        set_checked_single(doc, id, !was);
        return (
            ActivationResult::Activated(ActivationSnapshot::Checkbox { was }),
            true,
        );
    }
    if is_radio(el) {
        if is_control_disabled(doc, id) {
            return (ActivationResult::Disabled, false);
        }
        let was = is_checked(el);
        let prev: Vec<usize> = radio_group_peers(doc, id, id_index)
            .into_iter()
            .filter(|&peer| {
                doc.get_node(peer)
                    .and_then(|n| n.element_data())
                    .is_some_and(is_checked)
            })
            .collect();
        let mutated = !was || !prev.is_empty();
        for &peer in &prev {
            set_checked_single(doc, peer, false);
        }
        if mutated {
            set_checked_single(doc, id, true);
        }
        return (
            ActivationResult::Activated(ActivationSnapshot::Radio { was, prev }),
            mutated,
        );
    }
    if is_form_control(el) && is_control_disabled(doc, id) {
        return (ActivationResult::Disabled, false);
    }
    (ActivationResult::None, false)
}

pub(super) fn revert_control(
    doc: &mut BaseDocument,
    id: usize,
    snapshot_json: &str,
) -> Result<(), &'static str> {
    let snapshot: ActivationSnapshot =
        serde_json::from_str(snapshot_json).map_err(|_| "Invalid control state")?;
    match snapshot {
        ActivationSnapshot::Checkbox { was } => {
            if doc
                .get_node(id)
                .and_then(|n| n.element_data())
                .is_some_and(is_checkbox)
            {
                set_checked_single(doc, id, was);
            }
        }
        ActivationSnapshot::Radio { was, prev } => {
            if doc
                .get_node(id)
                .and_then(|n| n.element_data())
                .is_some_and(is_radio)
            {
                set_checked_single(doc, id, was);
            }
            for peer in prev {
                if doc
                    .get_node(peer)
                    .and_then(|n| n.element_data())
                    .is_some_and(is_radio)
                {
                    set_checked_single(doc, peer, true);
                }
            }
        }
    }
    Ok(())
}

pub(super) fn select_options(doc: &BaseDocument, select_id: usize) -> Vec<usize> {
    let Some(select) = doc.get_node(select_id) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for &cid in &select.children {
        let Some(child) = doc.get_node(cid) else {
            continue;
        };
        let Some(el) = child.element_data() else {
            continue;
        };
        if is_option(el) {
            out.push(cid);
        } else if is_optgroup(el) {
            for &oid in &child.children {
                if doc
                    .get_node(oid)
                    .and_then(|n| n.element_data())
                    .is_some_and(is_option)
                {
                    out.push(oid);
                }
            }
        }
    }
    out
}

pub(super) fn owning_select(doc: &BaseDocument, node_id: usize) -> Option<usize> {
    let parent_id = doc.get_node(node_id)?.parent?;
    let parent = doc.get_node(parent_id)?;
    let pel = parent.element_data()?;
    if is_select(pel) {
        return Some(parent_id);
    }
    if is_optgroup(pel) {
        let grand_id = parent.parent?;
        if doc
            .get_node(grand_id)
            .and_then(|n| n.element_data())
            .is_some_and(is_select)
        {
            return Some(grand_id);
        }
    }
    None
}

pub(super) fn option_value(doc: &BaseDocument, option_id: usize) -> String {
    let Some(node) = doc.get_node(option_id) else {
        return String::new();
    };
    if let Some(val) = node
        .element_data()
        .and_then(|el| el.attr(local_name!("value")))
    {
        return val.to_owned();
    }
    // HTML "strip and collapse ASCII whitespace" for option text fallback.
    let mut out = String::new();
    for part in node.text_content().split_ascii_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(part);
    }
    out
}

pub(super) fn selected_option_index(
    doc: &BaseDocument,
    select_id: usize,
    deselected: &HashSet<usize>,
) -> Option<usize> {
    let options = select_options(doc, select_id);
    if options.is_empty() {
        return None;
    }
    if let Some(pos) = options.iter().rposition(|&oid| {
        doc.get_node(oid)
            .and_then(|n| n.element_data())
            .is_some_and(|e| e.has_attr(local_name!("selected")))
    }) {
        return Some(pos);
    }
    if deselected.contains(&select_id) {
        return None;
    }
    options
        .iter()
        .position(|&oid| !is_option_disabled(doc, oid))
}

pub(super) fn select_value(
    doc: &BaseDocument,
    select_id: usize,
    deselected: &HashSet<usize>,
) -> String {
    let options = select_options(doc, select_id);
    selected_option_index(doc, select_id, deselected)
        .and_then(|i| options.get(i).copied())
        .map(|oid| option_value(doc, oid))
        .unwrap_or_default()
}

pub(super) fn apply_select_index(
    doc: &mut BaseDocument,
    select_id: usize,
    index: Option<usize>,
    deselected: &mut HashSet<usize>,
) -> bool {
    let options = select_options(doc, select_id);
    let target = index.filter(|&i| i < options.len());
    let mut changed = false;
    let selected_attr = QualName::new(None, ns!(), local_name!("selected"));
    for (i, &oid) in options.iter().enumerate() {
        let want = target == Some(i);
        let has = doc
            .get_node(oid)
            .and_then(|n| n.element_data())
            .is_some_and(|e| e.has_attr(local_name!("selected")));
        if want && !has {
            doc.mutate().set_attribute(oid, selected_attr.clone(), "");
            changed = true;
        } else if !want && has {
            doc.mutate().clear_attribute(oid, selected_attr.clone());
            changed = true;
        }
    }
    let value_attr = QualName::new(None, ns!(), local_name!("value"));
    let no_selection_name = LocalName::from(NO_SELECTION_ATTR);
    let no_selection_attr = QualName::new(None, ns!(), no_selection_name.clone());
    if let Some(i) = target {
        deselected.remove(&select_id);
        let had_no_selection = doc
            .get_node(select_id)
            .and_then(|n| n.element_data())
            .is_some_and(|e| e.has_attr(no_selection_name.clone()));
        if had_no_selection {
            doc.mutate().clear_attribute(select_id, no_selection_attr);
            changed = true;
        }
        let val = option_value(doc, options[i]);
        let cur = doc
            .get_node(select_id)
            .and_then(|n| n.element_data())
            .and_then(|e| e.attr(local_name!("value")));
        if cur != Some(val.as_str()) {
            doc.mutate().set_attribute(select_id, value_attr, &val);
            changed = true;
        }
    } else {
        deselected.insert(select_id);
        let has_no_selection = doc
            .get_node(select_id)
            .and_then(|n| n.element_data())
            .is_some_and(|e| e.has_attr(no_selection_name.clone()));
        if !has_no_selection {
            doc.mutate().set_attribute(select_id, no_selection_attr, "");
            changed = true;
        }
        let had = doc
            .get_node(select_id)
            .and_then(|n| n.element_data())
            .is_some_and(|e| e.has_attr(local_name!("value")));
        if had {
            doc.mutate().clear_attribute(select_id, value_attr);
            changed = true;
        }
    }
    changed
}

pub(super) fn sync_select(
    doc: &mut BaseDocument,
    select_id: usize,
    deselected: &mut HashSet<usize>,
) -> bool {
    let options = select_options(doc, select_id);
    if options.is_empty() {
        deselected.remove(&select_id);
        let mut changed = false;
        let no_selection_name = LocalName::from(NO_SELECTION_ATTR);
        let no_selection_attr = QualName::new(None, ns!(), no_selection_name.clone());
        let has_no_selection = doc
            .get_node(select_id)
            .and_then(|n| n.element_data())
            .is_some_and(|e| e.has_attr(no_selection_name));
        if !has_no_selection {
            doc.mutate().set_attribute(select_id, no_selection_attr, "");
            changed = true;
        }
        let had = doc
            .get_node(select_id)
            .and_then(|n| n.element_data())
            .is_some_and(|e| e.has_attr(local_name!("value")));
        if had {
            doc.mutate()
                .clear_attribute(select_id, QualName::new(None, ns!(), local_name!("value")));
            changed = true;
        }
        return changed;
    }
    let idx = selected_option_index(doc, select_id, deselected);
    apply_select_index(doc, select_id, idx, deselected)
}

/// Normalize initial radio groups (last checked wins) and `<select>` option/value
/// attributes so DOM reads, `paint_sink`, and `HitRegion.label` agree from frame 1.
pub(super) fn normalize_initial_controls(
    doc: &mut BaseDocument,
    id_index: &mut IdIndex,
    deselected: &mut HashSet<usize>,
) -> bool {
    let mut changed = false;
    let mut last_radio: HashMap<(Option<usize>, String), usize> = HashMap::new();
    let mut uncheck_radios = Vec::new();
    let mut selects = Vec::new();

    let root = doc.root_element().id;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let Some(node) = doc.get_node(id) else {
            continue;
        };
        if let Some(el) = node.element_data() {
            if is_radio(el)
                && is_checked(el)
                && let Some(name) = el.attr(local_name!("name")).filter(|s| !s.is_empty())
            {
                let key = (form_owner(doc, id, id_index), name.to_owned());
                if let Some(prev) = last_radio.insert(key, id) {
                    uncheck_radios.push(prev);
                }
            } else if is_select(el) {
                selects.push(id);
            }
        }
        for &child in node.children.iter().rev() {
            stack.push(child);
        }
    }

    for id in uncheck_radios {
        set_checked_single(doc, id, false);
        changed = true;
    }
    for sid in selects {
        if sync_select(doc, sid, deselected) {
            changed = true;
        }
    }
    changed
}
