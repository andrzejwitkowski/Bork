use std::collections::HashMap;

use inkwell::builder::Builder;
use inkwell::context::Context;
use inkwell::module::Linkage;
use inkwell::module::Module;
use inkwell::targets::{
    CodeModel, InitializationConfig, RelocMode, Target, TargetData, TargetMachine,
};
use inkwell::types::{BasicMetadataTypeEnum, BasicTypeEnum, IntType, StructType};
use inkwell::values::{FunctionValue, PointerValue};
use inkwell::{AddressSpace, OptimizationLevel};

use crate::hir::{HirClass, HirEnum, Prim};
use crate::ty::{TyCtx, TyData, TyId};


/// How one enum instance sits in its arena slot: `{ i32 tag, payload.. }` per variant, the slot
/// being as large and as aligned as the biggest variant (no niche optimization).
pub(super) struct EnumLayout<'ctx> {
    /// `{ i32 tag, field.. }` per variant, in tag order; the tag is element 0.
    pub variants: Vec<StructType<'ctx>>,
    pub size: u64,
    pub align: u64,
}

pub struct Codegen<'ctx> {
    pub context: &'ctx Context,
    pub module: Module<'ctx>,
    pub builder: Builder<'ctx>,
    record_types: HashMap<String, StructType<'ctx>>,
    record_fields: HashMap<String, Vec<TyId>>,
    pub(super) target_data: TargetData,
    pub(super) debug: Option<super::debug::DebugInfo<'ctx>>,
    pub(super) classes: Vec<HirClass>,
    pub(super) enums: Vec<HirEnum>,
    /// `lower::plain_class` results per type; the check walks the same types repeatedly.
    pub(super) plain_classes: std::cell::RefCell<HashMap<TyId, Option<String>>>,
    pub(super) plain_enums: std::cell::RefCell<HashMap<TyId, Option<String>>>,
    pub(super) enum_layouts: HashMap<String, EnumLayout<'ctx>>,
    /// `void drop(ptr slot)` per enum with a `Ref` payload, registered once per constructed value.
    pub(super) enum_drops: HashMap<String, FunctionValue<'ctx>>,
    pub(super) enum_traces: HashMap<String, FunctionValue<'ctx>>,
    /// The checked program's types; ids in the HIR resolve here.
    pub(super) tcx: TyCtx,
}

impl<'ctx> Codegen<'ctx> {
    pub fn abort_function(&self) -> FunctionValue<'ctx> {
        if let Some(f) = self.module.get_function("abort") {
            return f;
        }
        let fn_type = self.context.void_type().fn_type(&[], false);
        self.module
            .add_function("abort", fn_type, Some(Linkage::External))
    }

    pub fn new(
        context: &'ctx Context,
        name: &str,
        classes: &[HirClass],
        enums: &[HirEnum],
        tcx: &TyCtx,
    ) -> Result<Self, String> {
        let record_types = classes
            .iter()
            .map(|class| {
                (
                    class.name.clone(),
                    context.opaque_struct_type(&format!("bork.{}", class.name)),
                )
            })
            .collect();
        let record_fields = classes
            .iter()
            .map(|class| {
                (
                    class.name.clone(),
                    class.fields.iter().map(|field| field.ty).collect(),
                )
            })
            .collect();
        let machine = native_target_machine()?;
        let mut codegen = Self {
            context,
            module: context.create_module(name),
            builder: context.create_builder(),
            record_types,
            record_fields,
            target_data: machine.get_target_data(),
            debug: None,
            classes: classes.to_vec(),
            enums: enums.to_vec(),
            plain_classes: Default::default(),
            plain_enums: Default::default(),
            enum_layouts: HashMap::new(),
            enum_drops: HashMap::new(),
            enum_traces: HashMap::new(),
            tcx: tcx.clone(),
        };
        codegen.module.set_triple(&machine.get_triple());
        codegen
            .module
            .set_data_layout(&codegen.target_data.get_data_layout());
        for class in classes {
            let fields = class
                .fields
                .iter()
                .map(|field| {
                    codegen.basic_type(field.ty).ok_or_else(|| {
                        format!(
                            "record field `{}.{}` has unsupported type `{}`",
                            class.name, field.name, codegen.tcx.display(field.ty)
                        )
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            codegen
                .record_type(&class.name)
                .expect("record shell was declared")
                .set_body(&fields, false);
        }
        // Generic enums are only definitions; codegen sees their concrete instances (see `mono`).
        let enums: Vec<HirEnum> = enums.iter().filter(|e| e.generics.is_empty()).cloned().collect();
        let enums = &enums[..];
        for e in enums {
            let layout = codegen.enum_layout_of(e)?;
            codegen.enum_layouts.insert(e.name.clone(), layout);
        }
        for e in enums {
            if let Some(drop_fn) = codegen.emit_enum_drop(e)? {
                codegen.enum_drops.insert(e.name.clone(), drop_fn);
            }
            if let Some(trace_fn) = codegen.emit_enum_trace(e)? {
                codegen.enum_traces.insert(e.name.clone(), trace_fn);
            }
        }
        Ok(codegen)
    }

    fn enum_layout_of(&self, e: &HirEnum) -> Result<EnumLayout<'ctx>, String> {
        let mut variants = Vec::new();
        let (mut size, mut align) = (0, 1);
        for variant in &e.variants {
            let mut elements = vec![self.context.i32_type().into()];
            for field in &variant.fields {
                // `unit` has no LLVM value type; a zero-sized field keeps the logical field indices.
                if field.ty == self.unit_ty() {
                    elements.push(self.context.struct_type(&[], false).into());
                    continue;
                }
                elements.push(self.basic_type(field.ty).ok_or_else(|| {
                    format!(
                        "enum payload `{}.{}` has unsupported type `{}`",
                        e.name, field.name, self.tcx.display(field.ty)
                    )
                })?);
            }
            let ty = self.context.struct_type(&elements, false);
            size = size.max(self.target_data.get_abi_size(&ty));
            align = align.max(u64::from(self.target_data.get_abi_alignment(&ty)));
            variants.push(ty);
        }
        Ok(EnumLayout { variants, size: size.next_multiple_of(align), align })
    }

    pub(super) fn enum_layout(&self, name: &str) -> Option<&EnumLayout<'ctx>> {
        self.enum_layouts.get(name)
    }

    /// The `HirEnum` laid out under `name`, with the tag of `variant`.
    pub(super) fn enum_variant(&self, name: &str, variant: &str) -> Option<(&crate::hir::HirVariant, u32)> {
        let e = self.enums.iter().find(|e| e.name == name)?;
        let tag = e.variants.iter().position(|v| v.name == variant)?;
        Some((&e.variants[tag], tag as u32))
    }

    /// LLVM type for a value of `ty`; `None` for `unit` and types codegen cannot lower yet.
    pub fn basic_type(&self, ty: TyId) -> Option<BasicTypeEnum<'ctx>> {
        // `T?` is an enum slot whatever `T` is, so it is decided before the kind queries below look through it.
        if self.tcx.is_nullable(ty) {
            return Some(self.object_handle_type().into());
        }
        if let Some(inner) = self.tcx.ref_inner(ty) {
            return self.basic_type(inner);
        }
        if self.tcx.is_managed_ref(ty) {
            return Some(self.ref_handle_type().into());
        }
        if self.tcx.is_string(ty) {
            return Some(self.buffer_descriptor_type().into());
        }
        if self.tcx.is_array(ty) {
            return Some(self.buffer_descriptor_type().into());
        }
        if self.tcx.any_buf_elem(ty).is_some() {
            return Some(self.buf_type().into());
        }
        if self.tcx.is_arena(ty) {
            return Some(self.context.ptr_type(AddressSpace::default()).into());
        }
        if self.tcx.class_def(ty).is_some() || matches!(self.tcx.data(ty), TyData::Enum(..)) {
            return Some(self.object_handle_type().into());
        }
        // A closure value is a pointer to its environment `{ code pointer, captures... }` (RFC 0007).
        if self.tcx.is_callable(ty) {
            return Some(self.context.ptr_type(AddressSpace::default()).into());
        }
        if let TyData::Prim(prim) = *self.tcx.data(ty) {
            return match prim {
                Prim::F32 => Some(self.context.f32_type().into()),
                Prim::F64 => Some(self.context.f64_type().into()),
                _ => self.int_type(ty).map(Into::into),
            };
        }
        None
    }

    pub(super) fn unit_ty(&self) -> TyId {
        self.tcx.prim_id(Prim::Unit)
    }

    pub(super) fn i32_ty(&self) -> TyId {
        self.tcx.prim_id(Prim::I32)
    }

    pub fn record_type(&self, name: &str) -> Option<StructType<'ctx>> {
        self.record_types.get(name).copied()
    }

    /// The `HirClass` laid out under `name` (a plain class name or a mono instance name).
    pub fn class_by_name(&self, name: &str) -> Option<&HirClass> {
        self.classes.iter().find(|class| class.name == name)
    }

    pub fn record_field_type(&self, name: &str, index: usize) -> Option<TyId> {
        self.record_fields.get(name)?.get(index).copied()
    }

    /// Internal owning/borrowed object descriptor `{ arena_control, object }`.
    pub fn object_handle_type(&self) -> StructType<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        self.context.struct_type(&[ptr.into(), ptr.into()], false)
    }

    /// Runtime `RefHandle`: `{ target_control, object, RefKind:u8 }`.
    pub fn ref_handle_type(&self) -> StructType<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        self.context.struct_type(
            &[ptr.into(), ptr.into(), self.context.i8_type().into()],
            false,
        )
    }

    pub fn ref_handle_layout(&self) -> (usize, usize) {
        let ty = self.ref_handle_type();
        (
            self.target_data.get_abi_size(&ty) as usize,
            self.target_data.get_abi_alignment(&ty) as usize,
        )
    }

    #[cfg(test)]
    pub fn ref_handle_offsets(&self) -> [usize; 3] {
        let ty = self.ref_handle_type();
        // Trailing fields can hide in padding, so the count is checked too.
        assert_eq!(ty.count_fields(), 3, "Ref handle must be {{control, object, kind}}");
        std::array::from_fn(|i| self.target_data.offset_of_element(&ty, i as u32).unwrap() as usize)
    }

    pub fn ref_observation_type(&self) -> StructType<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        self.context.struct_type(&[ptr.into(), ptr.into()], false)
    }

    /// Arena-backed buffer descriptor `{ ptr, i64 }` (`String`, `[T]`).
    pub fn buffer_descriptor_type(&self) -> StructType<'ctx> {
        self.string_type()
    }

    /// String descriptor `{ ptr, i64 }`: borrowed bytes and their length, no terminator.
    pub fn string_type(&self) -> StructType<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        self.context
            .struct_type(&[ptr.into(), self.context.i64_type().into()], false)
    }

    pub fn int_type(&self, ty: TyId) -> Option<IntType<'ctx>> {
        let TyData::Prim(prim) = *self.tcx.data(ty) else {
            return None;
        };
        Some(match prim {
            Prim::I8 | Prim::U8 => self.context.i8_type(),
            Prim::I16 | Prim::U16 => self.context.i16_type(),
            Prim::I32 | Prim::U32 => self.context.i32_type(),
            Prim::I64 | Prim::U64 => self.context.i64_type(),
            Prim::Bool => self.context.bool_type(),
            Prim::F32 | Prim::F64 | Prim::Unit => return None,
        })
    }

    pub fn arena_push_fn(&self) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        self.runtime_fn("bork_arena_push", || ptr.fn_type(&[], false))
    }

    pub fn arena_push_child_fn(&self) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        let params: [BasicMetadataTypeEnum; 1] = [ptr.into()];
        self.runtime_fn("bork_arena_push_child", || ptr.fn_type(&params, false))
    }

    pub fn arena_root_fn(&self) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        self.runtime_fn("bork_arena_root", || ptr.fn_type(&[], false))
    }

    pub fn arena_create_dynamic_fn(&self) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        let params: [BasicMetadataTypeEnum; 2] = [ptr.into(), self.context.i8_type().into()];
        self.runtime_fn("bork_arena_create_dynamic", || ptr.fn_type(&params, false))
    }

    pub fn arena_register_strong_root_fn(&self) -> FunctionValue<'ctx> {
        self.two_pointer_void_fn("bork_arena_register_strong_root")
    }

    pub fn arena_root_strong_if_dynamic_fn(&self) -> FunctionValue<'ctx> {
        self.two_pointer_void_fn("bork_arena_root_strong_if_dynamic")
    }

    pub fn arena_register_ref_drop_fn(&self) -> FunctionValue<'ctx> {
        self.two_pointer_void_fn("bork_arena_register_ref_drop")
    }

    pub fn arena_register_observation_drop_fn(&self) -> FunctionValue<'ctx> {
        self.two_pointer_void_fn("bork_arena_register_observation_drop")
    }

    /// `adaptive` picks the `_adaptive` entrypoint (RFC 0008 §6.3): same ABI, `classify(.., adaptive = true)` and I5'.
    pub fn ref_create_out_fn(&self, adaptive: bool) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        let params: [BasicMetadataTypeEnum; 4] = [ptr.into(), ptr.into(), ptr.into(), ptr.into()];
        self.runtime_fn(if adaptive { "bork_ref_create_adaptive_out" } else { "bork_ref_create_out" }, || {
            self.context.void_type().fn_type(&params, false)
        })
    }

    pub fn ref_store_take_fn(&self, adaptive: bool) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        let params: [BasicMetadataTypeEnum; 3] = [ptr.into(), ptr.into(), ptr.into()];
        self.runtime_fn(if adaptive { "bork_ref_store_take_adaptive_ptr" } else { "bork_ref_store_take_ptr" }, || {
            self.context.void_type().fn_type(&params, false)
        })
    }

    pub fn ref_clone_out_fn(&self) -> FunctionValue<'ctx> {
        self.two_pointer_void_fn("bork_ref_clone_same_owner_out")
    }

    pub fn ref_move_out_fn(&self) -> FunctionValue<'ctx> {
        self.two_pointer_void_fn("bork_ref_move_out")
    }

    pub fn ref_observe_fn(&self) -> FunctionValue<'ctx> {
        self.two_pointer_void_fn("bork_ref_observe_out")
    }

    pub fn ref_release_observation_fn(&self) -> FunctionValue<'ctx> {
        self.arena_handle_fn("bork_ref_release_observation_ptr")
    }

    /// `void bork_ref_drop(ptr slot)`: releases the `Ref` in `slot` and leaves `None` there.
    pub fn ref_drop_slot_fn(&self) -> FunctionValue<'ctx> {
        self.arena_handle_fn("bork_ref_drop")
    }

    pub fn ref_drop_value_fn(&self) -> FunctionValue<'ctx> {
        self.arena_handle_fn("bork_ref_drop_value_ptr")
    }

    pub fn ref_rehome_out_fn(&self, adaptive: bool) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        let params: [BasicMetadataTypeEnum; 3] = [ptr.into(), ptr.into(), ptr.into()];
        self.runtime_fn(if adaptive { "bork_ref_rehome_adaptive_out" } else { "bork_ref_rehome_out" }, || {
            self.context.void_type().fn_type(&params, false)
        })
    }

    pub fn ref_is_none_fn(&self) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        let params: [BasicMetadataTypeEnum; 1] = [ptr.into()];
        self.runtime_fn("bork_ref_is_none_ptr", || {
            self.context.bool_type().fn_type(&params, false)
        })
    }

    pub fn ref_equal_fn(&self) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        self.runtime_fn("bork_ref_equal_ptr", || {
            self.context
                .bool_type()
                .fn_type(&[ptr.into(), ptr.into()], false)
        })
    }

    pub fn arena_pop_fn(&self) -> FunctionValue<'ctx> {
        self.arena_handle_fn("bork_arena_pop")
    }

    pub fn arena_reset_fn(&self) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        let params: [BasicMetadataTypeEnum; 1] = [ptr.into()];
        self.runtime_fn("bork_arena_reset", || ptr.fn_type(&params, false))
    }

    /// `ptr bork_arena_alloc(ptr arena, i64 size, i64 align)`.
    pub fn arena_alloc_fn(&self) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        let i64_type = self.context.i64_type();
        let params: [BasicMetadataTypeEnum; 3] = [ptr.into(), i64_type.into(), i64_type.into()];
        self.runtime_fn("bork_arena_alloc", || ptr.fn_type(&params, false))
    }

    /// `void bork_arena_free(ptr arena, ptr p, i64 size)`: `size` is what `p` was allocated with.
    pub fn arena_free_fn(&self) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        let params: [BasicMetadataTypeEnum; 3] = [ptr.into(), ptr.into(), self.context.i64_type().into()];
        self.runtime_fn("bork_arena_free", || self.context.void_type().fn_type(&params, false))
    }

    /// `void bork_arena_register_glue(ptr arena, ptr value, i32 kind, ptr drop_fn, ptr trace_fn)`: a registry entry with
    /// its glue kind (RFC 0008 §7.1). Codegen never registers an `Opaque` entry (`bork_arena_register_drop`).
    pub fn arena_register_glue_fn(&self) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        let params: [BasicMetadataTypeEnum; 5] = [ptr.into(), ptr.into(), self.context.i32_type().into(), ptr.into(), ptr.into()];
        self.runtime_fn("bork_arena_register_glue", || self.context.void_type().fn_type(&params, false))
    }

    /// `GlueKind` discriminants of `bork_runtime::arena` (the runtime panics on an unknown one).
    pub(super) const GLUE_BUF_REFS: u64 = 2;
    pub(super) const GLUE_ENUM: u64 = 5;

    /// One registry entry of `kind`; `trace` is null except for `Enum`.
    pub(super) fn register_glue(&self, arena: PointerValue<'ctx>, value: PointerValue<'ctx>, kind: u64, drop: FunctionValue<'ctx>, trace: Option<FunctionValue<'ctx>>) -> Result<(), inkwell::builder::BuilderError> {
        let fn_ptr = |f: FunctionValue<'ctx>| f.as_global_value().as_pointer_value();
        let trace = trace.map_or_else(|| self.context.ptr_type(AddressSpace::default()).const_null(), fn_ptr);
        let kind = self.context.i32_type().const_int(kind, false);
        self.builder.build_call(self.arena_register_glue_fn(), &[arena.into(), value.into(), kind.into(), fn_ptr(drop).into(), trace.into()], "")?;
        Ok(())
    }

    /// `void bork_buf_drop_refs(ptr header)`: drop for a `Buf<ArenaRef<T>>`, header `{ptr, cap}`.
    pub fn buf_drop_refs_fn(&self) -> FunctionValue<'ctx> {
        self.arena_handle_fn("bork_buf_drop_refs")
    }

    /// `i1 bork_arena_count_lease_retain(ptr arena)`.
    pub fn arena_count_lease_retain_fn(&self) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        let params: [BasicMetadataTypeEnum; 1] = [ptr.into()];
        self.runtime_fn("bork_arena_count_lease_retain", || {
            self.context.bool_type().fn_type(&params, false)
        })
    }

    /// `void bork_arena_count_lease_release(ptr arena)`.
    pub fn arena_count_lease_release_fn(&self) -> FunctionValue<'ctx> {
        self.arena_handle_fn("bork_arena_count_lease_release")
    }

    /// `i64 bork_arena_{strong,weak}_count(ptr arena)`.
    pub fn arena_count_fn(&self, weak: bool) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        let params: [BasicMetadataTypeEnum; 1] = [ptr.into()];
        let name = if weak { "bork_arena_weak_count" } else { "bork_arena_strong_count" };
        self.runtime_fn(name, || self.size_type().fn_type(&params, false))
    }

    /// `void bork_{print,println}_i64(i64)`.
    pub fn print_i64_fn(&self, newline: bool) -> FunctionValue<'ctx> {
        let name = if newline {
            "bork_println_i64"
        } else {
            "bork_print_i64"
        };
        let params: [BasicMetadataTypeEnum; 1] = [self.context.i64_type().into()];
        self.runtime_fn(name, || self.context.void_type().fn_type(&params, false))
    }

    /// `void bork_{print,println}_str(ptr bytes, i64 len)`.
    pub fn print_str_fn(&self, newline: bool) -> FunctionValue<'ctx> {
        let name = if newline {
            "bork_println_str"
        } else {
            "bork_print_str"
        };
        let ptr = self.context.ptr_type(AddressSpace::default());
        let params: [BasicMetadataTypeEnum; 2] = [ptr.into(), self.context.i64_type().into()];
        self.runtime_fn(name, || self.context.void_type().fn_type(&params, false))
    }

    /// Integer type of the runtime's `usize` on the target.
    pub fn size_type(&self) -> inkwell::types::IntType<'ctx> {
        self.context.ptr_sized_int_type(&self.target_data, None)
    }

    /// `i8 bork_string_equal(ptr, usize, ptr, usize)`.
    pub fn string_equal_fn(&self) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        let len = self.size_type();
        let params: [BasicMetadataTypeEnum; 4] =
            [ptr.into(), len.into(), ptr.into(), len.into()];
        self.runtime_fn("bork_string_equal", || {
            self.context.i8_type().fn_type(&params, false)
        })
    }

    /// `i8 bork_utf8_valid(ptr, usize)`.
    pub fn utf8_valid_fn(&self) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        let params: [BasicMetadataTypeEnum; 2] = [ptr.into(), self.size_type().into()];
        self.runtime_fn("bork_utf8_valid", || {
            self.context.i8_type().fn_type(&params, false)
        })
    }

    /// `void name(ptr arena)`.
    pub(super) fn arena_handle_fn(&self, name: &str) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        let params: [BasicMetadataTypeEnum; 1] = [ptr.into()];
        self.runtime_fn(name, || self.context.void_type().fn_type(&params, false))
    }

    pub(super) fn two_pointer_void_fn(&self, name: &str) -> FunctionValue<'ctx> {
        let ptr = self.context.ptr_type(AddressSpace::default());
        let params: [BasicMetadataTypeEnum; 2] = [ptr.into(), ptr.into()];
        self.runtime_fn(name, || self.context.void_type().fn_type(&params, false))
    }

    /// The safepoint entry (RFC 0008 §8.4): calling it promises that this compiler reports every graph mutation. The weak
    /// body is what remains with a runtime archive that does not have the symbol.
    pub(super) fn gc_poll_tracked_fn(&self) -> Result<FunctionValue<'ctx>, inkwell::builder::BuilderError> {
        const NAME: &str = "bork_gc_poll_tracked";
        if let Some(f) = self.module.get_function(NAME) {
            return Ok(f);
        }
        let ty = self.context.void_type().fn_type(&[], false);
        // `WeakAny`, not `*ODR`: the definitions differ, so LLVM must not inline this one.
        let f = self.module.add_function(NAME, ty, Some(inkwell::module::Linkage::WeakAny));
        // A separate builder: the caller is mid-function on `self.builder`.
        let builder = self.context.create_builder();
        builder.position_at_end(self.context.append_basic_block(f, "entry"));
        builder.build_call(self.runtime_fn("bork_gc_poll", || ty), &[], "")?;
        builder.build_return(None)?;
        Ok(f)
    }

    pub(super) fn runtime_fn(
        &self,
        name: &str,
        signature: impl FnOnce() -> inkwell::types::FunctionType<'ctx>,
    ) -> FunctionValue<'ctx> {
        self.module
            .get_function(name)
            .unwrap_or_else(|| self.module.add_function(name, signature(), None))
    }
}

/// Whether integer ops on `ty` use unsigned semantics (`udiv`, `ult`, zero-extension).
pub fn is_unsigned(tcx: &TyCtx, ty: TyId) -> bool {
    matches!(
        tcx.data(ty),
        TyData::Prim(Prim::U8 | Prim::U16 | Prim::U32 | Prim::U64 | Prim::Bool)
    )
}

pub fn native_target_machine() -> Result<TargetMachine, String> {
    native_target_machine_with_debug(false)
}

pub fn native_target_machine_with_debug(debug: bool) -> Result<TargetMachine, String> {
    Target::initialize_native(&InitializationConfig::default())?;
    let triple = TargetMachine::get_default_triple();
    let target = Target::from_triple(&triple).map_err(|err| err.to_string())?;
    let cpu = TargetMachine::get_host_cpu_name();
    let features = TargetMachine::get_host_cpu_features();
    target
        .create_target_machine(
            &triple,
            &cpu.to_string_lossy(),
            &features.to_string_lossy(),
            if debug {
                OptimizationLevel::None
            } else {
                OptimizationLevel::Default
            },
            RelocMode::PIC,
            CodeModel::Default,
        )
        .ok_or_else(|| format!("LLVM cannot create a target machine for {triple}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// INV-9: the hand-written LLVM `Ref` struct must match the runtime `#[repr(C)] RefHandle`.
    #[test]
    fn ref_handle_layout_matches_runtime() {
        let context = Context::create();
        let cg = Codegen::new(&context, "layout", &[], &[], &TyCtx::new(&Default::default())).unwrap();
        let (size, align, offsets) = bork_runtime::REF_HANDLE_LAYOUT;
        assert_eq!(
            (cg.ref_handle_layout(), cg.ref_handle_offsets()),
            ((size, align), offsets),
            "LLVM Ref handle != runtime RefHandle (size/align, field offsets); update both definitions"
        );
    }

    /// #388: the adaptive flag picks the `_adaptive` runtime entrypoints, with the same ABI as the ordinary ones.
    #[test]
    fn adaptive_flag_selects_the_adaptive_runtime_symbols() {
        let context = Context::create();
        let cg = Codegen::new(&context, "adaptive", &[], &[], &TyCtx::new(&Default::default())).unwrap();
        for (adaptive, create, store, rehome) in [
            (false, "bork_ref_create_out", "bork_ref_store_take_ptr", "bork_ref_rehome_out"),
            (true, "bork_ref_create_adaptive_out", "bork_ref_store_take_adaptive_ptr", "bork_ref_rehome_adaptive_out"),
        ] {
            let name = |f: FunctionValue| f.get_name().to_str().unwrap().to_string();
            assert_eq!(name(cg.ref_create_out_fn(adaptive)), create);
            assert_eq!(name(cg.ref_store_take_fn(adaptive)), store);
            assert_eq!(name(cg.ref_rehome_out_fn(adaptive)), rehome);
        }
    }

    /// RFC 0006 M1: `mir::layout` must equal LLVM's answer for every stored type in the corpus.
    #[test]
    fn mir_layout_matches_llvm_over_corpus() {
        use crate::mir::layout::{DataLayout, Layouts};
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("programs/build");
        let mut files = Vec::new();
        fn collect(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() { collect(&p, out) } else if p.extension().is_some_and(|x| x == "bork") { out.push(p) }
            }
        }
        collect(&root, &mut files);
        let context = Context::create();
        let (mut types, mut records, mut enums) = (0, 0, 0);
        for file in files {
            let mut checked = crate::frontend::check(&std::fs::read_to_string(&file).unwrap());
            if !checked.is_ok() { continue }
            let (hir, report) = (checked.hir.take().unwrap(), checked.report.take().unwrap());
            let Ok(mono) = crate::mono::monomorphize(&hir, &mut checked.tcx, &report) else { continue };
            // Programs codegen cannot lay out (gate rejects) are not part of the comparison.
            let Ok(cg) = Codegen::new(&context, "layout", &mono.hir.classes, &mono.hir.enums, &checked.tcx) else { continue };
            let ls = Layouts::new(&checked.tcx, &mono.hir, DataLayout::default());
            let at = |name: &str, what: &str| format!("{}: {what} `{name}`", file.display());
            let size_align = |t: &inkwell::types::StructType<'_>| (cg.target_data.get_abi_size(t), u64::from(cg.target_data.get_abi_alignment(t)));
            let obs = ls.observation();
            assert_eq!((obs.size, obs.align), size_align(&cg.ref_observation_type()), "RefObservation");
            for class in &mono.hir.classes {
                let Some(st) = cg.record_type(&class.name) else { continue };
                let l = ls.record(&class.name).unwrap_or_else(|| panic!("{}", at(&class.name, "no layout for record")));
                let offsets: Vec<u64> = (0..class.fields.len() as u32).map(|i| cg.target_data.offset_of_element(&st, i).unwrap()).collect();
                assert_eq!(((l.size, l.align), l.fields.clone()), (size_align(&st), offsets), "{}", at(&class.name, "record"));
                records += 1;
            }
            for e in mono.hir.enums.iter().filter(|e| e.generics.is_empty()) {
                let (Some(lo), Some(l)) = (cg.enum_layout(&e.name), ls.enum_(&e.name)) else { panic!("{}", at(&e.name, "no layout for enum")) };
                assert_eq!((l.size, l.align), (lo.size, lo.align), "{}", at(&e.name, "enum"));
                for (vl, vt) in l.variants.iter().zip(&lo.variants) {
                    let offsets: Vec<u64> = (0..vt.count_fields()).map(|i| cg.target_data.offset_of_element(vt, i).unwrap()).collect();
                    assert_eq!(vl.fields, offsets, "{}", at(&e.name, "enum variant offsets"));
                }
                enums += 1;
            }
            let tys = mono.hir.functions.iter().flat_map(|f| f.params.iter().map(|p| p.ty).chain([f.return_ty]))
                .chain(mono.hir.classes.iter().flat_map(|c| c.fields.iter().map(|f| f.ty)))
                .chain(mono.hir.enums.iter().flat_map(|e| e.variants.iter().flat_map(|v| v.fields.iter().map(|f| f.ty))));
            for ty in tys {
                let (Some(bt), Some(l)) = (cg.basic_type(ty), ls.value(ty)) else { continue };
                assert_eq!((l.size, l.align), (cg.target_data.get_abi_size(&bt), u64::from(cg.target_data.get_abi_alignment(&bt))), "{}", at(&checked.tcx.display(ty).to_string(), "type"));
                types += 1;
            }
        }
        assert!(types > 100 && records > 5 && enums > 3, "corpus too thin: {types} types, {records} records, {enums} enums");
    }
}
