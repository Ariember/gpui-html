use blitz_dom::{BaseDocument, local_name};
use std::{cmp::Ordering, collections::HashMap};

struct IdBucket {
    nodes: Vec<usize>,
    /// True when `nodes` is sorted in document pre-order (`nodes[0]` is first).
    ordered: bool,
}

/// Connected-element index for `document.getElementById`, preserving HTML
/// tree-order precedence across duplicate IDs and DOM mutations without full
/// tree selector scans.
#[derive(Default)]
pub(super) struct IdIndex {
    entries: HashMap<String, IdBucket>,
    node_to_id: HashMap<usize, String>,
}

impl IdIndex {
    pub(super) fn build(doc: &BaseDocument) -> Self {
        let mut index = Self::default();
        let root = doc.root_element().id;
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let Some(node) = doc.get_node(id) else {
                continue;
            };
            if node.is_element()
                && let Some(attr) = node.attr(local_name!("id")).filter(|s| !s.is_empty())
            {
                let bucket = index
                    .entries
                    .entry(attr.to_owned())
                    .or_insert_with(|| IdBucket {
                        nodes: Vec::new(),
                        ordered: true,
                    });
                bucket.nodes.push(id);
                index.node_to_id.insert(id, attr.to_owned());
            }
            for &child in node.children.iter().rev() {
                stack.push(child);
            }
        }
        index
    }

    pub(super) fn get(&mut self, doc: &BaseDocument, name: &str) -> Option<usize> {
        if name.is_empty() {
            return None;
        }
        let bucket = self.entries.get_mut(name)?;
        if bucket.nodes.len() > 1 && !bucket.ordered {
            bucket.nodes.sort_by(|&a, &b| cmp_tree_order(doc, a, b));
            bucket.ordered = true;
        }
        bucket.nodes.first().copied()
    }

    pub(super) fn on_id_change(&mut self, node_id: usize, new_id: Option<&str>) {
        self.on_disconnect(node_id);
        if let Some(id) = new_id.filter(|s| !s.is_empty()) {
            self.on_connect(node_id, id);
        }
    }

    pub(super) fn on_disconnect(&mut self, node_id: usize) {
        let Some(old_id) = self.node_to_id.remove(&node_id) else {
            return;
        };
        if let Some(bucket) = self.entries.get_mut(&old_id) {
            // Removing an element preserves the relative order of remaining nodes.
            bucket.nodes.retain(|&id| id != node_id);
            if bucket.nodes.is_empty() {
                self.entries.remove(&old_id);
            }
        }
    }

    pub(super) fn on_attach_subtree(&mut self, doc: &BaseDocument, root_id: usize) {
        let mut stack = vec![root_id];
        while let Some(id) = stack.pop() {
            let Some(node) = doc.get_node(id) else {
                continue;
            };
            if node.is_element()
                && let Some(attr) = node.attr(local_name!("id")).filter(|s| !s.is_empty())
            {
                self.on_connect(id, attr);
            }
            for &child in node.children.iter().rev() {
                stack.push(child);
            }
        }
    }

    fn on_connect(&mut self, node_id: usize, id: &str) {
        if self.node_to_id.get(&node_id).map(String::as_str) == Some(id) {
            return;
        }
        self.on_disconnect(node_id);
        let bucket = self
            .entries
            .entry(id.to_owned())
            .or_insert_with(|| IdBucket {
                nodes: Vec::new(),
                ordered: true,
            });
        bucket.nodes.push(node_id);
        if bucket.nodes.len() > 1 {
            bucket.ordered = false;
        }
        self.node_to_id.insert(node_id, id.to_owned());
    }
}

fn ancestor_chain(doc: &BaseDocument, mut id: usize) -> Vec<usize> {
    let mut chain = Vec::new();
    while let Some(node) = doc.get_node(id) {
        chain.push(id);
        match node.parent {
            Some(parent) => id = parent,
            None => break,
        }
    }
    chain.reverse();
    chain
}

fn cmp_tree_order(doc: &BaseDocument, a: usize, b: usize) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }
    let pa = ancestor_chain(doc, a);
    let pb = ancestor_chain(doc, b);
    let shared = pa.iter().zip(pb.iter()).take_while(|(x, y)| x == y).count();
    match (pa.get(shared), pb.get(shared)) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(&ca), Some(&cb)) => {
            let parent = pa.get(shared.saturating_sub(1)).copied();
            let pos = |child| {
                parent
                    .and_then(|pid| doc.get_node(pid))
                    .and_then(|p| p.index_of_child(child))
            };
            pos(ca).cmp(&pos(cb))
        }
    }
}
