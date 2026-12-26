//! Region frame and move-capture resolution.

use super::env::{bind_with, BindingOrigin, restore_shadows, Analyzer, Shadow, Ty};
use super::free_vars::free_vars_in_block;
use super::policy::{move_source, report_move_source_err};
use super::report::{ArenaNode, BindingInfo, Ownership};
use crate::ast::{BindingKind, Block};
use crate::span::{Span, SpannedName};

/// LSP/dump label for `&T` parameters (borrow active for the callee body; owner is at the call site).
pub(super) const REF_PARAM_BORROW_FROM: &str = "call site";

pub(super) struct RegionParam {
    pub(super) name: String,
    pub(super) ty: Ty,
    pub(super) kind: BindingKind,
    pub(super) span: Option<Span>,
    pub(super) borrow_from: &'static str,
}

pub(super) struct RegionFrame {
    pub(super) shadows: Vec<Shadow>,
    moved_parents: Vec<String>,
    pub(super) node: ArenaNode,
}

impl RegionFrame {
    pub(super) fn new(id: usize, label: String, compacted: usize) -> Self {
        Self {
            shadows: Vec::new(),
            moved_parents: Vec::new(),
            node: ArenaNode {
                id,
                label,
                compacted_braces: compacted,
                codegen_push: false,
                bindings: Vec::new(),
                observations: Vec::new(),
                children: Vec::new(),
                closure: None,
            },
        }
    }

    pub(super) fn bind_param(&mut self, az: &mut Analyzer<'_>, param: &RegionParam) {
        let label = self.node.label.clone();
        let id = self.node.id;
        let origin = match &param.ty {
            Ty::Known(ty) if ty.is_reference() => BindingOrigin::View,
            _ => BindingOrigin::Declared,
        };
        let binding_index = self.node.bindings.len();
        self.shadows.push(bind_with(
            az,
            &param.name,
            id,
            &label,
            param.ty.clone(),
            param.kind,
            origin,
            Some(binding_index),
        ));
        let ownership = match &param.ty {
            Ty::Known(ty) if ty.is_reference() => Ownership::Borrow {
                from: param.borrow_from.into(),
            },
            _ => Ownership::Local,
        };
        self.node.bindings.push(BindingInfo {
            name: param.name.clone(),
            ownership,
            ty: param.ty.as_option(),
            span: param.span,
        });
    }

    pub(super) fn bind_capture(&mut self, az: &mut Analyzer<'_>, cap: &SpannedName) {
        let binding = match move_source(az, &cap.name) {
            Ok(b) => b,
            Err(e) => {
                report_move_source_err(az, &cap.name, e, Some(cap.span));
                return;
            }
        };
        self.moved_parents.push(cap.name.clone());
        let label = self.node.label.clone();
        let id = self.node.id;
        let binding_index = self.node.bindings.len();
        self.shadows.push(bind_with(
            az,
            &cap.name,
            id,
            &label,
            binding.ty.clone(),
            binding.kind,
            BindingOrigin::Captured,
            Some(binding_index),
        ));
        self.node.bindings.push(BindingInfo {
            name: cap.name.clone(),
            ownership: Ownership::Moved {
                from: binding.arena_label,
            },
            ty: binding.ty.as_option(),
            span: Some(cap.span),
        });
    }

    pub(super) fn finish(self, az: &mut Analyzer<'_>) -> ArenaNode {
        restore_shadows(az, self.shadows);
        for cap in self.moved_parents {
            if let Some(b) = az.env.get_mut(&cap) {
                b.moved = true;
            }
        }
        self.node
    }
}

pub(super) fn resolve_move_captures(
    az: &Analyzer<'_>,
    body: &Block,
    explicit_captures: Option<&[SpannedName]>,
    param_names: &[String],
) -> Vec<SpannedName> {
    match explicit_captures {
        // A field in the list is reported by typeck.
        Some(caps) => caps.iter().filter(|n| !az.is_bare_field(n.id)).cloned().collect(),
        // A bare field reads through `this`, so it captures `this` (once).
        None => {
            let mut seen = std::collections::HashSet::new();
            free_vars_in_block(body)
                .into_iter()
                .map(|n| {
                    if az.is_bare_field(n.id) {
                        SpannedName { name: "this".into(), ..n }
                    } else {
                        n
                    }
                })
                .filter(|n| seen.insert(n.name.clone()))
                .filter(|n| !param_names.contains(&n.name))
                .filter(|n| {
                    az.env
                        .get(&n.name)
                        .is_some_and(|b| !b.moved && !b.ty.is_copy())
                })
                .collect()
        }
    }
}
