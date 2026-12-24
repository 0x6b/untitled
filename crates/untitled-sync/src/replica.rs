//! Revision transfer uses UUIDs, never another database's row numbers or tab state.
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fmt::{Debug, Formatter},
    io::{Error, Result},
    slice::from_mut,
};

use serde::{Deserialize, Serialize};
use untitled_history::{
    HistoryDirection::{Redo, Undo},
    Revision,
};
use uuid::{Uuid, Variant};

type Graph = BTreeMap<i64, Revision>;

fn invalid_graph() -> Error {
    Error::other("Invalid SQLite revision path")
}

#[derive(Serialize, Deserialize)]
struct Node {
    uuid: Uuid,
    parent: Option<Uuid>,
    timestamps: (i64, i64),
    delta: Revision,
}

#[derive(Serialize, Deserialize)]
pub struct History {
    current: Option<Uuid>,
    tip: Option<Uuid>,
    undo_len: usize,
    // A shared revision implies its immutable ancestry, never its siblings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    shared: Vec<Uuid>,
    // Parents precede their children, including on abandoned branches.
    nodes: Vec<Node>,
}

impl Debug for History {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("History")
            .field("nodes", &self.nodes.len())
            .finish_non_exhaustive()
    }
}

pub struct Joined {
    pub graph: Graph,
    pub previous_last: i64,
    pub last: i64,
    pub head: i64,
    pub ancestors: VecDeque<Revision>,
    pub redo: VecDeque<Revision>,
    pub undo_len: usize,
}

// Check every edge, not just the path to the advertised head. A depth-first
// walk needs one working text and no recursion even for long histories.
fn validate(
    graph: &mut Graph,
    current: i64,
    expected: &str,
    head: i64,
    submitted: Option<&str>,
) -> Result<()> {
    let mut children = HashMap::<_, Vec<_>>::new();
    for r in graph.values() {
        children.entry(r.ids.1).or_default().push((r.ids.0, Redo));
    }
    let mut text = String::new();
    let mut matched = current == 0 && expected.is_empty();
    let mut verified = submitted.is_none() || (head == 0 && submitted == Some(""));
    let mut stack = children.remove(&0).unwrap_or_default();
    while let Some((id, direction)) = stack.pop() {
        let r = graph.get_mut(&id).ok_or_else(invalid_graph)?;
        text = Revision::replay(from_mut(r), text, direction).ok_or_else(invalid_graph)?;
        if direction == Redo {
            if id == current {
                matched = text == expected;
            }
            if id == head
                && let Some(submitted) = submitted
            {
                verified = text == submitted;
            }
            stack.push((id, Undo));
            stack.extend(children.remove(&id).unwrap_or_default());
        }
    }
    if !matched || !verified || !children.is_empty() {
        return Err(invalid_graph());
    }
    Ok(())
}

impl History {
    pub fn from_graph(graph: Graph, current: i64, tip: i64, undo_len: usize) -> Result<Self> {
        let mut ids = HashMap::from([(0, None)]);
        let mut nodes = Vec::with_capacity(graph.len());
        for delta in graph.into_values() {
            let parent = *ids.get(&delta.ids.1).ok_or_else(invalid_graph)?;
            ids.insert(delta.ids.0, Some(delta.uuid));
            nodes.push(Node {
                uuid: delta.uuid,
                parent,
                timestamps: delta.timestamps,
                delta,
            });
        }
        let current = *ids.get(&current).ok_or_else(invalid_graph)?;
        let tip = *ids.get(&tip).ok_or_else(invalid_graph)?;
        Ok(Self { current, tip, undo_len, shared: Vec::new(), nodes })
    }

    pub fn node_ids(&self) -> impl DoubleEndedIterator<Item = Uuid> + ExactSizeIterator + '_ {
        self.nodes.iter().map(|n| n.uuid)
    }

    pub fn ids(&self) -> impl Iterator<Item = Uuid> + '_ {
        self.shared.iter().copied().chain(self.node_ids())
    }

    pub fn heads(&self) -> Vec<Uuid> {
        let parents: HashSet<_> = self.nodes.iter().filter_map(|n| n.parent).collect();
        self.ids().filter(|id| !parents.contains(id)).collect()
    }

    pub fn omit(&mut self, known: Vec<Uuid>) {
        if known.is_empty() {
            return;
        }
        let mut known: HashSet<_> = known.into_iter().collect();
        let mut ancestors = HashSet::new();
        for n in self.nodes.iter().rev() {
            if known.contains(&n.uuid) {
                if !ancestors.contains(&n.uuid) {
                    self.shared.push(n.uuid);
                }
                if let Some(parent) = n.parent {
                    known.insert(parent);
                    ancestors.insert(parent);
                }
            }
        }
        self.nodes.retain(|n| !known.contains(&n.uuid));
    }

    /// Resolve incoming UUIDs against a trusted local graph and validate all
    /// added branches before the editor can apply any of them.
    pub fn join(
        self,
        mut graph: Graph,
        current: i64,
        expected: &str,
        submitted: Option<&str>,
    ) -> Result<Joined> {
        let last = graph.last_key_value().map_or(0, |(&id, _)| id);
        let local = graph.values().map(|r| (r.uuid, r.ids.0)).collect::<HashMap<_, _>>();
        let mut incoming = HashMap::from([(None, 0)]);
        for uuid in self.shared {
            let mut id = *local.get(&uuid).ok_or_else(invalid_graph)?;
            while id != 0 {
                let r = &graph[&id];
                if incoming.insert(Some(r.uuid), id).is_some() {
                    break;
                }
                id = r.ids.1;
            }
        }
        let mut next = last;
        for Node { uuid, parent, timestamps, mut delta } in self.nodes {
            if uuid.get_version_num() != 7
                || uuid.get_variant() != Variant::RFC4122
                || delta.ordered(Redo).next().is_none()
                || delta.is_legacy()
            {
                return Err(invalid_graph());
            }
            let parent = *incoming.get(&parent).ok_or_else(invalid_graph)?;
            let id = if let Some(&id) = local.get(&uuid) {
                let r = &graph[&id];
                // Cursor placement can change when leaving Insert mode. Neither
                // the parent nor the actual edits may change for a shared UUID.
                if r.ids.1 != parent || !r.ordered(Redo).eq(delta.ordered(Redo)) {
                    return Err(invalid_graph());
                }
                id
            } else {
                next = next.checked_add(1).ok_or_else(invalid_graph)?;
                delta.ids = (next, parent);
                delta.uuid = uuid;
                delta.timestamps = timestamps;
                graph.insert(next, delta);
                next
            };
            if incoming.insert(Some(uuid), id).is_some() {
                return Err(invalid_graph());
            }
        }
        let head = *incoming.get(&self.current).ok_or_else(invalid_graph)?;
        let tip = *incoming.get(&self.tip).ok_or_else(invalid_graph)?;
        if last != next || submitted.is_some() {
            validate(&mut graph, current, expected, head, submitted)?;
        }
        let ancestors = path_to(&graph, head, 0)?;
        if self.undo_len > ancestors.len() {
            return Err(invalid_graph());
        }
        let redo = path_to(&graph, tip, head)?;
        Ok(Joined {
            graph,
            previous_last: last,
            last: next,
            head,
            ancestors,
            redo,
            undo_len: self.undo_len,
        })
    }
}

pub fn path_to(graph: &Graph, mut from: i64, to: i64) -> Result<VecDeque<Revision>> {
    let mut path = VecDeque::new();
    while from != to {
        let revision = graph.get(&from).ok_or_else(invalid_graph)?;
        path.push_back(revision.clone());
        from = revision.ids.1;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_parent_resolves_by_uuid_not_remote_row_number() -> Result<()> {
        let mut parent =
            Revision::new((1, 0), Uuid::now_v7(), 0, Default::default(), Default::default());
        parent.record(0, "", "a");
        let mut child =
            Revision::new((2, 1), Uuid::now_v7(), 1, Default::default(), Default::default());
        child.record(1, "", "b");
        let mut history =
            History::from_graph(Graph::from([(1, parent.clone()), (2, child)]), 2, 2, 2)?;
        history.omit(vec![parent.uuid]);
        assert_eq!(history.node_ids().len(), 1);
        parent.ids.0 = 17;
        let joined = history.join(Graph::from([(17, parent)]), 17, "a", Some("ab"))?;
        assert_eq!(joined.graph[&joined.head].ids, (18, 17));
        Ok(())
    }
}
