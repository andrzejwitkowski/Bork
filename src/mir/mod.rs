//! Mono MIR (RFC 0006). Steps so far: [`layout`] (M1) and the data types, printer and verifier (M2a).
//! Consumed by the default backend (`codegen/llvm/lower.rs`) and the plan analyses.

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
