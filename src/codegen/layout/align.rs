//! `align`: loops of the generated program start at a multiple of 64 bytes, through `llvm.loop.align` metadata on their latches.
//! A global `-align-loops` would leak into later builds of the same process, and aligning functions only locks in one placement of
//! their loops, often a slow one (`docs/mir/data/517/m0`). LLVM leaves loops it considers cold, or not worth the padding, unaligned.

use std::collections::{HashMap, HashSet};

use inkwell::basic_block::BasicBlock;
use inkwell::context::AsContextRef;
use inkwell::llvm_sys::core::{
    LLVMGetMDNodeNumOperands, LLVMGetMDNodeOperands, LLVMGetMetadata, LLVMGetNumSuccessors, LLVMGetSuccessor, LLVMMDNodeInContext2,
    LLVMMetadataAsValue, LLVMSetMetadata, LLVMValueAsMetadata,
};
use inkwell::llvm_sys::debuginfo::{LLVMMetadataReplaceAllUsesWith, LLVMTemporaryMDNode};
use inkwell::llvm_sys::prelude::{LLVMBasicBlockRef, LLVMContextRef, LLVMMetadataRef, LLVMValueRef};
use inkwell::module::Module;
use inkwell::values::{AsValueRef, FunctionValue};

const LOOP_ALIGN: u64 = 64;

pub(super) struct Align;

impl super::Layer for Align {
    fn name(&self) -> &'static str {
        "align"
    }

    fn unavailable(&self, build: &super::Conditions) -> Option<String> {
        if build.debug {
            return Some("not available with -g".into());
        }
        // Measured on Zen 5 only; other architectures have other fetch blocks.
        (build.arch != "x86_64").then(|| format!("not supported on {}", build.arch))
    }

    fn on_optimized_module(&self, module: &Module<'_>) -> Result<(), String> {
        let context = module.get_context();
        let kind = context.get_kind_id("llvm.loop");
        let align = context.metadata_node(&[context.metadata_string("llvm.loop.align").into(), context.i32_type().const_int(LOOP_ALIGN, false).into()]);
        for function in module.get_functions() {
            // All latches of a loop need the same id, otherwise LLVM ignores it.
            let mut ids: HashMap<LLVMBasicBlockRef, LLVMValueRef> = HashMap::new();
            for (latch, header) in back_edges(function) {
                // SAFETY: `latch` is a terminator and `align` a metadata node, both of this module's live context.
                unsafe {
                    let id = *ids.entry(header).or_insert_with(|| loop_id(context.as_ctx_ref(), LLVMGetMetadata(latch, kind), LLVMValueAsMetadata(align.as_value_ref())));
                    LLVMSetMetadata(latch, kind, id);
                }
            }
        }
        Ok(())
    }
}

/// A new loop id with the properties of `old` (null: none) and `property`. A loop id is a node whose first operand is itself.
///
/// # Safety
/// `old` is null or a loop id of `context`; `property` is metadata of `context`.
unsafe fn loop_id(context: LLVMContextRef, old: LLVMValueRef, property: LLVMMetadataRef) -> LLVMValueRef {
    let this = LLVMTemporaryMDNode(context, std::ptr::null_mut(), 0);
    let mut operands = vec![this];
    if !old.is_null() {
        let mut values = vec![std::ptr::null_mut(); LLVMGetMDNodeNumOperands(old) as usize];
        LLVMGetMDNodeOperands(old, values.as_mut_ptr());
        operands.extend(values.into_iter().skip(1).map(|value| LLVMValueAsMetadata(value)));
    }
    operands.push(property);
    let id = LLVMMDNodeInContext2(context, operands.as_mut_ptr(), operands.len());
    // Pointing the node at itself also makes it distinct, so equal loops do not share an id. Frees `this`.
    LLVMMetadataReplaceAllUsesWith(this, id);
    LLVMMetadataAsValue(context, id)
}

/// The terminator and the target of every back edge: an edge to a block that the depth-first search has entered and not left.
fn back_edges(function: FunctionValue<'_>) -> Vec<(LLVMValueRef, LLVMBasicBlockRef)> {
    let mut edges = Vec::new();
    let Some(entry) = function.get_first_basic_block() else { return edges };
    let successors = |block: LLVMBasicBlockRef| -> (LLVMValueRef, Vec<LLVMBasicBlockRef>) {
        // SAFETY: `block` belongs to `function`, and every block of a verified module has a terminator.
        unsafe {
            let terminator = inkwell::llvm_sys::core::LLVMGetBasicBlockTerminator(block);
            (terminator, (0..LLVMGetNumSuccessors(terminator)).map(|i| LLVMGetSuccessor(terminator, i)).collect())
        }
    };
    let (mut entered, mut open) = (HashSet::new(), HashSet::new());
    let mut stack = vec![(BasicBlock::as_mut_ptr(&entry), 0)];
    while let Some((block, next)) = stack.pop() {
        if next == 0 {
            entered.insert(block);
            open.insert(block);
        }
        let (terminator, targets) = successors(block);
        let Some(&target) = targets.get(next) else {
            open.remove(&block);
            continue;
        };
        stack.push((block, next + 1));
        if open.contains(&target) {
            edges.push((terminator, target));
        } else if !entered.contains(&target) {
            stack.push((target, 0));
        }
    }
    edges
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codegen::layout::Layer;
    use inkwell::context::Context;
    use inkwell::memory_buffer::MemoryBuffer;

    /// Two latches of one loop, a loop with properties of its own, and a branch to an earlier block that is no loop.
    const IR: &str = "define void @f(i1 %a, i1 %b) {
entry:
  br i1 %a, label %later, label %head
early:
  ret void
head:
  br i1 %a, label %left, label %right
left:
  br label %head
right:
  br i1 %b, label %head, label %own
own:
  br i1 %b, label %own, label %later, !llvm.loop !0
later:
  br label %early
}
!0 = distinct !{!0, !1}
!1 = !{!\"llvm.loop.unroll.disable\"}
";

    #[test]
    fn tags_every_latch_and_keeps_other_properties() {
        let context = Context::create();
        let module = context.create_module_from_ir(MemoryBuffer::create_from_memory_range_copy(format!("{IR}\0").as_bytes(), "ir")).unwrap();
        Align.on_optimized_module(&module).unwrap();
        module.verify().unwrap();
        let text = module.print_to_string().to_string();
        let ids: Vec<&str> = text.lines().filter_map(|line| line.split_once("!llvm.loop ").map(|(_, id)| id)).collect();
        assert_eq!(ids.len(), 3, "{text}");
        assert_eq!(ids[0], ids[1], "latches of one loop: {text}");
        assert_ne!(ids[1], ids[2], "{text}");
        let node = |id: &str| text.lines().find(|line| line.starts_with(&format!("{id} = "))).unwrap().to_string();
        assert!(node(ids[2]).starts_with(&format!("{0} = distinct !{{{0}, ", ids[2])), "{text}");
        assert_eq!(node(ids[2]).matches(", ").count(), 2, "the old property and the new one: {text}");
        assert!(text.contains("llvm.loop.unroll.disable") && text.contains("!\"llvm.loop.align\", i32 64"), "{text}");
    }
}
