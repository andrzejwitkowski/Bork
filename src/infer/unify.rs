use super::{InferCtxt, TypeError, VarData, VarKind};
use crate::ty::{InferVar, TyCtx, TyData, TyId};

impl InferCtxt {
    /// Makes `a` and `b` the same type, or fails leaving the context exactly as it was.
    pub fn unify(&mut self, tcx: &mut TyCtx, a: TyId, b: TyId) -> Result<(), TypeError> {
        let snap = self.snapshot();
        match self.unify_inner(tcx, a, b) {
            Ok(()) => {
                self.commit(snap);
                Ok(())
            }
            Err(err) => {
                self.rollback_to(snap);
                Err(err)
            }
        }
    }

    fn unify_inner(&mut self, tcx: &mut TyCtx, a: TyId, b: TyId) -> Result<(), TypeError> {
        let a = self.resolve_shallow(tcx, a);
        let b = self.resolve_shallow(tcx, b);
        if a == b {
            return Ok(());
        }
        let mismatch = TypeError::Mismatch { expected: a, found: b };
        match (tcx.data(a).clone(), tcx.data(b).clone()) {
            (TyData::Infer(x), TyData::Infer(y)) => self.union(tcx, x, y),
            (TyData::Infer(x), _) => self.bind(tcx, x, b),
            (_, TyData::Infer(y)) => self.bind(tcx, y, a),
            // An error already has a diagnostic; unifying with it must not cascade.
            (TyData::Error, _) | (_, TyData::Error) => Ok(()),
            (TyData::Array { elem: ea, len: la }, TyData::Array { elem: eb, len: lb }) => {
                if la != lb {
                    return Err(mismatch);
                }
                self.unify_inner(tcx, ea, eb)
            }
            (TyData::Func { params: pa, ret: ra, kind: ka }, TyData::Func { params: pb, ret: rb, kind: kb }) if ka == kb => {
                self.unify_sig(tcx, pa, ra, pb, rb)
            }
            // A closure fits a function type whose kind is at least as permissive as its own.
            (TyData::Closure { id, params: pa, ret: ra, .. }, TyData::Func { params: pb, ret: rb, kind })
            | (TyData::Func { params: pb, ret: rb, kind }, TyData::Closure { id, params: pa, ret: ra, .. }) => {
                let closure = if matches!(tcx.data(a), TyData::Closure { .. }) { a } else { b };
                if tcx.closure_kind(closure).is_some_and(|k| k > kind) {
                    return Err(mismatch);
                }
                if kind < crate::ty::ClosureKind::FnOnce {
                    self.closure_demands.push((id, kind));
                }
                self.unify_sig(tcx, pa, ra, pb, rb)
            }
            // The same closure seen through two variables; another closure is a different type.
            (TyData::Closure { id: ia, params: pa, ret: ra, captures: ca }, TyData::Closure { id: ib, params: pb, ret: rb, captures: cb }) if ia == ib => {
                for (x, y) in ca.into_iter().zip(cb) {
                    self.unify_inner(tcx, x, y)?;
                }
                self.unify_sig(tcx, pa, ra, pb, rb)
            }
            (TyData::Class(da, xa), TyData::Class(db, xb)) | (TyData::Enum(da, xa), TyData::Enum(db, xb)) => {
                if da != db || xa.len() != xb.len() {
                    return Err(mismatch);
                }
                for (x, y) in xa.into_iter().zip(xb) {
                    self.unify_inner(tcx, x, y)?;
                }
                Ok(())
            }
            (TyData::Ref(x, rx), TyData::Ref(y, ry)) if rx == ry => self.unify_inner(tcx, x, y),
            (TyData::ArenaRef(x), TyData::ArenaRef(y)) => self.unify_inner(tcx, x, y),
            // Never `ArenaRef` against `Ref`: the conversions are contextual (RFC 0008 section 3.3), not unification.
            (TyData::AdapRef(x), TyData::AdapRef(y)) => self.unify_inner(tcx, x, y),
            _ => Err(mismatch),
        }
    }

    fn unify_sig(&mut self, tcx: &mut TyCtx, pa: Vec<TyId>, ra: TyId, pb: Vec<TyId>, rb: TyId) -> Result<(), TypeError> {
        if pa.len() != pb.len() {
            return Err(TypeError::Arity { expected: pa.len(), found: pb.len() });
        }
        for (x, y) in pa.into_iter().zip(pb) {
            self.unify_inner(tcx, x, y)?;
        }
        self.unify_inner(tcx, ra, rb)
    }

    /// Joins two unbound variables into one class.
    fn union(&mut self, tcx: &mut TyCtx, x: InferVar, y: InferVar) -> Result<(), TypeError> {
        let (rx, ry) = (self.root(x.0), self.root(y.0));
        if rx == ry {
            return Ok(());
        }
        let (dx, dy) = (self.vars[rx as usize].clone(), self.vars[ry as usize].clone());
        let kind = match (dx.kind, dy.kind) {
            (VarKind::General, k) | (k, VarKind::General) => k,
            (a, b) if a == b => a,
            (_, kind) => return Err(TypeError::Kind { kind, ty: tcx.infer(InferVar(rx)) }),
        };
        let (winner, loser) = if dx.rank >= dy.rank { (rx, ry) } else { (ry, rx) };
        let rank = if dx.rank == dy.rank { dx.rank + 1 } else { dx.rank.max(dy.rank) };
        self.set(loser, VarData { parent: winner, ..self.vars[loser as usize].clone() });
        self.set(winner, VarData { parent: winner, rank, value: None, kind });
        Ok(())
    }

    /// Binds an unbound variable to a non-variable type.
    fn bind(&mut self, tcx: &mut TyCtx, var: InferVar, ty: TyId) -> Result<(), TypeError> {
        let root = self.root(var.0);
        let kind = self.vars[root as usize].kind;
        if !kind.admits(tcx, ty) && !tcx.is_error(ty) {
            return Err(TypeError::Kind { kind, ty });
        }
        if self.occurs(tcx, root, ty) {
            return Err(TypeError::Occurs { var: InferVar(root), ty });
        }
        let data = self.vars[root as usize].clone();
        self.set(root, VarData { value: Some(ty), ..data });
        Ok(())
    }

    /// Whether the class `root` appears anywhere inside `ty`, looking through bound variables.
    fn occurs(&self, tcx: &mut TyCtx, root: u32, ty: TyId) -> bool {
        let ty = self.resolve_shallow(tcx, ty);
        match tcx.data(ty).clone() {
            TyData::Infer(var) => self.root(var.0) == root,
            data => data.children().into_iter().any(|child| self.occurs(tcx, root, child)),
        }
    }
}
