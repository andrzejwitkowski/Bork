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
struct Work {
    /// Bodies the lease pass analysed, and statements it stepped over.
    bodies: usize,
    stmts: usize,
    /// Members of recursive components taken up in Phases B and C, and components analysed again without their premise.
    members: usize,
    reruns: usize,
    /// Operations on the map of contracts, and entries of it they looked at.
    contract_ops: usize,
    contract_entries: usize,
    /// Flows compared, pairs of types looked into and types looked into for them, and types looked into by the whole lease pass.
    flows: usize,
    type_pairs: usize,
    flow_types: usize,
    types: usize,
    /// Operands looked at because they may take over a lease (#541).
    takes: usize,
}

#[cfg(test)]
thread_local! {
    static WORK: std::cell::Cell<Work> = const { std::cell::Cell::new(Work { bodies: 0, stmts: 0, members: 0, reruns: 0, contract_ops: 0, contract_entries: 0, flows: 0, type_pairs: 0, flow_types: 0, types: 0, takes: 0 }) };
}

pub mod body;
pub mod borrows;
pub mod build;
pub mod capability;
pub mod emit;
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
mod tests;
