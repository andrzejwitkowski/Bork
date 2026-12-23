//! `align`: loops of the generated program start at a multiple of 64 bytes, through `llvm.loop.align` metadata on their latches.
//! A global `-align-loops` would leak into later builds of the same process, and aligning functions only locks in one placement of
//! their loops, often a slow one (`docs/mir/data/517/m0`). A loop whose metadata cannot be extended without doubt is left alone. LLVM leaves loops it considers cold, or not worth the padding, unaligned.

use std::collections::HashMap;

use inkwell::context::AsContextRef;
use inkwell::llvm_sys::core::{
    LLVMGetBasicBlockTerminator, LLVMGetEntryBasicBlock, LLVMGetMDNodeNumOperands, LLVMGetMDNodeOperands, LLVMGetMDString, LLVMGetMetadata,
    LLVMGetNumSuccessors, LLVMGetSuccessor, LLVMIsAMDNode, LLVMIsAMDString, LLVMIsAValueAsMetadata, LLVMMDNodeInContext2, LLVMMetadataAsValue,
    LLVMSetMetadata, LLVMValueAsMetadata,
};
use inkwell::llvm_sys::debuginfo::{LLVMMetadataReplaceAllUsesWith, LLVMTemporaryMDNode};
use inkwell::llvm_sys::prelude::{LLVMBasicBlockRef, LLVMContextRef, LLVMMetadataRef, LLVMValueRef};
use inkwell::module::Module;
use inkwell::values::{AsValueRef, FunctionValue};

const LOOP_ALIGN: u64 = 64;
const PROPERTY: &str = "llvm.loop.align";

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
        let align = context.metadata_node(&[context.metadata_string(PROPERTY).into(), context.i32_type().const_int(LOOP_ALIGN, false).into()]);
        for function in module.get_functions().filter(|function| function.count_basic_blocks() > 0) {
            let loops = natural_loops(function);
            let mut headers_of = HashMap::new();
            for latch in loops.iter().flat_map(|(_, latches)| latches) {
                *headers_of.entry(*latch).or_insert(0) += 1;
            }
            for (_, latches) in &loops {
                // The id sits on the latch, so a latch of two loops would give one loop the properties of the other.
                if latches.iter().any(|latch| headers_of[latch] > 1) {
                    continue;
                }
                // SAFETY: the latches are terminators and `align` is a metadata node, all of this module's live context.
                unsafe {
                    let old = LLVMGetMetadata(latches[0], kind);
                    // Latches that disagree mean that the loop has no id for LLVM; picking one would invent properties.
                    if latches.iter().any(|latch| LLVMGetMetadata(*latch, kind) != old) {
                        continue;
                    }
                    if let Some(properties) = properties(old) {
                        let id = loop_id(context.as_ctx_ref(), &properties, LLVMValueAsMetadata(align.as_value_ref()));
                        latches.iter().for_each(|latch| LLVMSetMetadata(*latch, kind, id));
                    }
                }
            }
        }
        Ok(())
    }
}

/// The operands of the loop id `old` after its reference to itself; none for a null `old`. `None` if the loop is to be left alone:
/// it already has an alignment, or `old` is not a well-formed loop id.
///
/// # Safety
/// `old` is null or metadata of a live context, as `LLVMGetMetadata` returns it.
unsafe fn properties(old: LLVMValueRef) -> Option<Vec<LLVMMetadataRef>> {
    if old.is_null() {
        return Some(Vec::new());
    }
    let values = operands(old);
    if values.first().is_none_or(|this| this.is_null() || LLVMValueAsMetadata(*this) != LLVMValueAsMetadata(old)) || values.contains(&std::ptr::null_mut()) {
        return None;
    }
    let is_align = |value: LLVMValueRef| {
        let Some(name) = (is_node(value)).then(|| operands(value)).and_then(|values| values.first().copied()) else { return false };
        if name.is_null() || LLVMIsAMDString(name).is_null() {
            return false;
        }
        let mut len = 0;
        let text = LLVMGetMDString(name, &mut len);
        std::slice::from_raw_parts(text.cast::<u8>(), len as usize) == PROPERTY.as_bytes()
    };
    (!values[1..].iter().any(|value| is_align(*value))).then(|| values[1..].iter().map(|value| LLVMValueAsMetadata(*value)).collect())
}

unsafe fn is_node(value: LLVMValueRef) -> bool {
    !LLVMIsAMDNode(value).is_null() && LLVMIsAValueAsMetadata(value).is_null()
}

unsafe fn operands(node: LLVMValueRef) -> Vec<LLVMValueRef> {
    let mut values = vec![std::ptr::null_mut(); LLVMGetMDNodeNumOperands(node) as usize];
    LLVMGetMDNodeOperands(node, values.as_mut_ptr());
    values
}

/// A new loop id with `properties` and `added`. A loop id is a node whose first operand is itself.
///
/// # Safety
/// `properties` and `added` are metadata of `context`.
unsafe fn loop_id(context: LLVMContextRef, properties: &[LLVMMetadataRef], added: LLVMMetadataRef) -> LLVMValueRef {
    let this = LLVMTemporaryMDNode(context, std::ptr::null_mut(), 0);
    let mut operands = [&[this], properties, &[added]].concat();
    let id = LLVMMDNodeInContext2(context, operands.as_mut_ptr(), operands.len());
    // Pointing the node at itself also makes it distinct, so equal loops do not share an id. Frees `this`.
    LLVMMetadataReplaceAllUsesWith(this, id);
    LLVMMetadataAsValue(context, id)
}

/// The natural loops of a function as LLVM sees them: each header with the terminators of its latches, the blocks that jump to it and that it
/// dominates. A cycle with several entries has no such header and is not a loop.
fn natural_loops(function: FunctionValue<'_>) -> Vec<(LLVMBasicBlockRef, Vec<LLVMValueRef>)> {
    // SAFETY: the function has a body, and every block of a verified module has a terminator.
    let entry = unsafe { LLVMGetEntryBasicBlock(function.as_value_ref()) };
    let terminator = |block| unsafe { LLVMGetBasicBlockTerminator(block) };
    let successors = |block| unsafe {
        let last = terminator(block);
        (0..LLVMGetNumSuccessors(last)).map(|i| LLVMGetSuccessor(last, i)).collect::<Vec<_>>()
    };

    // The reachable blocks in reverse postorder, and their edges as positions in it.
    let (mut order, mut seen) = (Vec::new(), HashMap::from([(entry, 0)]));
    let mut stack = vec![(entry, successors(entry).into_iter())];
    while let Some((block, rest)) = stack.last_mut() {
        match rest.next() {
            Some(next) => {
                if seen.insert(next, 0).is_none() {
                    stack.push((next, successors(next).into_iter()));
                }
            }
            None => {
                order.push(*block);
                stack.pop();
            }
        }
    }
    order.reverse();
    let mut position = seen;
    order.iter().enumerate().for_each(|(i, block)| *position.get_mut(block).unwrap() = i);
    let mut predecessors = vec![Vec::new(); order.len()];
    for (i, block) in order.iter().enumerate() {
        for next in successors(*block) {
            let of_next: &mut Vec<usize> = &mut predecessors[position[&next]];
            // A `switch` may name one target several times.
            if of_next.last() != Some(&i) {
                of_next.push(i);
            }
        }
    }

    // Immediate dominators (Cooper, Harvey, Kennedy); a dominator always comes earlier in the order.
    let mut dominator: Vec<Option<usize>> = vec![None; order.len()];
    dominator[0] = Some(0);
    let mut changed = true;
    while changed {
        changed = false;
        for block in 1..order.len() {
            let mut known = predecessors[block].iter().copied().filter(|p| dominator[*p].is_some());
            let first = known.next().expect("a block after one of its predecessors");
            let common = known.fold(first, |mut a, mut b| {
                while a != b {
                    if a > b {
                        a = dominator[a].unwrap();
                    } else {
                        b = dominator[b].unwrap();
                    }
                }
                a
            });
            changed |= dominator[block].replace(common) != Some(common);
        }
    }
    let dominates = |header: usize, mut block: usize| {
        while block > header {
            block = dominator[block].unwrap();
        }
        block == header
    };
    (0..order.len())
        .map(|header| (order[header], predecessors[header].iter().filter(|p| dominates(header, **p)).map(|p| terminator(order[*p])).collect::<Vec<_>>()))
        .filter(|(_, latches)| !latches.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codegen::layout::Layer;
    use inkwell::context::Context;
    use inkwell::memory_buffer::MemoryBuffer;
    use inkwell::targets::FileType;

    /// Runs the layer on IR and returns the module as text. `!llvm.loop` ids can be read off the terminators with `id`.
    fn aligned<'ctx>(context: &'ctx Context, ir: &str) -> (Module<'ctx>, String) {
        let module = context.create_module_from_ir(MemoryBuffer::create_from_memory_range_copy(format!("{ir}\0").as_bytes(), "ir")).unwrap();
        Align.on_optimized_module(&module).unwrap();
        module.verify().unwrap();
        let text = module.print_to_string().to_string();
        (module, text)
    }

    /// The loop id on the terminator of block `name`.
    fn id<'a>(text: &'a str, name: &str) -> Option<&'a str> {
        let mut lines = text.lines().skip_while(|line| !line.starts_with(&format!("{name}:"))).skip(1);
        lines.find(|line| [" br ", " switch ", " ret "].iter().any(|op| line.contains(op)))?.split_once("!llvm.loop ").map(|(_, id)| id)
    }

    /// The definition of a metadata node.
    fn node<'a>(text: &'a str, id: &str) -> &'a str {
        text.lines().find_map(|line| line.strip_prefix(&format!("{id} = "))).unwrap()
    }

    fn has_align(text: &str, id: &str) -> bool {
        let property = text.lines().find(|line| line.contains("!\"llvm.loop.align\", i32 64")).map(|line| line.split(' ').next().unwrap());
        property.is_some_and(|property| node(text, id).trim_end_matches('}').split(", ").any(|operand| operand == property))
    }

    #[test]
    fn nested_loops_and_several_latches_get_one_id_per_loop() {
        let context = Context::create();
        let (_, text) = aligned(&context, "define void @f(i1 %a, i1 %b) {
entry:
  br label %outer
outer:
  br label %inner
inner:
  br i1 %a, label %left, label %right
left:
  br label %inner
right:
  br i1 %b, label %inner, label %next
next:
  br i1 %a, label %outer, label %exit
exit:
  ret void
}
");
        let (left, right, next) = (id(&text, "left").unwrap(), id(&text, "right").unwrap(), id(&text, "next").unwrap());
        assert_eq!(left, right, "{text}");
        assert_ne!(left, next, "{text}");
        assert!(has_align(&text, left) && has_align(&text, next), "{text}");
        assert!([id(&text, "entry"), id(&text, "outer"), id(&text, "inner")] == [None; 3], "{text}");
        assert!(node(&text, left).starts_with(&format!("distinct !{{{left}, ")), "{text}");
    }

    #[test]
    fn a_latch_of_two_headers_is_left_alone() {
        let context = Context::create();
        let (_, text) = aligned(&context, "define void @f(i32 %x, i1 %b) {
entry:
  br label %outer
outer:
  br label %inner
inner:
  switch i32 %x, label %exit [ i32 1, label %outer
                               i32 2, label %inner ], !llvm.loop !0
exit:
  br i1 %b, label %exit, label %out
out:
  ret void
}
!0 = distinct !{!0, !1}
!1 = !{!\"llvm.loop.mustprogress\"}
");
        let shared = id(&text, "inner").or_else(|| text.lines().find(|line| line.contains("], !llvm.loop ")).and_then(|line| line.split_once("!llvm.loop ")).map(|(_, id)| id)).unwrap();
        assert!(!has_align(&text, shared) && node(&text, shared).matches(", ").count() == 1, "{text}");
        assert!(has_align(&text, id(&text, "exit").unwrap()), "the independent loop: {text}");
    }

    #[test]
    fn a_cycle_with_two_entries_is_not_a_loop() {
        let context = Context::create();
        let (_, text) = aligned(&context, "define void @f(i1 %a, i1 %b) {
entry:
  br i1 %a, label %one, label %two
one:
  br label %two
two:
  br i1 %b, label %one, label %self
self:
  br i1 %a, label %self, label %exit
exit:
  ret void
}
");
        assert!(id(&text, "one").is_none() && id(&text, "two").is_none(), "{text}");
        assert!(has_align(&text, id(&text, "self").unwrap()), "{text}");
    }

    #[test]
    fn existing_ids_keep_their_operands_and_are_never_overridden() {
        let context = Context::create();
        let (_, text) = aligned(&context, "define void @f(i1 %a, i1 %b) {
entry:
  br label %own
own:
  br i1 %b, label %own, label %set, !llvm.loop !0
set:
  br i1 %b, label %set, label %mixed, !llvm.loop !3
mixed:
  br i1 %a, label %mixed.a, label %mixed.b
mixed.a:
  br label %mixed, !llvm.loop !0
mixed.b:
  br i1 %b, label %mixed, label %exit
exit:
  ret void
}
!0 = distinct !{!0, !1, !2}
!1 = !{!\"llvm.loop.unroll.disable\"}
!2 = !{!\"llvm.loop.parallel_accesses\", !5}
!3 = distinct !{!3, !4}
!4 = !{!\"llvm.loop.align\", i32 16}
!5 = distinct !{}
");
        let (own, set) = (id(&text, "own").unwrap(), id(&text, "set").unwrap());
        assert!(has_align(&text, own) && node(&text, own).matches(", ").count() == 3, "{text}");
        for operand in node(&text, own).trim_end_matches('}').split(", ").skip(1).take(2) {
            assert!(["llvm.loop.unroll.disable", "llvm.loop.parallel_accesses"].iter().any(|name| node(&text, operand).contains(name)), "{text}");
        }
        assert!(!has_align(&text, set) && text.contains("!\"llvm.loop.align\", i32 16"), "the alignment of the loop itself: {text}");
        // Its latches disagree: LLVM sees no id, and neither the one nor the other latch changes.
        assert!(!has_align(&text, id(&text, "mixed.a").unwrap()) && id(&text, "mixed.b").is_none(), "{text}");
    }

    /// The backend honours the ids: in the object, exactly the tagged loops start at a multiple of 64.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn the_object_has_the_tagged_loops_aligned() {
        let ir = "declare void @a()
declare i1 @b()
define void @f(i1 %x) {
entry:
  call void @a()
  br label %outer
outer:
  call void @a()
  br label %inner
inner:
  call void @a()
  %p = call i1 @b()
  br i1 %p, label %inner, label %next
next:
  %q = call i1 @b()
  br i1 %q, label %outer, label %own
own:
  call void @a()
  %r = call i1 @b()
  br i1 %r, label %own, label %exit, !llvm.loop !0
exit:
  ret void
}
!0 = distinct !{!0, !1}
!1 = !{!\"llvm.loop.align\", i32 1}
";
        let starts = |tag: bool| -> Vec<u64> {
            let context = Context::create();
            let module = match tag {
                true => aligned(&context, ir).0,
                false => context.create_module_from_ir(MemoryBuffer::create_from_memory_range_copy(format!("{ir}\0").as_bytes(), "ir")).unwrap(),
            };
            let object = tempfile::NamedTempFile::new().unwrap();
            crate::codegen::llvm::native_target_machine().unwrap().write_to_file(&module, FileType::Object, object.path()).unwrap();
            let output = std::process::Command::new("objdump").args(["-d", "--no-show-raw-insn"]).arg(object.path()).output().unwrap();
            let text = String::from_utf8(output.stdout).unwrap();
            let hex = |s: &str| u64::from_str_radix(s, 16).ok();
            let mut starts: Vec<u64> = text
                .lines()
                .filter_map(|line| {
                    let (at, rest) = line.trim().split_once(':')?;
                    let mut words = rest.split_whitespace();
                    let jump = words.next()?.starts_with('j');
                    let (at, to) = (hex(at)?, hex(words.next()?)?);
                    (jump && to <= at).then_some(to)
                })
                .collect();
            starts.sort_unstable();
            starts.dedup();
            starts
        };
        let (before, after) = (starts(false), starts(true));
        assert_eq!((before.len(), after.len()), (3, 3), "{before:x?} {after:x?}");
        assert!(after[0] % 64 == 0 && after[1] % 64 == 0 && after[2] % 64 != 0, "outer, inner, own: {after:x?}");
        assert!(before.iter().filter(|at| *at % 64 == 0).count() < 2, "{before:x?}");
    }
}
