//! Mono MIR (RFC 0006). Steps so far: [`layout`] (M1) and the data types, printer and verifier (M2a).
//! Consumed by the default backend (`codegen/llvm/lower.rs`) and the plan analyses.

/// Counts work for the tests that bound it (#530): work, not time, so a needless scan is found on any machine. In the compiler it is nothing.
macro_rules! count {
    ($what:ident, $n:expr) => {
        #[cfg(test)]
        {
            let mut work = crate::mir::WORK.get();
            work.$what += $n;
            crate::mir::WORK.set(work);
        }
    };
}

#[cfg(test)]
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Work {
    /// Bodies the lease pass analysed, and statements it stepped over.
    pub bodies: usize,
    pub stmts: usize,
    /// Members of recursive components taken up in Phases B and C, and components analysed again without their premise.
    pub members: usize,
    pub reruns: usize,
    /// Operations on the map of contracts, and entries of it they looked at.
    pub contract_ops: usize,
    pub contract_entries: usize,
    /// Flows compared, pairs of types looked into and types looked into for them, and types looked into by the whole lease pass.
    pub flows: usize,
    pub type_pairs: usize,
    pub flow_types: usize,
    pub types: usize,
    /// Operands looked at because they may take over a lease (#541).
    pub takes: usize,
    /// Projections typed because an `FnOnce` may be taken out of them, the steps of these, and the edges into the arms of a `Match` (#555).
    pub fnonce_projections: usize,
    pub fnonce_proj_steps: usize,
    pub match_edges: usize,
    /// Single-pass `read_only_captures` classifier (#558): bodies, `cap_of` index init (`body.locals.len()`),
    /// statements/terminators, operands inspected, and capture slots classified.
    pub capture_ro_bodies: usize,
    pub capture_ro_index_init: usize,
    pub capture_ro_stmts: usize,
    pub capture_ro_ops: usize,
    pub capture_ro_captures: usize,
    /// `Summaries::of` closure metadata collection (#558).
    pub summaries_bodies: usize,
    pub summaries_env_modes: usize,
    /// `verify.rs` closure invariant checking (#558).
    pub verify_closures: usize,
    pub verify_closure_captures: usize,
    /// Block iterations inside `lease::fixpoint` (#558 control gate).
    pub lease_iters: usize,
    /// The planner (#565): rounds of its fixed point, facts exported in them, and nodes the walks over captures visited.
    pub plan_rounds: usize,
    pub plan_facts: usize,
    pub plan_walked: usize,
    /// R3 addressed-capture analysis (#533): edge steps, growths (incl. pv pairs), joins, C3/C4 checks, and max `Lex` targets.
    pub addr_edges: usize,
    pub addr_grow: usize,
    pub addr_joins: usize,
    pub addr_checks: usize,
    pub addr_lex_max: usize,
    /// The holder placement (#630): events, aliases, edges, classes typed and decisions of its pass, and openings recorded.
    pub plan_together: usize,
    pub plan_openings: usize,
}

#[cfg(test)]
thread_local! {
    static WORK: std::cell::Cell<Work> = const {
        std::cell::Cell::new(Work {
            bodies: 0, stmts: 0, members: 0, reruns: 0,
            contract_ops: 0, contract_entries: 0,
            flows: 0, type_pairs: 0, flow_types: 0, types: 0, takes: 0,
            fnonce_projections: 0, fnonce_proj_steps: 0, match_edges: 0,
            capture_ro_bodies: 0, capture_ro_index_init: 0, capture_ro_stmts: 0, capture_ro_ops: 0, capture_ro_captures: 0,
            summaries_bodies: 0, summaries_env_modes: 0,
            verify_closures: 0, verify_closure_captures: 0,
            lease_iters: 0,
            plan_rounds: 0, plan_facts: 0, plan_walked: 0,
            addr_edges: 0, addr_grow: 0, addr_joins: 0, addr_checks: 0, addr_lex_max: 0,
            plan_together: 0, plan_openings: 0,
        })
    };
}

#[cfg(test)]
pub(crate) fn reset_work() {
    WORK.set(Work::default());
}

#[cfg(test)]
pub(crate) fn work() -> Work {
    WORK.get()
}

pub mod body;
pub mod borrows;
pub mod build;
pub mod capability;
pub mod emit;
pub mod event;
pub mod escape;
pub mod layout;
mod lease;
pub mod plan;
pub mod ref_expiry;
pub mod rehome;
pub mod print;
pub mod safepoint;
pub mod verify;

pub use body::*;
pub use capability::Capability;
pub use lease::Summaries;

#[cfg(test)]
mod safepoint_diag_tests;
#[cfg(test)]
mod tests;
