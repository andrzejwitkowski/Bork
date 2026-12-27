//! What the planner knows about particular objects. The maps are private to this module and every write goes through
//! [`Objects::hold`] or [`Objects::identify`] (or [`Objects::taint_any`], a fact with no owner), so a rule about which
//! nodes may own a fact has one place to live.

use std::collections::{HashMap, HashSet};

use super::{Origins, Sink, OUTSIDE};
use crate::hir::NodeId;
use crate::mir::body::RegionId;

/// One thing `owner` holds.
pub(super) enum Held<'a> {
    /// A counted edge from `owner` to a `Ref` target.
    Edge(NodeId),
    /// An object nested in `owner`, not tied to a field.
    Object(NodeId),
    /// Objects stored in one field of `owner`.
    ObjectsAt(u32, &'a Origins),
    /// `Ref` targets stored in one field of `owner`.
    Refs(u32, &'a Origins),
    /// `Ref` targets the closures stored in one field of `owner` captured.
    Caps(u32, &'a Origins),
    /// One field of `owner` may hold a value of unresolved provenance.
    Unresolved(u32),
}

/// One fact about the identity of an allocation.
pub(super) enum Identity<'a> {
    /// Allocated (or received as a call's instance) by `body` in `region`.
    Scope(usize, RegionId),
    /// The caller arena a site of `body` targets; sites that disagree give `None`.
    Placed(usize, Option<Sink>),
    Class(&'a str),
    EnumSlot,
    /// The instance of `original` that the call at `site` creates, `depth` calls away from `root`.
    Clone { site: (usize, usize), original: NodeId, root: NodeId, depth: u8 },
}

#[derive(Default)]
pub(super) struct Objects {
    edges: HashSet<(NodeId, NodeId)>,
    nested: HashSet<(NodeId, NodeId)>,
    nested_at: HashMap<(NodeId, u32), Origins>,
    field: HashMap<(NodeId, u32), Origins>,
    fcaps: HashMap<(NodeId, u32), Origins>,
    bad: HashSet<(NodeId, u32)>,
    bad_all: HashSet<u32>,
    scopes: HashMap<NodeId, HashSet<(usize, RegionId)>>,
    class_of: HashMap<NodeId, String>,
    placed: HashMap<(usize, NodeId), Option<Sink>>,
    enum_slots: HashSet<NodeId>,
    clones: HashMap<NodeId, (NodeId, u8)>,
    clone_at: HashMap<((usize, usize), NodeId), NodeId>,
}

impl Objects {
    /// Only an object somebody can name owns a fact: `State::hold` says what a write through `OUTSIDE` means.
    pub(super) fn hold(&mut self, owner: NodeId, held: Held<'_>) {
        debug_assert!(owner != OUTSIDE);
        match held {
            Held::Edge(t) => _ = self.edges.insert((owner, t)),
            Held::Object(inner) => _ = self.nested.insert((owner, inner)),
            Held::ObjectsAt(i, t) => self.nested_at.entry((owner, i)).or_default().extend(t.iter().copied()),
            Held::Refs(i, t) => self.field.entry((owner, i)).or_default().extend(t.iter().copied()),
            Held::Caps(i, t) => self.fcaps.entry((owner, i)).or_default().extend(t.iter().copied()),
            Held::Unresolved(i) => _ = self.bad.insert((owner, i)),
        }
    }

    /// Field `i` of an owner nobody can name may hold a value of unresolved provenance.
    pub(super) fn taint_any(&mut self, i: u32) {
        self.bad_all.insert(i);
    }

    pub(super) fn identify(&mut self, node: NodeId, fact: Identity<'_>) {
        debug_assert!(node != OUTSIDE, "OUTSIDE is no allocation");
        match fact {
            Identity::Scope(body, region) => _ = self.scopes.entry(node).or_default().insert((body, region)),
            Identity::Placed(body, sink) => {
                let seen = self.placed.entry((body, node)).or_insert(sink);
                if *seen != sink {
                    *seen = None;
                }
            }
            Identity::Class(name) => _ = self.class_of.entry(node).or_insert_with(|| name.to_owned()),
            Identity::EnumSlot => _ = self.enum_slots.insert(node),
            Identity::Clone { site, original, root, depth } => {
                self.clones.insert(node, (root, depth));
                self.clone_at.insert((site, original), node);
            }
        }
    }

    pub(super) fn edges(&self) -> &HashSet<(NodeId, NodeId)> {
        &self.edges
    }
    pub(super) fn nested(&self) -> &HashSet<(NodeId, NodeId)> {
        &self.nested
    }
    pub(super) fn nested_at(&self) -> &HashMap<(NodeId, u32), Origins> {
        &self.nested_at
    }
    pub(super) fn field(&self) -> &HashMap<(NodeId, u32), Origins> {
        &self.field
    }
    pub(super) fn fcaps(&self) -> &HashMap<(NodeId, u32), Origins> {
        &self.fcaps
    }
    pub(super) fn bad(&self) -> &HashSet<(NodeId, u32)> {
        &self.bad
    }
    pub(super) fn bad_all(&self) -> &HashSet<u32> {
        &self.bad_all
    }
    pub(super) fn scopes(&self) -> &HashMap<NodeId, HashSet<(usize, RegionId)>> {
        &self.scopes
    }
    pub(super) fn class_of(&self) -> &HashMap<NodeId, String> {
        &self.class_of
    }
    pub(super) fn placed(&self) -> &HashMap<(usize, NodeId), Option<Sink>> {
        &self.placed
    }
    pub(super) fn enum_slots(&self) -> &HashSet<NodeId> {
        &self.enum_slots
    }
    pub(super) fn clones(&self) -> &HashMap<NodeId, (NodeId, u8)> {
        &self.clones
    }
    pub(super) fn clone_at(&self, site: (usize, usize), original: NodeId) -> Option<NodeId> {
        self.clone_at.get(&(site, original)).copied()
    }

    /// Entries that only grow, for the fixed point (a placement lowered to `None` changes no length, so it counts too).
    pub(super) fn size(&self) -> usize {
        let sets = |m: &HashMap<(NodeId, u32), Origins>| m.values().map(HashSet::len).sum::<usize>();
        sets(&self.fcaps)
            + sets(&self.field)
            + sets(&self.nested_at)
            + self.edges.len()
            + self.nested.len()
            + self.scopes.values().map(HashSet::len).sum::<usize>()
            + self.class_of.len()
            + self.placed.len()
            + self.clones.len()
            + self.clone_at.len()
            + self.enum_slots.len()
            + self.bad.len()
            + self.bad_all.len()
            + self.placed.values().filter(|p| p.is_none()).count()
    }
}
