//! `Buf<T>` codegen (#285): a fat handle `{ptr, cap: i32}` with no arena header. MIR has already guarded every index
//! and size (`mir/build/buf.rs`), so these emit only the allocation, the slot access and the grow copy.
//!
//! The grow copy (`buf_grow`) trusts the lease verifier (#467, RFC 0008 5.5): it copies into the arena it is given and never checks that
//! the old storage belongs to that arena, and nothing here moves storage between arenas. A grow whose buffer is not proven to be owned
//! by the destination arena is rejected as T1 before emission, so this code is never asked to resolve a mismatch of owners.

use inkwell::types::StructType;
use inkwell::values::{BasicValueEnum, FunctionValue, IntValue, PointerValue, StructValue};
use inkwell::AddressSpace;

use crate::diag::Diagnostic;
use crate::ty::TyId;

use super::context::Codegen;

impl<'ctx> Codegen<'ctx> {
    pub(in crate::codegen::llvm) fn buf_type(&self) -> StructType<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        self.context.struct_type(&[ptr.into(), self.context.i32_type().into()], false)
    }

    /// `cap` (already known non-negative) uninitialised slots of `elem` in `arena`.
    pub(in crate::codegen::llvm) fn buf_alloc(&self, arena: PointerValue<'ctx>, elem: TyId, cap: IntValue<'ctx>) -> Result<StructValue<'ctx>, Diagnostic> {
        let (_, stride, align) = self.elem_storage(elem)?;
        let wide = self.builder.build_int_s_extend(cap, self.context.i64_type(), "buf.cap")?;
        let bytes = self.builder.build_int_mul(wide, self.word(stride as u64), "buf.bytes")?;
        let ptr = self.arena_alloc(arena, bytes, align)?;
        if self.debug.is_some() {
            // A zero-byte allocation, still tracked for the debugger.
            self.debug_allocation(ptr, "", &format!("Buf<{}>", self.tcx.display(elem)), false)?;
        }
        if self.tcx.is_managed_ref(elem) {
            // Zeroed slots are `None` handles: a slot that was never stored releases nothing. One drop per buffer
            // (its header is `{ptr, cap}`), registered where the buffer lives.
            self.builder.build_memset(ptr, 1, self.context.i8_type().const_zero(), bytes)?;
            let header = self.arena_alloc(arena, self.word(16), 8)?;
            if self.debug.is_some() {
                self.debug_allocation(header, "", "BufHeader", false)?;
            }
            self.builder.build_store(header, ptr)?;
            let cap_slot = unsafe { self.builder.build_in_bounds_gep(self.context.i8_type(), header, &[self.word(8)], "buf.hdr.cap")? };
            self.builder.build_store(cap_slot, wide)?;
            self.register_glue(arena, header, Self::GLUE_BUF_REFS, self.buf_drop_refs_fn(), None)?;
        }
        self.buf_value(ptr, cap)
    }

    pub(in crate::codegen::llvm) fn buf_cap(&self, buf: StructValue<'ctx>) -> Result<IntValue<'ctx>, Diagnostic> {
        Ok(self.builder.build_extract_value(buf, 1, "buf.cap")?.into_int_value())
    }

    /// Address of slot `index` (already bounds-checked); `seg` for a `SegBuf` handle (#364), whose slot lives in segment
    /// `floor(log2(index / 4 + 1))`: the one address calculation every indexing view shares.
    pub(in crate::codegen::llvm) fn buf_slot(&self, buf: StructValue<'ctx>, index: IntValue<'ctx>, elem: TyId, seg: bool) -> Result<(PointerValue<'ctx>, inkwell::types::BasicTypeEnum<'ctx>), Diagnostic> {
        let (llvm, stride, _) = self.elem_storage(elem)?;
        let ptr = self.builder.build_extract_value(buf, 0, "buf.ptr")?.into_pointer_value();
        if seg {
            let (i32_ty, ptr_ty) = (self.context.i32_type(), self.context.ptr_type(AddressSpace::default()));
            let one = i32_ty.const_int(1, false);
            let t = self.builder.build_int_add(self.builder.build_right_shift(index, i32_ty.const_int(2, false), false, "seg.q")?, one, "seg.t")?;
            let ctlz = inkwell::intrinsics::Intrinsic::find("llvm.ctlz").and_then(|i| i.get_declaration(&self.module, &[i32_ty.into()])).ok_or_else(|| super::not_yet_supported("llvm.ctlz", None))?;
            let lz = self.builder.build_call(ctlz, &[t.into(), self.context.bool_type().const_zero().into()], "seg.lz")?.try_as_basic_value().basic().expect("ctlz returns a value").into_int_value();
            let s = self.builder.build_int_sub(i32_ty.const_int(31, false), lz, "seg.k")?;
            // First index of segment `s` is `4 * (2^s - 1)`.
            let first = self.builder.build_left_shift(self.builder.build_int_sub(self.builder.build_left_shift(one, s, "seg.pow")?, one, "seg.pm1")?, i32_ty.const_int(2, false), "seg.first")?;
            let offset = self.builder.build_int_sub(index, first, "seg.off")?;
            let entry = unsafe { self.builder.build_in_bounds_gep(ptr_ty, ptr, &[self.builder.build_int_z_extend(s, self.context.i64_type(), "seg.k64")?], "seg.entry")? };
            let base = self.builder.build_load(ptr_ty, entry, "seg.base")?.into_pointer_value();
            let wide = self.builder.build_int_z_extend(offset, self.context.i64_type(), "seg.off64")?;
            return Ok((self.vec_slot(base, wide, stride)?, llvm));
        }
        let wide = self.builder.build_int_s_extend(index, self.context.i64_type(), "buf.idx")?;
        Ok((self.vec_slot(ptr, wide, stride)?, llvm))
    }

    /// Slot count of a `SegBuf` with `count` segments: `4 * (2^count - 1)`; MIR keeps `count` at most 28, so this fits an `i32`.
    pub(in crate::codegen::llvm) fn segbuf_cap(&self, buf: StructValue<'ctx>) -> Result<IntValue<'ctx>, Diagnostic> {
        let i32_ty = self.context.i32_type();
        let count = self.buf_cap(buf)?;
        let one = i32_ty.const_int(1, false);
        let pow = self.builder.build_left_shift(one, count, "seg.pow")?;
        Ok(self.builder.build_left_shift(self.builder.build_int_sub(pow, one, "seg.pm1")?, i32_ty.const_int(2, false), "seg.cap")?)
    }

    /// A `SegBuf` with `count` fresh segments in `arena` (a cross-arena copy keeps the source's shape, #364).
    pub(in crate::codegen::llvm) fn segbuf_alloc_like(&self, llvm_fn: FunctionValue<'ctx>, arena: PointerValue<'ctx>, count: IntValue<'ctx>, elem: TyId) -> Result<StructValue<'ctx>, Diagnostic> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let table = self.arena_alloc(arena, self.word(30 * 8), 8)?;
        if self.debug.is_some() {
            self.debug_allocation(table, "", &format!("SegTable<{}>", self.tcx.display(elem)), false)?;
        }
        let wide = self.builder.build_int_z_extend(count, self.context.i64_type(), "seg.count64")?;
        self.counted_loop(llvm_fn, wide, |k| {
            let k32 = self.builder.build_int_truncate(k, self.context.i32_type(), "seg.k32")?;
            let size = self.builder.build_left_shift(self.context.i32_type().const_int(4, false), k32, "seg.size")?;
            let segment = self.buf_alloc(arena, elem, size)?;
            let base = self.builder.build_extract_value(segment, 0, "seg.base")?;
            let entry = unsafe { self.builder.build_in_bounds_gep(ptr_ty, table, &[k], "seg.entry")? };
            self.builder.build_store(entry, base)?;
            Ok(())
        })?;
        self.buf_value(table, count)
    }

    /// `buf` plus one more segment of `4 << count` slots in `arena` (#364); no existing slot moves. The 30-entry table is
    /// allocated with the first segment. MIR aborted if `count` is already 28 (`2^30 - 4` slots, like `Vec`'s limit).
    pub(in crate::codegen::llvm) fn segbuf_grow(&self, arena: PointerValue<'ctx>, buf: StructValue<'ctx>, elem: TyId) -> Result<StructValue<'ctx>, Diagnostic> {
        let ptr_ty = self.context.ptr_type(AddressSpace::default());
        let old = self.builder.build_extract_value(buf, 0, "seg.table")?.into_pointer_value();
        let count = self.buf_cap(buf)?;
        let function = self.builder.get_insert_block().and_then(|b| b.get_parent()).ok_or_else(|| super::not_yet_supported("segGrow outside a function", None))?;
        let (from, fresh, join) = (self.builder.get_insert_block().expect("positioned"), self.context.append_basic_block(function, "seg.table.new"), self.context.append_basic_block(function, "seg.table.join"));
        let is_null = self.builder.build_is_null(old, "seg.table.null")?;
        self.builder.build_conditional_branch(is_null, fresh, join)?;
        self.position_at_end(fresh);
        let created = self.arena_alloc(arena, self.word(30 * 8), 8)?;
        if self.debug.is_some() {
            self.debug_allocation(created, "", &format!("SegTable<{}>", self.tcx.display(elem)), false)?;
        }
        self.builder.build_unconditional_branch(join)?;
        self.position_at_end(join);
        let table = self.builder.build_phi(ptr_ty, "seg.table.ptr")?;
        table.add_incoming(&[(&old, from), (&created, fresh)]);
        let table = table.as_basic_value().into_pointer_value();
        let size = self.builder.build_left_shift(self.context.i32_type().const_int(4, false), count, "seg.size")?;
        let segment = self.buf_alloc(arena, elem, size)?;
        let base = self.builder.build_extract_value(segment, 0, "seg.base")?;
        let entry = unsafe { self.builder.build_in_bounds_gep(ptr_ty, table, &[self.builder.build_int_z_extend(count, self.context.i64_type(), "seg.k64")?], "seg.entry")? };
        self.builder.build_store(entry, base)?;
        self.buf_value(table, self.builder.build_int_add(count, self.context.i32_type().const_int(1, false), "seg.count")?)
    }

    pub(in crate::codegen::llvm) fn buf_load(&self, buf: StructValue<'ctx>, index: IntValue<'ctx>, elem: TyId, seg: bool) -> Result<BasicValueEnum<'ctx>, Diagnostic> {
        let (slot, llvm) = self.buf_slot(buf, index, elem, seg)?;
        Ok(self.builder.build_load(llvm, slot, "buf.load")?)
    }

    pub(in crate::codegen::llvm) fn buf_store(&self, buf: StructValue<'ctx>, index: IntValue<'ctx>, elem: TyId, seg: bool, value: BasicValueEnum<'ctx>) -> Result<(), Diagnostic> {
        let (slot, _) = self.buf_slot(buf, index, elem, seg)?;
        self.builder.build_store(slot, value)?;
        Ok(())
    }

    /// `buf_store` for an element that lives in `arena`: a `Ref` goes through `bork_ref_store_take` (releasing the slot's old
    /// value), a `String` is copied into `arena` first.
    pub(in crate::codegen::llvm) fn buf_store_in(&self, f: FunctionValue<'ctx>, arena: PointerValue<'ctx>, buf: StructValue<'ctx>, index: IntValue<'ctx>, elem: TyId, seg: bool, value: BasicValueEnum<'ctx>) -> Result<(), Diagnostic> {
        if self.tcx.is_managed_ref(elem) {
            let (slot, _) = self.buf_slot(buf, index, elem, seg)?;
            return self.ref_store(f, slot, arena, value, self.tcx.is_adap_ref(elem));
        }
        let copied = self.copy_string_into(arena, value.into_struct_value())?;
        self.buf_store(buf, index, elem, seg, copied.into())
    }

    /// A new buffer of `new_cap` (already known larger) in `arena` holding the old `cap` slots. Growth consumes the old
    /// buffer: its storage is freed (except `Buf<ArenaRef<T>>`, which stays until its arena dies), so the old `Buf` is dead.
    pub(in crate::codegen::llvm) fn buf_grow(&self, arena: PointerValue<'ctx>, buf: StructValue<'ctx>, new_cap: IntValue<'ctx>, elem: TyId) -> Result<StructValue<'ctx>, Diagnostic> {
        let (_, stride, align) = self.elem_storage(elem)?;
        let grown = self.buf_alloc(arena, elem, new_cap)?;
        let old = self.builder.build_extract_value(buf, 0, "buf.old")?.into_pointer_value();
        let new = self.builder.build_extract_value(grown, 0, "buf.new")?.into_pointer_value();
        let cap = self.builder.build_int_s_extend(self.buf_cap(buf)?, self.context.i64_type(), "buf.cap.old")?;
        let bytes = self.builder.build_int_mul(cap, self.word(stride as u64), "buf.bytes.old")?;
        // An empty old buffer (possibly `bufEmpty`'s null pointer) has nothing to copy or zero.
        let function = self.builder.get_insert_block().and_then(|b| b.get_parent()).ok_or_else(|| super::not_yet_supported("bufGrow outside a function", None))?;
        let copy = self.context.append_basic_block(function, "buf.grow.copy");
        let done = self.context.append_basic_block(function, "buf.grow.done");
        let nonempty = self.builder.build_int_compare(inkwell::IntPredicate::NE, cap, self.word(0), "buf.nonempty")?;
        self.builder.build_conditional_branch(nonempty, copy, done)?;
        self.position_at_end(copy);
        self.builder.build_memcpy(new, align as u32, old, align as u32, bytes)?;
        if self.tcx.is_managed_ref(elem) {
            // T1 (RFC 0008 5.5): the one bitwise handle move. Allowed because source zeroed here, before any safepoint;
            // shortcut: same owner is by convention (`this`), not proved (#412). Zeroing stops the old drop releasing twice.
            // shortcut: the old slots are not freed, their registered drop (`BufHeader`) is out of reach here;
            // free them once growth can disarm it (#362); until then growth of `Buf<ArenaRef<T>>` keeps every old buffer.
            self.builder.build_memset(old, 1, self.context.i8_type().const_zero(), bytes)?;
            if self.debug.is_some() {
                // Debug runtime: the stored leases follow their handles to the new buffer.
                let ptr = self.context.ptr_type(inkwell::AddressSpace::default());
                let relocate = self.runtime_fn("bork_debug_lease_relocate", || self.context.void_type().fn_type(&[ptr.into(), ptr.into(), self.context.i64_type().into()], false));
                self.builder.build_call(relocate, &[new.into(), old.into(), bytes.into()], "")?;
            }
        } else {
            // No drop is registered on the old slots: return them (`bytes` is the size they were allocated with).
            self.builder.build_call(self.arena_free_fn(), &[arena.into(), old.into(), bytes.into()], "")?;
        }
        self.builder.build_unconditional_branch(done)?;
        self.position_at_end(done);
        Ok(grown)
    }

    /// `{null, 0}`: no arena, no allocation, no drop registration.
    pub(in crate::codegen::llvm) fn buf_empty(&self) -> Result<StructValue<'ctx>, Diagnostic> {
        let null = self.context.ptr_type(AddressSpace::default()).const_null();
        self.buf_value(null, self.context.i32_type().const_zero())
    }

    fn buf_value(&self, ptr: PointerValue<'ctx>, cap: IntValue<'ctx>) -> Result<StructValue<'ctx>, Diagnostic> {
        let ty = self.buf_type();
        let with_ptr = self.builder.build_insert_value(ty.get_undef(), ptr, 0, "buf")?;
        Ok(self.builder.build_insert_value(with_ptr, cap, 1, "buf")?.into_struct_value())
    }
}
