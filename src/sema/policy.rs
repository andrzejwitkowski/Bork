//! Cross-arena use classification and move / transfer policy.

use super::env::{Analyzer, BindingOrigin, EnvBinding};
use super::report::Ownership;
use crate::ast::BindingKind;
use crate::span::Span;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum UseOutcome {
    Observe(Ownership),
    Error { message: String },
}

pub(super) fn classify_use(
    binding: &EnvBinding,
    current_arena: usize,
    current_label: &str,
    name: &str,
) -> UseOutcome {
    if binding.moved {
        return UseOutcome::Error {
            message: format!(
                "use of `{name}` after move from {}",
                binding.arena_label
            ),
        };
    }
    if binding.arena_id == current_arena {
        return UseOutcome::Observe(Ownership::Local);
    }
    let is_copy = binding.ty.is_copy();
    if is_copy {
        return UseOutcome::Observe(Ownership::Copy);
    }
    if matches!(binding.kind, BindingKind::Val) || binding.ty.is_handle_clone() {
        return UseOutcome::Observe(Ownership::Shared {
            from: binding.arena_label.clone(),
        });
    }
    UseOutcome::Error {
        message: format!("`{name}` is not Copy; move it into `{current_label}` with `move`"),
    }
}

#[derive(Clone)]
pub(super) enum TransferSink {
    ArenaRef,
    Binding {
        dest: BindingKind,
        arena_id: usize,
        arena_label: String,
    },
    CallArg { formal: BindingKind },
}

pub(super) fn bare_ident_move_message(
    binding: &EnvBinding,
    name: &str,
    sink: &TransferSink,
) -> Option<String> {
    if binding.ty.is_copy()
        || binding.ty.is_handle_clone()
        || binding.moved
        || matches!(sink, TransferSink::ArenaRef)
    {
        return None;
    }
    // Moving a borrow into a call or a `var` is typeck's rule (one site, RFC 0003 section 6).
    if matches!(binding.origin, BindingOrigin::View) {
        return None;
    }
    if matches!(
        sink,
        TransferSink::Binding { arena_id, .. }
            if binding.origin == BindingOrigin::Captured && binding.arena_id == *arena_id
    ) {
        return None;
    }
    let counterpart_var = match sink {
        TransferSink::Binding { dest, .. } => matches!(dest, BindingKind::Var),
        TransferSink::CallArg { formal } => matches!(formal, BindingKind::Var),
        TransferSink::ArenaRef => false,
    };
    let src_var = matches!(binding.kind, BindingKind::Var);
    if !(src_var || counterpart_var) {
        return None;
    }
    Some(match sink {
        TransferSink::Binding {
            arena_id,
            arena_label,
            ..
        } if src_var && binding.arena_id != *arena_id => {
            format!("`{name}` is not Copy; move it into `{arena_label}` with `move`")
        }
        TransferSink::CallArg { .. } => format!("use `move {name}` to pass ownership"),
        _ => format!("use `move {name}` to transfer ownership"),
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum MoveSourceErr {
    Unknown,
    AlreadyMoved { from: String },
    Viewed,
    InLoop,
}

pub(super) fn move_source(az: &Analyzer<'_>, name: &str) -> Result<EnvBinding, MoveSourceErr> {
    let Some(binding) = az.env.get(name).cloned() else {
        return Err(MoveSourceErr::Unknown);
    };
    if binding.moved {
        return Err(MoveSourceErr::AlreadyMoved {
            from: binding.arena_label,
        });
    }
    if binding.viewed {
        return Err(MoveSourceErr::Viewed);
    }
    if binding.loop_depth < az.loop_depth {
        return Err(MoveSourceErr::InLoop);
    }
    Ok(binding)
}

pub(super) fn report_move_source_err(
    az: &mut Analyzer<'_>,
    name: &str,
    err: MoveSourceErr,
    span: Option<Span>,
) {
    match err {
        MoveSourceErr::Unknown => az.error(
            format!("cannot move unknown name `{name}`"),
            Some(name.into()),
            span,
        ),
        MoveSourceErr::Viewed => az.error(
            format!("cannot move `{name}`: a closure that borrows it could still call it"),
            Some(name.into()),
            span,
        ),
        MoveSourceErr::AlreadyMoved { from } => az.error(
            format!("cannot move `{name}`: already moved from {from}"),
            Some(name.into()),
            span,
        ),
        MoveSourceErr::InLoop => az.error_move_in_loop(name, span),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{BindingKind, Type};
    use super::super::env::{BindingOrigin, Ty};

    fn binding(arena_id: usize, ty: Ty, kind: BindingKind, moved: bool) -> EnvBinding {
        EnvBinding {
            arena_id,
            arena_label: "parent".into(),
            ty,
            kind,
            moved,
            viewed: false,
            origin: BindingOrigin::Declared,
            binding_index: None,
            loop_depth: 0,
        }
    }

    #[test]
    fn same_arena_is_observe_local() {
        let b = binding(1, Ty::Known(Type::from_ident("Int", false)), BindingKind::Val, false);
        assert_eq!(
            classify_use(&b, 1, "here", "x"),
            UseOutcome::Observe(Ownership::Local)
        );
    }

    #[test]
    fn moved_is_error() {
        let b = binding(
            0,
            Ty::Known(Type::from_ident("String", false)),
            BindingKind::Val,
            true,
        );
        assert!(matches!(
            classify_use(&b, 1, "here", "x"),
            UseOutcome::Error { .. }
        ));
    }

    #[test]
    fn copy_type_is_observe_copy() {
        let b = binding(0, Ty::Known(Type::from_ident("Int", false)), BindingKind::Val, false);
        assert_eq!(
            classify_use(&b, 1, "here", "n"),
            UseOutcome::Observe(Ownership::Copy)
        );
    }

    #[test]
    fn val_non_copy_is_shared() {
        let b = binding(
            0,
            Ty::Known(Type::Named {
                name: "String".into(),
                args: Vec::new(),
                nullable: false,
            }),
            BindingKind::Val,
            false,
        );
        assert!(matches!(
            classify_use(&b, 1, "here", "s"),
            UseOutcome::Observe(Ownership::Shared { .. })
        ));
    }

    #[test]
    fn var_non_copy_is_error() {
        let b = binding(
            0,
            Ty::Known(Type::Named {
                name: "String".into(),
                args: Vec::new(),
                nullable: false,
            }),
            BindingKind::Var,
            false,
        );
        assert!(matches!(
            classify_use(&b, 1, "Block", "s"),
            UseOutcome::Error { .. }
        ));
    }

    #[test]
    fn bare_var_into_val_binding_needs_move() {
        let b = binding(
            0,
            Ty::Known(Type::Named {
                name: "String".into(),
                args: Vec::new(),
                nullable: false,
            }),
            BindingKind::Var,
            false,
        );
        let msg = bare_ident_move_message(
            &b,
            "s",
            &TransferSink::Binding {
                dest: BindingKind::Val,
                arena_id: 0,
                arena_label: "fun main".into(),
            },
        );
        assert!(msg.unwrap().contains("move"));
    }

    #[test]
    fn captured_var_into_val_in_same_region_ok() {
        let b = EnvBinding {
            arena_id: 2,
            arena_label: "MoveBlock (move)".into(),
            ty: Ty::Known(Type::Named {
                name: "String".into(),
                args: Vec::new(),
                nullable: false,
            }),
            kind: BindingKind::Var,
            moved: false,
            viewed: false,
            origin: BindingOrigin::Captured,
            binding_index: None,
            loop_depth: 0,
        };
        assert!(bare_ident_move_message(
            &b,
            "x",
            &TransferSink::Binding {
                dest: BindingKind::Val,
                arena_id: 2,
                arena_label: "MoveBlock (move)".into(),
            },
        )
        .is_none());
    }

    #[test]
    fn bare_val_into_val_binding_ok() {
        let b = binding(
            0,
            Ty::Known(Type::Named {
                name: "String".into(),
                args: Vec::new(),
                nullable: false,
            }),
            BindingKind::Val,
            false,
        );
        assert!(bare_ident_move_message(
            &b,
            "s",
            &TransferSink::Binding {
                dest: BindingKind::Val,
                arena_id: 0,
                arena_label: "fun main".into(),
            },
        )
        .is_none());
    }
}
