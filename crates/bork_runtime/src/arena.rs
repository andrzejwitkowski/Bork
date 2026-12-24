#[cfg(feature = "debug-runtime")]
pub(crate) mod debug;
// Policy T (RFC 0008 §9.3): membership of the live dynamic arenas and the count-rooted analysis. Analysis only; M6c destroys.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod policy;
#[cfg(test)]
mod policy_tests;
#[cfg(test)]
mod prune_tests;
#[cfg(test)]
mod propagate_tests;
#[cfg(test)]
mod hint_tests;
#[cfg(test)]
mod truncate_tests;
// Collector configuration (BORK_ADAPTIVE_GC, BORK_ADAPTIVE_GC_EAGER), read once per process (#438).
mod gc_config;
// Collector activation: domain ownership, pending publication, the poll pipeline (#438).
mod collector;
#[cfg(test)]
mod collector_tests;
#[cfg(test)]
mod policy_r_tests;
// RFC 0008 §10.2: transactional destruction of a garbage set; called by the collector (#438).
mod destroy_set;
#[cfg(test)]
mod destroy_tests;
// The maps keyed by an arena, and their hash (#518).
mod id_map;
#[cfg(test)]
mod id_map_tests;
// Graph Mutation Epoch (#499): tells whether the dynamic arena graph may have changed.
pub(crate) mod epoch;
#[cfg(test)]
mod epoch_tests;
#[cfg(test)]
mod memo_tests;
#[cfg(test)]
mod small_tests;
#[cfg(test)]
mod trigger_tests;
#[cfg(test)]
mod create_tests;
#[cfg(test)]
mod membership_tests;
#[cfg(test)]
mod table_tests;
#[cfg(test)]
mod rehome_store_tests;

use std::alloc::Layout;
use std::cell::{Cell, RefCell};
#[cfg(any(test, feature = "debug-runtime"))]
use std::collections::HashMap;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::num::NonZeroUsize;

use id_map::IdMap;

const PAGE_SIZE: usize = 4096;
// Larger requests get their own system block; smaller ones live in pages.
// Pages a reset arena keeps for reuse; the rest are freed so a pooled arena does not pin its peak.
const MAX_SPARE_PAGES: usize = 8;
const LARGE_THRESHOLD: usize = PAGE_SIZE / 2;
const MIN_CLASS: usize = 16;
// Free-list classes: 16, 32, ..., 2048 bytes.
const CLASSES: usize = 8;

struct Page {
    buf: [u8; PAGE_SIZE],
    offset: usize,
}

impl Page {
    fn new() -> Box<Self> {
        Box::new(Self {
            buf: [0; PAGE_SIZE],
            offset: 0,
        })
    }

    fn base(&self) -> usize {
        self.buf.as_ptr() as usize
    }

    fn contains(&self, ptr: *mut u8) -> bool {
        (self.base()..self.base() + PAGE_SIZE).contains(&(ptr as usize))
    }

    fn bump(&mut self, size: usize, align: usize) -> Option<*mut u8> {
        let base = self.base();
        let addr = base.checked_add(self.offset)?;
        let aligned_addr = addr.checked_add(align - 1)? & !(align - 1);
        let end = (aligned_addr - base).checked_add(size)?;
        if end > PAGE_SIZE {
            return None;
        }
        self.offset = end;
        Some(aligned_addr as *mut u8)
    }
}

/// Bump-allocated pages plus recycled blocks. Allocated blocks never move
/// unless the caller asks via `grow`.
struct Arena {
    pages: Vec<Box<Page>>,
    // Pages released by `reset`, reused before asking the system for more.
    spare: Vec<Box<Page>>,
    free_lists: [*mut u8; CLASSES],
    large: Vec<(*mut u8, Layout)>,
    // Sum of the sizes in `large`, so the held-memory peak is constant time to update.
    large_bytes: usize,
    // Upper bound on the free tail of any page but the newest: lets a miss skip the
    // older-page scan. Anything that grows an older tail must raise it.
    older_max_tail: usize,
    // Bytes handed out and not yet freed (block sizes, so slack counts); lets tests see a freed block come back (#369).
    live_bytes: usize,
    // Plain counters for `BORK_ARENA_STATS` (#364); kept across `reset`, so a pooled arena reports all its lives.
    // Block bytes ever requested (a copy made by `grow` counts again, so abandoned buffers show up here).
    allocated_total: usize,
    // Highest `live_bytes` seen.
    peak_live: usize,
    // Highest memory held from the system: pages (spare ones too) plus large blocks.
    peak_footprint: usize,
    #[cfg(test)]
    probes: usize,
    #[cfg(test)]
    free_probes: usize,
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArenaState {
    Alive,
    Destroying,
    Dead,
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    None,
    Arena,
    Borrow,
    Strong,
    Weak,
    /// Adaptive `Ref<T>` handle whose owner is newer than the target (RFC 0008 §5.2): counted like `Strong`.
    Back,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArenaMode {
    DomainRoot,
    Lexical,
    DynamicFree,
    DynamicScoped,
}

pub type DropFn = unsafe extern "C" fn(*mut c_void);

/// Read-only enumeration of the counted handle slots of one registry entry (RFC 0008 §7.1 `trace`): the codegen-emitted
/// glue of an `Enum` calls `bork_trace_ref(sink, slot)` for every handle field of the live variant.
pub type TraceFn = unsafe extern "C" fn(*mut c_void, *mut c_void);

/// Glue kind of a registry entry (RFC 0008 §7.1). The runtime derives `trace` from the kind (`Enum` carries its own
/// glue). `Opaque` entries (`bork_arena_register_drop`) trace nothing, so they can never *hide* a counted lease from the
/// check: the ledger side excludes nothing. `VecRefs` and `Closure` are reserved: `Vec` is built on `Buf`, so it registers
/// `BufRefs`, and a closure's captures are registered one `RefSlot` each (one entry per counted slot).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlueKind {
    Opaque = 0,
    RefSlot = 1,
    BufRefs = 2,
    StrongRoot = 3,
    Observation = 4,
    Enum = 5,
    VecRefs = 6,
    Closure = 7,
}

impl GlueKind {
    /// Registering it can make an existing lease an internal edge of the owner without changing any count (E2, H4).
    fn internalizes(self) -> bool {
        matches!(self, Self::StrongRoot | Self::RefSlot | Self::BufRefs | Self::Enum)
    }

    fn from_raw(raw: u32) -> Self {
        match raw {
            0 => Self::Opaque,
            1 => Self::RefSlot,
            2 => Self::BufRefs,
            3 => Self::StrongRoot,
            4 => Self::Observation,
            5 => Self::Enum,
            6 => Self::VecRefs,
            7 => Self::Closure,
            _ => panic!("unknown glue kind {raw}"),
        }
    }
}

/// One registry entry. `kind` and `trace` are kept in every build: the collector (RFC 0008 §9.3) enumerates leases
/// through [`crate::trace::for_each_lease`] exactly like the TE+ check does.
pub(crate) struct DropEntry {
    pub(crate) value: *mut c_void,
    pub(crate) drop_fn: DropFn,
    #[cfg_attr(not(feature = "debug-runtime"), allow(dead_code))] // read by the collector from M6b on
    pub(crate) kind: GlueKind,
    #[cfg_attr(not(feature = "debug-runtime"), allow(dead_code))]
    pub(crate) trace: Option<TraceFn>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ArenaId(NonZeroUsize);

/// One `write_usize` and nothing else, which is all that `IdHasher` takes. Equal ids are equal numbers, so they hash alike.
impl std::hash::Hash for ArenaId {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        // A lookup in any map keyed by an arena hashes the key once, wherever it is written.
        #[cfg(test)]
        tests_hooks::HASHES.set(tests_hooks::HASHES.get() + 1);
        state.write_usize(self.as_usize());
    }
}

impl ArenaId {
    fn new(raw: usize) -> Self {
        Self(NonZeroUsize::new(raw).expect("arena id must be non-zero"))
    }

    fn from_token(token: *mut c_void) -> Self {
        assert!(!token.is_null(), "arena handle must not be null");
        Self::new(token.addr())
    }

    fn token(self) -> *mut c_void {
        std::ptr::without_provenance_mut(self.0.get())
    }

    fn as_usize(self) -> usize {
        self.0.get()
    }

    fn as_u64(self) -> u64 {
        self.as_usize() as u64
    }
}

const SMALL_BLOCKS: usize = 4;

#[derive(Clone, Copy)]
struct BlockRef {
    ptr: *mut u8,
    class: u8,
}

impl BlockRef {
    const EMPTY: Self = Self {
        ptr: std::ptr::null_mut(),
        class: 0,
    };
}

struct SmallPayload {
    blocks: [BlockRef; SMALL_BLOCKS],
    live: usize,
    len: u8,
}

impl SmallPayload {
    const fn empty() -> Self {
        Self {
            blocks: [BlockRef::EMPTY; SMALL_BLOCKS],
            live: 0,
            len: 0,
        }
    }

    fn find(&self, ptr: *mut u8) -> Option<usize> {
        (0..self.len as usize).find(|&i| self.blocks[i].ptr == ptr)
    }

    fn push(&mut self, ptr: *mut u8, class: u8) {
        let len = self.len as usize;
        debug_assert!(len < SMALL_BLOCKS, "SmallPayload overflow");
        self.blocks[len] = BlockRef { ptr, class };
        self.len += 1;
    }

    fn remove_at(&mut self, idx: usize) -> BlockRef {
        let last = self.len as usize - 1;
        let removed = self.blocks[idx];
        self.blocks[idx] = self.blocks[last];
        self.blocks[last] = BlockRef::EMPTY;
        self.len -= 1;
        removed
    }
}

struct Payload {
    small: SmallPayload,
    paged: Option<Box<Arena>>,
    drops: Vec<DropEntry>,
}

impl Payload {
    fn empty() -> Self {
        Self {
            small: SmallPayload::empty(),
            paged: None,
            drops: Vec::new(),
        }
    }

    fn with_paged(arena: Box<Arena>) -> Self {
        Self {
            small: SmallPayload::empty(),
            paged: Some(arena),
            drops: Vec::new(),
        }
    }

    fn new_dynamic(pool: &mut ArenaPool) -> Self {
        if pool.force_paged {
            pool.dynamic_paged += 1;
            Self::with_paged(pool.acquire())
        } else {
            pool.dynamic_small += 1;
            Self::empty()
        }
    }

    fn live_bytes(&self) -> usize {
        self.small.live + self.paged.as_deref().map_or(0, |a| a.live_bytes)
    }

    fn promote(&mut self, pool: &mut ArenaPool) {
        debug_assert!(self.paged.is_none(), "arena is already Paged");
        debug_assert!(pool.dynamic_small > 0, "promoted arena was not counted as dynamic_small");
        pool.dynamic_small -= 1;
        pool.dynamic_paged += 1;
        self.paged = Some(pool.acquire());
    }

    fn note_small_alloc(
        small: &mut SmallPayload,
        pool: &mut ArenaPool,
        live_delta: usize,
        allocated_add: usize,
    ) {
        small.live += live_delta;
        pool.small_live += live_delta;
        pool.small_allocated += allocated_add;
        pool.small_peak_live = pool.small_peak_live.max(pool.small_live);
    }

    fn note_small_free(small: &mut SmallPayload, pool: &mut ArenaPool, logical: usize) {
        debug_assert!(small.live >= logical, "small live underflow");
        debug_assert!(pool.small_live >= logical, "pool small_live underflow");
        small.live -= logical;
        pool.small_live -= logical;
    }

    fn alloc(&mut self, pool: &mut ArenaPool, size: usize, align: usize) -> *mut u8 {
        assert!(align.is_power_of_two(), "align must be a power of two");
        if let Some(paged) = self.paged.as_mut() {
            return paged.alloc(size, align);
        }
        let Some(class) = small_class(size, align).filter(|_| (self.small.len as usize) < SMALL_BLOCKS) else {
            self.promote(pool);
            return self.paged.as_mut().unwrap().alloc(size, align);
        };
        let ptr = pool.alloc_class_block(class);
        self.small.push(ptr, class as u8);
        let logical = block_size(size);
        Self::note_small_alloc(&mut self.small, pool, logical, logical);
        ptr
    }

    fn free(&mut self, pool: &mut ArenaPool, ptr: *mut u8, size: usize) {
        if size == 0 {
            return;
        }
        if let Some(idx) = self.small.find(ptr) {
            let blk = self.small.remove_at(idx);
            Self::note_small_free(&mut self.small, pool, block_size(size));
            pool.release_class_block(blk.ptr, blk.class as usize);
            return;
        }
        self.paged
            .as_mut()
            .expect("free of a block this arena does not own")
            .free(ptr, size);
    }

    fn grow(&mut self, pool: &mut ArenaPool, ptr: *mut u8, old: usize, new: usize, align: usize) -> *mut u8 {
        assert!(align.is_power_of_two(), "align must be a power of two");
        if new <= old {
            return ptr;
        }
        if let Some(idx) = self.small.find(ptr) {
            let old_blk = self.small.blocks[idx];
            let old_class = old_blk.class as usize;
            let cap = MIN_CLASS << old_class;
            let old_logical = block_size(storage_size(old));
            let new_logical = block_size(new);
            if new_logical <= cap && (ptr as usize) % align == 0 && small_class(new, align).is_some() {
                let delta = new_logical - old_logical;
                Self::note_small_alloc(&mut self.small, pool, delta, delta);
                return ptr;
            }
            // Replacing one live slot does not increase the slot count, so do not promote for that alone.
            if self.paged.is_none() {
                if let Some(new_class) = small_class(new, align) {
                    let moved = pool.alloc_class_block(new_class);
                    // SAFETY: both blocks are live, distinct and at least `old` bytes.
                    unsafe { std::ptr::copy_nonoverlapping(ptr, moved, old) };
                    self.small.blocks[idx] = BlockRef {
                        ptr: moved,
                        class: new_class as u8,
                    };
                    // Count the full new block in `allocated_bytes` to match Paged's moving grow.
                    Self::note_small_alloc(&mut self.small, pool, new_logical - old_logical, new_logical);
                    pool.release_class_block(old_blk.ptr, old_class);
                    return moved;
                }
                self.promote(pool);
            }
            let moved = self.paged.as_mut().unwrap().alloc(new, align);
            // SAFETY: both blocks are live, distinct and at least `old` bytes.
            unsafe { std::ptr::copy_nonoverlapping(ptr, moved, old) };
            self.small.remove_at(idx);
            Self::note_small_free(&mut self.small, pool, old_logical);
            pool.release_class_block(old_blk.ptr, old_class);
            return moved;
        }
        self.paged
            .as_mut()
            .expect("grow of a block this arena does not own")
            .grow(ptr, old, new, align)
    }

    #[cfg(feature = "debug-runtime")]
    fn debug_page(&self, pool: &ArenaPool, ptr: *mut u8) -> (usize, usize) {
        if let Some(idx) = self.small.find(ptr) {
            let class = self.small.blocks[idx].class as usize;
            return pool.classes[class]
                .as_ref()
                .expect("small block must have class allocator")
                .debug_page(ptr);
        }
        self.paged
            .as_ref()
            .expect("allocation must belong to an arena page or large block")
            .debug_page(ptr)
    }

    #[cfg(feature = "debug-runtime")]
    fn debug_pages(&self, out: &mut Vec<(usize, usize, usize)>) {
        for i in 0..self.small.len as usize {
            let blk = self.small.blocks[i];
            let cap = MIN_CLASS << (blk.class as usize);
            let used = debug::diag::live_size(blk.ptr as usize).unwrap_or(0).min(cap);
            out.push((blk.ptr as usize, used, cap));
        }
        if let Some(paged) = self.paged.as_deref() {
            paged.debug_pages(out);
        }
    }
}

struct ArenaControl {
    arena_id: ArenaId,
    parent: Option<ArenaId>,
    depth: usize,
    strong_count: usize,
    weak_count: usize,
    live_scoped_children: usize,
    payload: Option<Box<Payload>>,
    state: ArenaState,
    mode: ArenaMode,
    /// Drops ran but scoped children are still live; the last one re-queues Finalize.
    awaiting_children: bool,
    /// Upper bound on the counted leases from D onto this arena (RFC 0008 §9.7). Too high only costs a pruned candidate;
    /// too low would leak a dead cycle.
    internal_max: InternalMax,
}

/// `u32::MAX` means "unknown" and is never left again: a count that was lost once cannot be rebuilt from later changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InternalMax(u32);

impl InternalMax {
    const ZERO: Self = Self(0);
    pub(crate) const UNKNOWN: Self = Self(u32::MAX);

    /// The bound, unless unknown.
    pub(crate) fn get(self) -> Option<usize> {
        (self != Self::UNKNOWN).then_some(self.0 as usize)
    }

    fn add(&mut self) {
        self.0 = self.0.saturating_add(1);
    }

    /// Removes a lease that was counted. At zero one was not, so the bound cannot be trusted any more.
    fn sub(&mut self) {
        if *self != Self::UNKNOWN {
            self.0 = self.0.checked_sub(1).unwrap_or(u32::MAX);
        }
    }
}

impl ArenaControl {
    fn drops(&self) -> &[DropEntry] {
        self.payload.as_deref().map_or(&[], |p| &p.drops)
    }

    fn drops_mut(&mut self) -> &mut Vec<DropEntry> {
        &mut self.payload.as_mut().expect("arena has no payload").drops
    }
}

/// Bytes allocated for `size`: `debug-runtime` reserves at least 1 byte so zero-sized objects stay distinct.
fn storage_size(size: usize) -> usize {
    if cfg!(feature = "debug-runtime") { size.max(1) } else { size }
}

/// Page blocks are at least `MIN_CLASS` bytes, so every freed block can join a free list.
/// Callers keep passing the requested size; `free`, `grow` and `rewind_if_last` round it too.
fn block_size(size: usize) -> usize {
    if size == 0 {
        0
    } else {
        size.max(MIN_CLASS)
    }
}

fn ceil_class(size: usize) -> usize {
    size.max(MIN_CLASS).next_power_of_two().trailing_zeros() as usize
        - MIN_CLASS.trailing_zeros() as usize
}

fn floor_class(size: usize) -> usize {
    (size.ilog2() as usize - MIN_CLASS.trailing_zeros() as usize).min(CLASSES - 1)
}

fn small_class(size: usize, align: usize) -> Option<usize> {
    let need = block_size(size).max(align);
    if need > LARGE_THRESHOLD {
        return None;
    }
    Some(ceil_class(need))
}

impl Arena {
    fn new() -> Self {
        Self {
            pages: vec![Page::new()],
            spare: Vec::new(),
            free_lists: [std::ptr::null_mut(); CLASSES],
            large: Vec::new(),
            large_bytes: 0,
            older_max_tail: 0,
            live_bytes: 0,
            allocated_total: 0,
            peak_live: 0,
            peak_footprint: PAGE_SIZE,
            #[cfg(test)]
            probes: 0,
            #[cfg(test)]
            free_probes: 0,
        }
    }

    /// Allocates a single block of `MIN_CLASS << class` bytes aligned to its full
    /// capacity. Never scans older pages or skips misaligned free-list entries.
    // ponytail: Box<Page> is only 16-byte aligned, so class 1024/2048 can waste up to 1 block per page;
    // switch to page-aligned ClassBuf only if memory budget requires it.
    fn alloc_class_block(&mut self, class: usize) -> *mut u8 {
        let cap = MIN_CLASS << class;
        self.live_bytes += cap;
        let ptr = if let Some(p) = self.take_free_block(cap, cap) {
            p
        } else {
            let last = self.pages.len() - 1;
            #[cfg(test)]
            {
                self.probes += 1;
            }
            if let Some(p) = self.pages[last].bump(cap, cap) {
                p
            } else {
                let mut page = Page::new();
                let p = page
                    .bump(cap, cap)
                    .expect("fresh page must fit any class block");
                self.pages.push(page);
                self.note_footprint();
                p
            }
        };
        debug_assert_eq!(ptr as usize % cap, 0);
        debug_assert!(self.large.is_empty());
        ptr
    }

    fn alloc(&mut self, size: usize, align: usize) -> *mut u8 {
        assert!(align.is_power_of_two(), "align must be a power of two");
        self.live_bytes += block_size(size);
        self.allocated_total += block_size(size);
        self.peak_live = self.peak_live.max(self.live_bytes);
        if size > LARGE_THRESHOLD {
            return self.alloc_large(size, align);
        }
        let size = block_size(size);
        if size > 0 {
            if let Some(ptr) = self.take_free_block(size, align) {
                return ptr;
            }
        }
        match self.bump_alloc(size, align) {
            Some(ptr) => ptr,
            // The alignment is too large for a page.
            None => self.alloc_large(size, align),
        }
    }

    /// Pops the first block of the size class that fits `size` and is aligned.
    /// The block may be larger than `size`; its slack is not tracked.
    fn take_free_block(&mut self, size: usize, align: usize) -> Option<*mut u8> {
        let mut link: *mut *mut u8 = &mut self.free_lists[ceil_class(size)];
        // SAFETY: every list node is a free block that stores its next pointer
        // in its first bytes, and `link` points at the list head or such a node.
        unsafe {
            loop {
                let block = link.read_unaligned();
                if block.is_null() {
                    return None;
                }
                #[cfg(test)]
                {
                    self.free_probes += 1;
                }
                let next = block.cast::<*mut u8>().read_unaligned();
                if block as usize % align == 0 {
                    link.write_unaligned(next);
                    return Some(block);
                }
                link = block.cast();
            }
        }
    }

    /// Bumps in the newest page, then in the tails of older pages, then in a new
    /// page. `None` means the alignment cannot be met inside a page.
    fn bump_alloc(&mut self, size: usize, align: usize) -> Option<*mut u8> {
        let last = self.pages.len() - 1;
        #[cfg(test)]
        {
            self.probes += 1;
        }
        if let Some(ptr) = self.pages[last].bump(size, align) {
            return Some(ptr);
        }
        // Tails of older pages stay usable after a miss, unless none can hold `size`.
        // shortcut: a hit still scans from page 0; add a first-fit cursor if that shows up.
        if size <= self.older_max_tail {
            let mut max_tail = 0;
            for page in &mut self.pages[..last] {
                #[cfg(test)]
                {
                    self.probes += 1;
                }
                if let Some(ptr) = page.bump(size, align) {
                    return Some(ptr);
                }
                max_tail = max_tail.max(PAGE_SIZE - page.offset);
            }
            self.older_max_tail = max_tail;
        }
        let mut page = self.spare.pop().unwrap_or_else(Page::new);
        let ptr = page.bump(size, align);
        if ptr.is_some() {
            let prev_tail = PAGE_SIZE - self.pages[last].offset;
            self.older_max_tail = self.older_max_tail.max(prev_tail);
            self.pages.push(page);
            self.note_footprint();
        } else {
            self.spare.push(page);
        }
        ptr
    }

    fn note_footprint(&mut self) {
        let held = (self.pages.len() + self.spare.len()) * PAGE_SIZE + self.large_bytes;
        self.peak_footprint = self.peak_footprint.max(held);
    }

    fn alloc_large(&mut self, size: usize, align: usize) -> *mut u8 {
        // `max(1)`: a size-0 request with a page-exceeding align lands here and must not become a zero-size layout.
        let layout =
            Layout::from_size_align(size.max(1).next_multiple_of(PAGE_SIZE), align.max(MIN_CLASS))
                .expect("invalid large allocation layout");
        // SAFETY: layout has non-zero size.
        let ptr = unsafe { std::alloc::alloc(layout) };
        if ptr.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        self.large.push((ptr, layout));
        self.large_bytes += layout.size();
        self.note_footprint();
        ptr
    }

    fn owns(&self, ptr: *mut u8) -> bool {
        self.large.iter().any(|(p, _)| *p == ptr) || self.pages.iter().any(|p| p.contains(ptr))
    }

    /// If the block is the newest one on its page (it ends where the bump offset
    /// is), moves the offset back to its start so the space becomes page tail again.
    fn rewind_if_last(&mut self, ptr: *mut u8, size: usize) -> bool {
        let Some(page) = self.pages.iter_mut().find(|p| p.contains(ptr)) else {
            return false;
        };
        let start = ptr as usize - page.base();
        if start + block_size(size) != page.offset {
            return false;
        }
        page.offset = start;
        self.older_max_tail = PAGE_SIZE;
        true
    }

    /// Pushes `ptr` onto the free list of `class`.
    fn push_free(&mut self, ptr: *mut u8, class: usize) {
        // SAFETY: page blocks are at least MIN_CLASS bytes, enough for a pointer.
        unsafe {
            ptr.cast::<*mut u8>()
                .write_unaligned(self.free_lists[class])
        };
        self.free_lists[class] = ptr;
    }

    /// Returns a block of a class allocator directly to its free list without scanning pages or `large`.
    fn release_class_block(&mut self, ptr: *mut u8, cap: usize) {
        debug_assert!(
            cap >= MIN_CLASS && cap <= LARGE_THRESHOLD && cap.is_power_of_two(),
            "invalid class block capacity {cap}"
        );
        debug_assert!(self.live_bytes >= cap, "release of more bytes than the class allocator has live");
        self.live_bytes -= cap;
        self.push_free(ptr, floor_class(cap));
    }

    /// Returns a block of `size` bytes obtained from this arena for reuse.
    /// `size` must be what the block was allocated or last grown to.
    fn free(&mut self, ptr: *mut u8, size: usize) {
        if size == 0 {
            return;
        }
        let size = block_size(size);
        debug_assert!(self.owns(ptr), "free of a block this arena does not own");
        debug_assert!(self.live_bytes >= size, "free of more bytes than the arena has live");
        self.live_bytes = self.live_bytes.saturating_sub(size);
        // Membership, not size, picks the container: blocks grown in place or
        // over-aligned ones do not match their size class.
        if let Some(i) = self.large.iter().position(|(p, _)| *p == ptr) {
            let (p, layout) = self.large.swap_remove(i);
            self.large_bytes -= layout.size();
            // SAFETY: p/layout come from alloc_large.
            unsafe { std::alloc::dealloc(p, layout) };
            return;
        }
        if self.rewind_if_last(ptr, size) {
            return;
        }
        self.push_free(ptr, floor_class(size));
    }

    /// Resizes a block, in place when it is the last one on its page and still
    /// meets `align`. Otherwise the block moves: callers must not keep the old address.
    fn grow(&mut self, ptr: *mut u8, old: usize, new: usize, align: usize) -> *mut u8 {
        assert!(align.is_power_of_two(), "align must be a power of two");
        if new <= old {
            return ptr;
        }
        debug_assert!(self.owns(ptr), "grow of a block this arena does not own");
        if let Some(i) = self.large.iter().position(|(p, _)| *p == ptr) {
            let (_, layout) = self.large[i];
            let delta = block_size(new) - block_size(storage_size(old));
            let (grown, allocated_add) = if align <= layout.align() {
                let new_size = new.next_multiple_of(PAGE_SIZE);
                // SAFETY: ptr/layout come from alloc_large and align fits the existing layout.
                let grown = unsafe { std::alloc::realloc(ptr, layout, new_size) };
                if grown.is_null() {
                    std::alloc::handle_alloc_error(layout);
                }
                let new_layout = Layout::from_size_align(new_size, layout.align()).unwrap();
                self.large[i] = (grown, new_layout);
                self.large_bytes = self.large_bytes - layout.size() + new_layout.size();
                self.note_footprint();
                // realloc extends in place or moves internally; keep delta accounting here.
                (grown, delta)
            } else {
                // Increasing alignment cannot rely on realloc keeping the stricter alignment.
                let moved = self.alloc_large(new, align);
                // SAFETY: both blocks are live, distinct and at least `old` bytes.
                unsafe { std::ptr::copy_nonoverlapping(ptr, moved, old) };
                let (_, old_layout) = self.large.swap_remove(i);
                self.large_bytes -= old_layout.size();
                // SAFETY: ptr/old_layout come from alloc_large.
                unsafe { std::alloc::dealloc(ptr, old_layout) };
                (moved, block_size(new))
            };
            self.live_bytes += delta;
            self.allocated_total += allocated_add;
            self.peak_live = self.peak_live.max(self.live_bytes);
            return grown;
        }
        if ptr as usize % align == 0 {
            if let Some(page) = self.pages.iter_mut().find(|p| p.contains(ptr)) {
                let start = ptr as usize - page.base();
                let (old_end, new_end) = (
                    start + block_size(storage_size(old)),
                    start + block_size(new),
                );
                if old_end == page.offset && new_end <= PAGE_SIZE {
                    page.offset = new_end;
                    self.older_max_tail = PAGE_SIZE;
                    self.live_bytes += new_end - old_end;
                    self.allocated_total += new_end - old_end;
                    self.peak_live = self.peak_live.max(self.live_bytes);
                    return ptr;
                }
            }
        }
        let peak_before = self.peak_live;
        let moved = self.alloc(new, align);
        // SAFETY: both blocks are live, distinct and at least `old` bytes.
        unsafe { std::ptr::copy_nonoverlapping(ptr, moved, old) };
        self.free(ptr, storage_size(old));
        // Keep peak_live aligned with Small/Large moving grow (logical peak, not transient old + new).
        self.peak_live = peak_before.max(self.live_bytes);
        moved
    }

    /// Keeps the first page so recycled arenas start with the same address.
    fn reset(&mut self) {
        self.pages[0].offset = 0;
        self.older_max_tail = 0;
        self.live_bytes = 0;
        for mut page in self.pages.drain(1..) {
            page.offset = 0;
            if self.spare.len() < MAX_SPARE_PAGES {
                self.spare.push(page);
            }
        }
        self.free_lists = [std::ptr::null_mut(); CLASSES];
        self.large_bytes = 0;
        for (p, layout) in self.large.drain(..) {
            // SAFETY: p/layout come from alloc_large.
            unsafe { std::alloc::dealloc(p, layout) };
        }
    }

    #[cfg(feature = "debug-runtime")]
    fn debug_page(&self, ptr: *mut u8) -> (usize, usize) {
        if let Some(page) = self.pages.last().filter(|page| page.contains(ptr)) {
            return (page.base(), PAGE_SIZE);
        }
        if let Some((base, layout)) = self.large.iter().rev().find(|(base, layout)| {
            (*base as usize..*base as usize + layout.size()).contains(&(ptr as usize))
        }) {
            return (*base as usize, layout.size());
        }
        let page = self
            .pages
            .iter()
            .rev()
            .find(|page| page.contains(ptr))
            .expect("allocation must belong to an arena page or large block");
        (page.base(), PAGE_SIZE)
    }

    #[cfg(feature = "debug-runtime")]
    fn debug_pages(&self, out: &mut Vec<(usize, usize, usize)>) {
        out.extend(self.pages.iter().map(|p| (p.base(), p.offset, PAGE_SIZE)));
        out.extend(
            self.large
                .iter()
                .map(|(p, l)| (*p as usize, l.size(), l.size())),
        );
    }
}

impl Drop for Arena {
    fn drop(&mut self) {
        self.reset();
    }
}

#[cfg(test)]
thread_local! {
    static FORCE_PAGED_OVERRIDE: Cell<Option<bool>> = const { Cell::new(None) };
}

fn force_paged_from_env() -> bool {
    #[cfg(test)]
    if let Some(v) = FORCE_PAGED_OVERRIDE.get() {
        return v;
    }
    std::env::var_os("BORK_ARENA_PAGED").is_some()
}

struct ArenaPool {
    free: Vec<Box<Arena>>,
    /// Backing class pages stay retained for the lifetime of the domain (reclaimed only on drop).
    classes: [Option<Arena>; CLASSES],
    small_live: usize,
    small_peak_live: usize,
    small_allocated: usize,
    /// Dynamic arenas created that stayed Small vs started or promoted to Paged (excludes lexical/DomainRoot).
    dynamic_small: usize,
    dynamic_paged: usize,
    force_paged: bool,
}

impl ArenaPool {
    fn new(force_paged: bool) -> Self {
        Self {
            free: Vec::new(),
            classes: std::array::from_fn(|_| None),
            small_live: 0,
            small_peak_live: 0,
            small_allocated: 0,
            dynamic_small: 0,
            dynamic_paged: 0,
            force_paged,
        }
    }

    fn acquire(&mut self) -> Box<Arena> {
        self.free.pop().unwrap_or_else(|| Box::new(Arena::new()))
    }

    fn release(&mut self, mut arena: Box<Arena>) {
        arena.reset();
        self.free.push(arena);
    }

    fn alloc_class_block(&mut self, class: usize) -> *mut u8 {
        self.classes[class]
            .get_or_insert_with(Arena::new)
            .alloc_class_block(class)
    }

    fn release_class_block(&mut self, ptr: *mut u8, class: usize) {
        let cap = MIN_CLASS << class;
        self.classes[class]
            .as_mut()
            .expect("small block returned to uninitialized class")
            .release_class_block(ptr, cap);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ArenaStats {
    arenas: usize,
    allocated_bytes: usize,
    peak_live_bytes: usize,
    peak_footprint_bytes: usize,
    peak_controls: usize,
    controls_capacity: usize,
    peak_controls_capacity: usize,
    live_payloads: usize,
    peak_payloads: usize,
    class_reserved_bytes: usize,
    class_live_bytes: usize,
    drop_capacity_bytes: usize,
    peak_drop_capacity_bytes: usize,
    meta_bytes: usize,
    dynamic_small: usize,
    dynamic_paged: usize,
    adaptive_backward: u64,
    hidden_backward: u64,
    force_paged: bool,
}

fn arena_dynamic_meta(a: &Arena) -> usize {
    a.pages.capacity() * std::mem::size_of::<Box<Page>>()
        + a.spare.capacity() * std::mem::size_of::<Box<Page>>()
        + a.large.capacity() * std::mem::size_of::<(*mut u8, Layout)>()
        + (a.pages.len() + a.spare.len()) * (std::mem::size_of::<Page>() - PAGE_SIZE)
}

struct RuntimeState {
    pool: ArenaPool,
    next_arena_id: usize,
    controls: IdMap<ArenaControl>,
    peak_controls: usize,
    peak_controls_capacity: usize,
    live_payloads: usize,
    peak_payloads: usize,
    drop_capacity_bytes: usize,
    peak_drop_capacity_bytes: usize,
    /// RFC 0008 §7.2: set once a counted backward lease exists; never cleared.
    backward_seen: bool,
    /// RFC 0008 §7.3, §13: backward lease counters reported in both Off and GC-enabled modes.
    adaptive_backward: u64,
    hidden_backward: u64,
    /// Active collection policy (RFC 0008 §9.1-§9.4); lazily initialised when the backward gate opens.
    policy: policy::ActivePolicy,
    /// Effective collector configuration of this domain, fixed at construction (#438).
    config: gc_config::GcConfig,
    /// Trigger state for pressure, progress and active drain scheduling (#394).
    trigger: collector::Trigger,
    /// Identity of this domain iff it owns collection (see `collector`); fixed at construction.
    domain: Option<u64>,
    /// The last lease `store` counted in `internal_max`, as (owner, slot, target). A fresh slot is stored and then
    /// registered; the registration must not count the same lease again (§9.7). (0, 0, 0) is none.
    last_edge: (usize, usize, usize),
    /// Where an edge onto a candidate may be found (§9.7). A guess: nothing keeps it current, `prune` checks it.
    owner_hint: policy::OwnerHint,
    /// Analysis-work counters are a diagnostic (#498): counted only when something will report them.
    count_work: bool,
}

impl RuntimeState {
    /// Counts the leases `entry` makes edges of `owner` (in D), except the one `store` has just counted.
    ///
    /// # Safety
    /// `entry.value` is initialized for `entry.kind`.
    #[inline]
    unsafe fn count_registered(&mut self, owner: usize, entry: &DropEntry) {
        let last = std::mem::take(&mut self.last_edge);
        // The common case, a field that was just stored or is empty, without the generic trace.
        if entry.kind == GlueKind::RefSlot {
            // SAFETY: a `RefSlot` entry is an initialized handle.
            match unsafe { crate::refs::counted_edge(entry.value.cast()) } {
                None => return,
                Some((slot, target)) if last == (owner, slot, target) => return,
                Some(_) => {}
            }
        }
        // SAFETY: Guaranteed by the caller.
        unsafe { self.count_traced(owner, last, entry) }
    }

    /// # Safety
    /// As `count_registered`.
    #[inline(never)]
    unsafe fn count_traced(&mut self, owner: usize, last: (usize, usize, usize), entry: &DropEntry) {
        let (mut scratch, controls) = (Vec::new(), &mut self.controls);
        // SAFETY: Guaranteed by the caller.
        unsafe {
            crate::trace::for_each_lease(entry, &mut scratch, &mut |lease| {
                let target = match lease {
                    crate::trace::Lease::Handle { slot, target } if last == (owner, slot, target) => return,
                    crate::trace::Lease::Handle { target, .. } | crate::trace::Lease::Root { target } => target,
                };
                if let Some(c) = std::num::NonZeroUsize::new(target).and_then(|t| controls.get_mut(&ArenaId(t))) {
                    c.internal_max.add();
                }
            });
        }
    }

    /// Sets `backward_seen` and, on the first flip, backfills the policy's membership with the arenas that already exist and publishes the work this seeds
    /// (E3, Policy T).
    fn open_gate(&mut self) {
        if !self.backward_seen {
            self.backward_seen = true;
            if self.domain.is_some() {
                epoch::activate(self.count_work, self.config.timing);
            }
            let accepted = policy::CyclePolicy::on_gate_open(&mut self.policy, &self.controls);
            if accepted && self.config.mode != gc_config::GcMode::Off {
                let has_pending = policy::CyclePolicy::has_pending(&self.policy);
                self.trigger.note_event(has_pending, self.config.timing);
            }
            collector::sync_pending_of(self);
        }
    }

    fn note_drop_capacity_change(&mut self, before: usize, after: usize) {
        let entry = std::mem::size_of::<DropEntry>();
        if after >= before {
            self.drop_capacity_bytes += (after - before) * entry;
        } else {
            self.drop_capacity_bytes = self.drop_capacity_bytes.saturating_sub((before - after) * entry);
        }
        self.peak_drop_capacity_bytes = self.peak_drop_capacity_bytes.max(self.drop_capacity_bytes);
    }

    fn stats_snapshot(&self) -> ArenaStats {
        let paged_iter = self.pool.free.iter().map(|a| &**a).chain(
            self.controls
                .values()
                .filter_map(|c| c.payload.as_deref().and_then(|p| p.paged.as_deref())),
        );
        let mut arenas = 0usize;
        let mut allocated_bytes = self.pool.small_allocated;
        let mut peak_live_bytes = self.pool.small_peak_live;
        let mut peak_footprint_bytes = 0usize;
        let mut paged_allocator_metadata = 0usize;
        for a in paged_iter {
            arenas += 1;
            allocated_bytes += a.allocated_total;
            peak_live_bytes += a.peak_live;
            peak_footprint_bytes += a.peak_footprint;
            paged_allocator_metadata += std::mem::size_of::<Arena>() + arena_dynamic_meta(a);
        }

        let mut class_reserved_bytes = 0usize;
        let mut class_live_bytes = 0usize;
        let mut class_allocator_metadata = 0usize;
        for a in self.pool.classes.iter().filter_map(|c| c.as_ref()) {
            class_reserved_bytes += a.peak_footprint;
            class_live_bytes += a.live_bytes;
            peak_footprint_bytes += a.peak_footprint;
            class_allocator_metadata += arena_dynamic_meta(a);
        }

        let controls_capacity = self.controls.capacity();
        // Approximation: 1 hashbrown control byte per slot plus key/value inline storage.
        let estimated_hashmap_bytes = controls_capacity
            * (std::mem::size_of::<ArenaId>() + std::mem::size_of::<ArenaControl>() + 1);
        let arena_pool_metadata = self.pool.free.capacity() * std::mem::size_of::<Box<Arena>>();
        let meta_bytes = estimated_hashmap_bytes
            + self.live_payloads * std::mem::size_of::<Payload>()
            + self.drop_capacity_bytes
            + paged_allocator_metadata
            + class_allocator_metadata
            + arena_pool_metadata;

        ArenaStats {
            arenas,
            allocated_bytes,
            peak_live_bytes,
            peak_footprint_bytes,
            peak_controls: self.peak_controls,
            controls_capacity,
            peak_controls_capacity: self.peak_controls_capacity,
            live_payloads: self.live_payloads,
            peak_payloads: self.peak_payloads,
            class_reserved_bytes,
            class_live_bytes,
            drop_capacity_bytes: self.drop_capacity_bytes,
            peak_drop_capacity_bytes: self.peak_drop_capacity_bytes,
            meta_bytes,
            dynamic_small: self.pool.dynamic_small,
            dynamic_paged: self.pool.dynamic_paged,
            adaptive_backward: self.adaptive_backward,
            hidden_backward: self.hidden_backward,
            force_paged: self.pool.force_paged,
        }
    }

    /// `BORK_ARENA_STATS=1`: prints arena byte and metadata lines on stderr when the runtime goes away.
    fn report_stats(&self) {
        if std::env::var_os("BORK_ARENA_STATS").is_none() {
            return;
        }
        let s = self.stats_snapshot();
        eprintln!(
            "bork arena stats: arenas={} allocated_bytes={} peak_live_bytes={} peak_footprint_bytes={}",
            s.arenas, s.allocated_bytes, s.peak_live_bytes, s.peak_footprint_bytes
        );
        eprintln!(
            "bork arena meta: peak_controls={} controls_capacity={} peak_controls_capacity={} live_payloads={} peak_payloads={} class_reserved_bytes={} class_live_bytes={} drop_capacity_bytes={} peak_drop_capacity_bytes={} meta_bytes={} dynamic_small={} dynamic_paged={} adaptive_backward={} hidden_backward={} allocator={}",
            s.peak_controls,
            s.controls_capacity,
            s.peak_controls_capacity,
            s.live_payloads,
            s.peak_payloads,
            s.class_reserved_bytes,
            s.class_live_bytes,
            s.drop_capacity_bytes,
            s.peak_drop_capacity_bytes,
            s.meta_bytes,
            s.dynamic_small,
            s.dynamic_paged,
            s.adaptive_backward,
            s.hidden_backward,
            if s.force_paged { "paged" } else { "small" }
        );
        if self.config.mode != gc_config::GcMode::Off {
            let c = collector::stats();
            eprintln!(
                "bork gc stats: polls={} counted_polls={} blocked={} skipped={} deferred={} activations={} collections={} arenas_destroyed={} backward_seen={} cause_forced={} cause_eager={} cause_active={} cause_pressure={} cause_pressure_empty={} mode={} k={} work={} timing={}",
                c.polls,
                c.counted_polls,
                c.blocked,
                c.skipped,
                c.deferred,
                c.activations,
                c.collections,
                c.arenas_destroyed,
                u8::from(self.backward_seen),
                c.cause_forced,
                c.cause_eager,
                c.cause_active,
                c.cause_pressure,
                c.cause_pressure_empty,
                self.config.mode.as_str(),
                self.config.k,
                self.config.work_threshold,
                u8::from(self.config.timing)
            );
            if self.config.timing {
                let t = collector::timing_summary();
                let status = if t.samples_overflow {
                    "INCOMPLETE(timing_samples)"
                } else {
                    "ok"
                };
                eprintln!(
                    "bork gc timing: status={} analysis_ns={} destroy_ns={} reclaim_ns={} pause_p50_ns={} pause_p95_ns={} pause_p99_ns={} pause_max_ns={} pause_n={} pause_samples_bytes={} gen_age_sp_max={} gen_age_sp_mean={} gen_age_ns_max={} gen_n={} rlat_sp={} rlat_ns={} prev_left_pending={} first_gen_events={} first_destroyed={} coll_before_first_destroy={} samples_total={} samples_recorded={} samples_dropped={} distinct_samples={} samples_overflow={}",
                    status,
                    t.analysis_ns,
                    t.destroy_ns,
                    t.reclaim_ns,
                    collector::fmt_opt_u64(t.pause_p50_ns),
                    collector::fmt_opt_u64(t.pause_p95_ns),
                    collector::fmt_opt_u64(t.pause_p99_ns),
                    collector::fmt_opt_u64(t.pause_max_ns),
                    t.pause_n,
                    t.pause_samples_bytes,
                    collector::fmt_opt_u64(t.gen_age_sp_max),
                    collector::fmt_opt_f64(t.gen_age_sp_mean),
                    collector::fmt_opt_u64(t.gen_age_ns_max),
                    t.gen_n,
                    collector::fmt_opt_u64(t.rlat_sp),
                    collector::fmt_opt_u64(t.rlat_ns),
                    t.prev_left_pending,
                    t.first_gen_events,
                    t.first_destroyed,
                    t.coll_before_first_destroy,
                    t.samples_total,
                    t.pause_n,
                    t.samples_dropped,
                    t.distinct_samples,
                    u8::from(t.samples_overflow)
                );
            }
            self.report_work(&mut std::io::stderr().lock(), "exit");
        }
    }

    /// Cumulative `bork gc work:` (and, with timing, `bork gc timing-work:`) lines, one per analysis kind.
    fn report_work(&self, out: &mut impl std::io::Write, at: &str) {
        if self.config.mode == gc_config::GcMode::Off {
            return;
        }
        let _ = writeln!(out, "{}", epoch::report_line(at));
        if self.config.mode.is_r() {
            let _ = writeln!(out, "{}", collector::memo_line(at, self.config.timing));
            let _ = writeln!(out, "{}", collector::prune_line(at, self.config.timing));
        }
        let pending = u8::from(policy::CyclePolicy::has_pending(&self.policy));
        for (kind, w) in collector::WORK_KINDS.iter().zip(collector::work_totals()) {
            let status = if w.overflowed() { "INCOMPLETE(work_counter_overflow)" } else { "ok" };
            let _ = writeln!(
                out,
                "bork gc work: at={at} kind={kind} pending={pending} status={status} analyses={} empty_analyzed_sets={} no_garbage_analyses={} seeds={} members={} edges={} registry_entries={} visited_slots={} enum_entries={}",
                w.analyses,
                w.empty_analyzed_sets,
                w.no_garbage_analyses,
                w.seeds,
                w.members,
                w.edges,
                w.registry_entries,
                w.visited_slots,
                w.enum_entries
            );
        }
        if self.config.timing {
            let (work, capped) = collector::timing_work();
            let status = if capped { "INCOMPLETE(group_identities)" } else { "ok" };
            for (kind, w) in collector::WORK_KINDS.iter().zip(work) {
                let _ = writeln!(
                    out,
                    "bork gc timing-work: at={at} kind={kind} status={status} analysis_ns={} destroy_ns={} empty_sets={} new_set_observations={} revisited_sets={} revisited_members={} revisited_edges={} unidentified_sets={}",
                    w.analysis_ns,
                    w.destroy_ns,
                    w.empty_sets,
                    w.new_set_observations,
                    w.revisited_sets,
                    w.revisited_members,
                    w.revisited_edges,
                    w.unidentified_sets
                );
            }
        }
    }

    fn memory_snapshot(&self, marker: i64) {
        let mut class_pages = 0usize;
        let mut class_live_bytes = 0usize;
        let mut allocated_bytes = self.pool.small_allocated;
        for a in self.pool.classes.iter().filter_map(|c| c.as_ref()) {
            class_pages += a.pages.len() + a.spare.len();
            class_live_bytes += a.live_bytes;
        }
        let mut paged_active_pages = 0usize;
        let mut paged_spare_pages = 0usize;
        let mut large_bytes = 0usize;
        let mut live_dynamic_arenas = 0usize;
        let mut live_dynamic_bytes = 0usize;
        for a in &self.pool.free {
            paged_spare_pages += a.pages.len() + a.spare.len();
            large_bytes += a.large_bytes;
            allocated_bytes += a.allocated_total;
        }
        for c in self.controls.values() {
            if let Some(p) = c.payload.as_deref() {
                let is_dyn_alive = c.state == ArenaState::Alive
                    && matches!(c.mode, ArenaMode::DynamicFree | ArenaMode::DynamicScoped);
                if is_dyn_alive {
                    live_dynamic_arenas += 1;
                    live_dynamic_bytes += p.live_bytes();
                }
                if let Some(a) = p.paged.as_deref() {
                    paged_active_pages += a.pages.len();
                    paged_spare_pages += a.spare.len();
                    large_bytes += a.large_bytes;
                    allocated_bytes += a.allocated_total;
                }
            }
        }
        use std::io::Write;
        let mut stderr = std::io::stderr().lock();
        let _ = writeln!(
            stderr,
            "bork arena snapshot: marker={} class_pages={} paged_active_pages={} paged_spare_pages={} paged_pool_arenas={} large_bytes={} live_dynamic_arenas={} live_dynamic_bytes={} class_live_bytes={} allocated_bytes={} dynamic_small={} dynamic_paged={}",
            marker,
            class_pages,
            paged_active_pages,
            paged_spare_pages,
            self.pool.free.len(),
            large_bytes,
            live_dynamic_arenas,
            live_dynamic_bytes,
            class_live_bytes,
            allocated_bytes,
            self.pool.dynamic_small,
            self.pool.dynamic_paged
        );
        self.report_work(&mut stderr, &marker.to_string());
        let _ = stderr.flush();
    }
}

/// Parses comma-separated `i64` markers (no spaces) from `BORK_ARENA_SNAPSHOT_ON` on first `bork_println_i64`;
/// an invalid value aborts the process on that call.
pub(crate) fn maybe_snapshot(marker: i64) {
    use std::sync::OnceLock;
    static MARKERS: OnceLock<Vec<i64>> = OnceLock::new();
    let markers = MARKERS.get_or_init(|| match std::env::var("BORK_ARENA_SNAPSHOT_ON") {
        Err(std::env::VarError::NotPresent) => Vec::new(),
        Err(std::env::VarError::NotUnicode(_)) => {
            gc_config::fatal("BORK_ARENA_SNAPSHOT_ON: value is not valid unicode")
        }
        Ok(raw) => {
            if raw.is_empty() {
                gc_config::fatal("BORK_ARENA_SNAPSHOT_ON=\"\": expected comma-separated i64 markers");
            }
            raw.split(',')
                .map(|tok| {
                    tok.parse::<i64>().unwrap_or_else(|_| {
                        gc_config::fatal(&format!("BORK_ARENA_SNAPSHOT_ON={raw:?}: invalid marker {tok:?}"))
                    })
                })
                .collect()
        }
    });
    if markers.is_empty() || !markers.contains(&marker) {
        return;
    }
    RUNTIME.with(|r| {
        if let Ok(state) = r.try_borrow() {
            state.memory_snapshot(marker);
        }
    });
}

impl Drop for RuntimeState {
    fn drop(&mut self) {
        self.report_stats();
        #[cfg(feature = "debug-runtime")]
        {
            // Teardown: every arena still Alive (cycles that never reached destruction included) must trace what the
            // ledger holds. Not fatal: a panic in a TLS destructor would abort the process; the counter is kept.
            for (id, c) in self.controls.iter().filter(|(_, c)| c.state == ArenaState::Alive) {
                check_trace(id.as_usize(), c.drops(), false);
            }
            debug::ledger::verify_live(&self.live_strong_counts(), false);
        }
        #[cfg(feature = "debug-runtime")]
        debug::invalidate();
        epoch::deactivate();
        // Last: after this store another domain may own collection and publish its own pending work.
        if let Some(id) = self.domain {
            collector::release_domain(id);
        }
    }
}

impl RuntimeState {
    fn new() -> Self {
        let root_id = ArenaId::new(1);
        let mut controls = IdMap::default();
        controls.insert(
            root_id,
            ArenaControl {
                arena_id: root_id,
                parent: None,
                depth: 0,
                strong_count: 0,
                weak_count: 0,
                live_scoped_children: 0,
                payload: Some(Box::new(Payload::empty())),
                state: ArenaState::Alive,
                mode: ArenaMode::DomainRoot,
                awaiting_children: false,
                internal_max: InternalMax::ZERO,
            },
        );
        let initial_cap = controls.capacity();
        #[cfg(feature = "debug-runtime")]
        debug::ledger::touch(); // registered before RUNTIME's destructor, so it is destroyed after it
        let config = gc_config::config();
        if config.timing {
            collector::touch_timing();
        }
        let domain = collector::claim_domain(config);
        // The same switches that make `report_stats` / `memory_snapshot` print, plus timing.
        let count_work = config.timing
            || std::env::var_os("BORK_ARENA_STATS").is_some()
            || std::env::var_os("BORK_ARENA_SNAPSHOT_ON").is_some();
        Self {
            pool: ArenaPool::new(force_paged_from_env()),
            next_arena_id: 2,
            controls,
            peak_controls: 1,
            peak_controls_capacity: initial_cap,
            live_payloads: 1,
            peak_payloads: 1,
            drop_capacity_bytes: 0,
            peak_drop_capacity_bytes: 0,
            backward_seen: false,
            adaptive_backward: 0,
            hidden_backward: 0,
            policy: policy::ActivePolicy::new(config.mode),
            config,
            trigger: collector::Trigger::new(),
            domain,
            last_edge: (0, 0, 0),
            owner_hint: policy::OwnerHint::default(),
            count_work,
        }
    }

    /// `(id, strong_count)` of every arena still held: the snapshot `ledger::verify_live` checks.
    #[cfg(feature = "debug-runtime")]
    fn live_strong_counts(&self) -> Vec<(usize, usize)> {
        self.controls.iter().map(|(id, c)| (id.as_usize(), c.strong_count)).collect()
    }

    fn next_id(&mut self) -> ArenaId {
        let id = self.next_arena_id;
        self.next_arena_id = id.checked_add(1).expect("arena_id overflow");
        ArenaId::new(id)
    }
}

thread_local! {
    static RUNTIME: RefCell<RuntimeState> = RefCell::new(RuntimeState::new());
}

fn id_from_token(token: *mut c_void) -> ArenaId {
    ArenaId::from_token(token)
}

fn control(controls: &IdMap<ArenaControl>, id: ArenaId) -> &ArenaControl {
    controls.get(&id).unwrap_or_else(|| panic!("unknown arena handle {}", id.as_u64()))
}

fn control_mut(controls: &mut IdMap<ArenaControl>, id: ArenaId) -> &mut ArenaControl {
    controls.get_mut(&id).unwrap_or_else(|| panic!("unknown arena handle {}", id.as_u64()))
}

fn with_control<R>(token: *mut c_void, f: impl FnOnce(&ArenaControl) -> R) -> R {
    let id = id_from_token(token);
    RUNTIME.with(|runtime| {
        let runtime = runtime.borrow();
        let control = runtime
            .controls
            .get(&id)
            .unwrap_or_else(|| panic!("unknown arena handle {}", id.as_u64()));
        f(control)
    })
}

fn with_control_mut<R>(token: *mut c_void, f: impl FnOnce(&mut ArenaControl) -> R) -> R {
    #[cfg(feature = "debug-runtime")]
    let _mutation = debug::Mutation::begin();
    let id = id_from_token(token);
    RUNTIME.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let control = runtime
            .controls
            .get_mut(&id)
            .unwrap_or_else(|| panic!("unknown arena handle {}", id.as_u64()));
        f(control)
    })
}

fn root_token() -> *mut c_void {
    ArenaId::new(1).token()
}

pub(crate) fn is_dynamic_arena(arena: *mut c_void) -> bool {
    with_control(arena, |control| policy::is_dynamic(control.mode))
}

pub(crate) fn state_of(arena: *mut c_void) -> ArenaState {
    with_control(arena, |control| control.state)
}

#[cfg(test)]
pub(crate) fn control_count() -> usize {
    RUNTIME.with(|runtime| runtime.borrow().controls.len())
}

pub(crate) fn weak_count_of(arena: *mut c_void) -> usize {
    with_control(arena, |control| control.weak_count)
}

fn add_weak(control: &mut ArenaControl) {
    control.weak_count = control
        .weak_count
        .checked_add(1)
        .expect("arena weak_count overflow");
}

fn add_weak_target(control: &mut ArenaControl) {
    assert!(policy::is_dynamic(control.mode), "weak reference target must be dynamic");
    assert_eq!(control.state, ArenaState::Alive);
    add_weak(control);
}

pub(crate) fn retain_weak_internal(arena: *mut c_void) {
    if arena.is_null() {
        return;
    }
    with_control_mut(arena, add_weak);
}

fn free_control(id: ArenaId) {
    // Iterative: freeing a control may drop the last weak lease on its (Dead) parent.
    let mut next = Some(id);
    while let Some(id) = next {
        #[cfg(feature = "debug-runtime")]
        let _mutation = debug::Mutation::begin();
        let parent = RUNTIME.with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            let control = runtime
                .controls
                .remove(&id)
                .unwrap_or_else(|| panic!("unknown arena handle {}", id.as_u64()));
            assert_ne!(
                control.mode,
                ArenaMode::DomainRoot,
                "cannot free domain root"
            );
            assert_eq!(control.state, ArenaState::Dead, "arena is not Dead");
            assert_eq!(control.weak_count, 0, "arena still has weak leases");
            control.parent
        });
        next = parent.and_then(release_weak_step);
    }
}

/// Drops one weak lease; returns `id` when its control is now freeable.
fn release_weak_step(id: ArenaId) -> Option<ArenaId> {
    #[cfg(feature = "debug-runtime")]
    let _mutation = debug::Mutation::begin();
    let should_free = RUNTIME.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let control = runtime
            .controls
            .get_mut(&id)
            .unwrap_or_else(|| panic!("unknown arena handle {}", id.as_u64()));
        assert!(control.weak_count > 0, "arena weak_count underflow");
        control.weak_count -= 1;
        control.weak_count == 0
            && control.state == ArenaState::Dead
            && control.mode != ArenaMode::DomainRoot
    });
    should_free.then_some(id)
}

fn release_weak_id(id: ArenaId) {
    if let Some(id) = release_weak_step(id) {
        free_control(id);
    }
}

pub(crate) fn release_weak_internal(arena: *mut c_void) {
    release_weak_id(id_from_token(arena));
}

fn new_control(parent: ArenaId, mode: ArenaMode, strong_count: usize) -> *mut c_void {
    #[cfg(feature = "debug-runtime")]
    let _mutation = debug::Mutation::begin();
    RUNTIME.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let depth = {
            let parent_control = runtime
                .controls
                .get_mut(&parent)
                .unwrap_or_else(|| panic!("unknown arena handle {}", parent.as_u64()));
            assert_eq!(
                parent_control.state,
                ArenaState::Alive,
                "parent arena is not Alive"
            );
            if mode == ArenaMode::DynamicScoped {
                parent_control.live_scoped_children = parent_control
                    .live_scoped_children
                    .checked_add(1)
                    .expect("scoped child count overflow");
            }
            parent_control.weak_count = parent_control
                .weak_count
                .checked_add(1)
                .expect("arena weak_count overflow");
            parent_control
                .depth
                .checked_add(1)
                .expect("arena depth overflow")
        };
        let id = runtime.next_id();
        assert!(
            parent.as_usize() < id.as_usize(),
            "parent arena_id must be smaller than child arena_id"
        );
        let payload = Box::new(match mode {
            ArenaMode::Lexical => Payload::with_paged(runtime.pool.acquire()),
            ArenaMode::DynamicFree | ArenaMode::DynamicScoped => Payload::new_dynamic(&mut runtime.pool),
            ArenaMode::DomainRoot => unreachable!("DomainRoot is created in RuntimeState::new"),
        });
        #[cfg(feature = "debug-runtime")]
        debug::diag::arena_created(id.as_usize(), parent.as_usize());
        policy::CyclePolicy::on_create(&mut runtime.policy, id, mode);
        if policy::is_dynamic(mode) {
            epoch::changed(epoch::Hook::Create);
        }
        // Nobody reads the bound in the other modes, so registrations do not keep it there.
        let internal_max = if runtime.config.mode.is_r() { InternalMax::ZERO } else { InternalMax::UNKNOWN };
        runtime.controls.insert(
            id,
            ArenaControl {
                arena_id: id,
                parent: Some(parent),
                depth,
                strong_count,
                weak_count: 0,
                live_scoped_children: 0,
                payload: Some(payload),
                state: ArenaState::Alive,
                mode,
                awaiting_children: false,
                internal_max,
            },
        );
        runtime.peak_controls = runtime.peak_controls.max(runtime.controls.len());
        runtime.peak_controls_capacity = runtime.peak_controls_capacity.max(runtime.controls.capacity());
        runtime.live_payloads += 1;
        runtime.peak_payloads = runtime.peak_payloads.max(runtime.live_payloads);
        id.token()
    })
}

#[cfg(feature = "debug-runtime")]
type Site = debug::diag::Location;
#[cfg(not(feature = "debug-runtime"))]
type Site = ();

enum Task {
    RunDrops(ArenaId, Site),
    Finalize(ArenaId),
}

/// RFC 0008 §8.4: generated code loads this at every `CollectionSafepoint` and calls `bork_gc_poll` when set.
/// Written only by the one domain that owns collection (`collector::sync_pending_of`); stays 0 while collection is off.
#[no_mangle]
pub static bork_gc_pending: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Safepoint entry (RFC 0008 §8.4, §9.1). Collects only when this thread's domain owns collection, the backward gate is
/// open and the runtime is in a stable state; otherwise it returns without consuming pending work. See `collector`.
#[no_mangle]
pub extern "C" fn bork_gc_poll() {
    collector::poll(collector::Entry::Poll);
}

/// The same safepoint for code whose compiler reports every graph mutation (RFC 0008 §8.4), so a liveness certificate may
/// settle the generation (§9.6). Generated code carries a weak definition that calls `bork_gc_poll`; this one overrides it
/// only if it is in the same archive member, so keep the two together. A new compiler obligation needs a new symbol.
#[no_mangle]
pub extern "C" fn bork_gc_poll_tracked() {
    collector::poll(collector::Entry::PollTracked);
}

thread_local! {
    // Separate from RUNTIME: drops run with no RUNTIME borrow and re-enter destroy_control.
    static PENDING: RefCell<VecDeque<Task>> = const { RefCell::new(VecDeque::new()) };
    static IN_DESTRUCTION: Cell<bool> = const { Cell::new(false) };
    // Arenas whose drops ran but that still wait for scoped children.
    static AWAITING: Cell<usize> = const { Cell::new(0) };
}

/// A destruction or drain is in progress: not a stable state.
fn in_transaction() -> bool {
    IN_DESTRUCTION.get() || PENDING.with(|q| !q.borrow().is_empty()) || AWAITING.get() != 0
}

/// Clears the drain state even if a drop panics, so later destroys still drain.
struct DrainGuard;

impl Drop for DrainGuard {
    fn drop(&mut self) {
        PENDING.with(|q| q.borrow_mut().clear());
        AWAITING.set(0);
        IN_DESTRUCTION.set(false);
    }
}

fn destroy_control(id: ArenaId) {
    #[cfg(feature = "debug-runtime")]
    let release_site = debug::diag::current_location();
    #[cfg(not(feature = "debug-runtime"))]
    let release_site = ();
    #[cfg(feature = "debug-runtime")]
    let _mutation = debug::Mutation::begin();
    #[cfg(feature = "debug-runtime")]
    debug::remove_owner(id.as_usize());
    let mode = with_control_mut(id.token(), |control| {
        assert_eq!(control.state, ArenaState::Alive, "arena is not Alive");
        control.state = ArenaState::Destroying;
        control.mode
    });
    if policy::is_dynamic(mode) {
        epoch::changed(epoch::Hook::Destroy);
        // Leaves D at Alive -> Destroying. Its drops have not run yet, so its leases still count on other members; that is
        // why `collect` refuses to run while `IN_DESTRUCTION`.
        RUNTIME.with(|runtime| policy::CyclePolicy::on_destroy(&mut runtime.borrow_mut().policy, id));
    } else {
        #[cfg(any(test, feature = "debug-runtime"))]
        RUNTIME.with(|runtime| runtime.borrow().policy.check_member(id, false));
    }
    PENDING.with(|q| q.borrow_mut().push_back(Task::RunDrops(id, release_site)));
    // A nested release only enqueues; the outermost call drains before returning.
    if !IN_DESTRUCTION.replace(true) {
        drain_to_quiescence();
    }
}

/// Checks ledger cardinality against `strong_count` for every arena (RFC 0008 §11.1). Call at stable boundaries.
#[cfg(feature = "debug-runtime")]
pub(crate) fn verify_live_leases() {
    assert_eq!(debug::ledger::pins_outstanding(), 0, "metadata pins outstanding at a stable boundary");
    let snapshot = RUNTIME.with(|runtime| runtime.borrow().live_strong_counts());
    debug::ledger::verify_live(&snapshot, true);
}

/// TE+ for one arena: the roots and `(slot, target)` handles its registry traces equal the ledger's leases owned by it.
/// Read-only: no count and no registry entry changes.
#[cfg(feature = "debug-runtime")]
fn check_trace<'a>(owner: usize, drops: impl IntoIterator<Item = &'a DropEntry>, fatal: bool) {
    let (mut roots, mut handles, mut scratch) = (Vec::new(), Vec::new(), Vec::new());
    for e in drops {
        // SAFETY: registered values are initialized and live while the entry exists.
        unsafe {
            crate::trace::for_each_lease(e, &mut scratch, &mut |lease| match lease {
                crate::trace::Lease::Root { target } => roots.push(target),
                crate::trace::Lease::Handle { slot, target } => handles.push((slot, target)),
            });
        }
    }
    debug::ledger::check_enum_with(owner, roots, fatal);
    debug::ledger::check_handles(owner, handles, fatal);
}

/// `internal_max >= I` (RFC 0008 §9.7) for every arena of D, with I counted from the ledger, or without one from the
/// registries: neither is maintained together with the bound.
#[cfg(any(test, feature = "debug-runtime"))]
pub(crate) fn check_internal_max() -> Result<(), String> {
    RUNTIME.with(|runtime| {
        let runtime = runtime.borrow();
        let in_d = |c: &ArenaControl| c.state == ArenaState::Alive && policy::is_dynamic(c.mode);
        let mut internal: HashMap<usize, usize> = HashMap::new();
        for (_id, _c) in runtime.controls.iter().filter(|(_, c)| in_d(c)) {
            #[cfg(feature = "debug-runtime")]
            for (_, target, _) in debug::ledger::leases_of(_id.as_usize()) {
                *internal.entry(target).or_default() += 1;
            }
            #[cfg(not(feature = "debug-runtime"))]
            for e in _c.drops() {
                // SAFETY: registered values are initialized and live while the entry exists.
                unsafe {
                    crate::trace::for_each_lease(e, &mut Vec::new(), &mut |lease| match lease {
                        crate::trace::Lease::Handle { target, .. } | crate::trace::Lease::Root { target } => *internal.entry(target).or_default() += 1,
                    });
                }
            }
        }
        for (id, c) in runtime.controls.iter().filter(|(_, c)| in_d(c)) {
            let real = internal.get(&id.as_usize()).copied().unwrap_or(0);
            if c.internal_max.get().is_some_and(|bound| bound < real) {
                return Err(format!("internal_max of arena {} is {:?}, below its {real} leases from D", id.as_u64(), c.internal_max));
            }
        }
        Ok(())
    })
}

/// The leases of every entry in `arena`'s real drop registry, in registration order (tests).
#[cfg(test)]
pub(crate) fn registered_leases(arena: *mut c_void) -> Vec<crate::trace::Lease> {
    with_control_mut(arena, |c| {
        let (mut out, mut scratch) = (Vec::new(), Vec::new());
        for e in c.drops() {
            // SAFETY: registered values are initialized and live while the entry exists.
            unsafe { crate::trace::for_each_lease(e, &mut scratch, &mut |l| out.push(l)) };
        }
        out
    })
}

/// The trace function stored in each registry entry of `arena` (tests).
#[cfg(test)]
pub(crate) fn registered_trace_fns(arena: *mut c_void) -> Vec<Option<TraceFn>> {
    with_control_mut(arena, |c| c.drops().iter().map(|e| e.trace).collect())
}

/// TE+ checkpoint over every live dynamic arena, without destroying anything (RFC 0008 §11.1). A test and teardown
/// entry: it also covers cycles that never reach destruction through RC. Safepoints call `bork_gc_poll` (#390), which collects through `collector` (M6d).
#[cfg(feature = "debug-runtime")]
pub(crate) fn verify_trace_all() {
    // `check_trace` only reads the entries and reports through the ledger, so one borrow is enough.
    RUNTIME.with(|runtime| {
        for (id, c) in runtime.borrow().controls.iter().filter(|(_, c)| c.state == ArenaState::Alive) {
            check_trace(id.as_usize(), c.drops(), true);
        }
    });
}

#[cfg(feature = "debug-runtime")]
#[no_mangle]
pub extern "C" fn bork_debug_verify_te_plus() {
    verify_trace_all();
}

fn drain() {
    while let Some(task) = PENDING.with(|q| q.borrow_mut().pop_front()) {
        match task {
            Task::RunDrops(id, _site) => {
                run_drops(id);
                #[cfg(feature = "debug-runtime")]
                debug::diag::retired(id.as_usize(), _site);
                finalize(id);
            }
            Task::Finalize(id) => finalize(id),
        }
    }
}

/// Runs `id`'s registered drops in reverse registration order, with no `RUNTIME` borrow held. Shared by the RC worklist
/// (`drain`) and `destroy_set`. Does not retire the arena's diagnostics and does not reclaim its payload.
fn run_drops(id: ArenaId) {
    let (mut drops, in_d) = RUNTIME.with(|runtime| {
        #[cfg(feature = "debug-runtime")]
        let _mutation = debug::Mutation::begin();
        let mut runtime = runtime.borrow_mut();
        let control = runtime
            .controls
            .get_mut(&id)
            .unwrap_or_else(|| panic!("unknown arena handle {}", id.as_u64()));
        let in_d = policy::is_dynamic(control.mode);
        let taken = std::mem::take(control.drops_mut());
        let cap = taken.capacity();
        runtime.note_drop_capacity_change(cap, 0);
        (taken, in_d)
    });
    // Generated and opaque callbacks may rewrite slots of other live arenas.
    // An owner in D was already reported by its destruction.
    if !in_d && epoch::active() && drops.iter().any(|e| matches!(e.kind, GlueKind::Enum | GlueKind::Opaque)) {
        epoch::changed(epoch::Hook::Callback);
    }
    // Enum(id) is what the registry traces; it must equal the ledger (RFC 0008 §11.1, TE+).
    #[cfg(feature = "debug-runtime")]
    check_trace(id.as_usize(), &drops, true);
    while let Some(entry) = drops.pop() {
        #[cfg(feature = "debug-runtime")]
        if entry.kind == GlueKind::StrongRoot {
            debug::ledger::release(&[debug::ledger::Kind::Root], Some(id.as_usize()), entry.value.addr());
        }
        // SAFETY: Entries are compiler-registered initialized values inside live payload bytes.
        unsafe {
            // The runtime's own slot glue of an owner outside D releases no edge of E, so it is no epoch event.
            // Destroying a dynamic target is still reported by `destroy_control`.
            // An owner in D does release edges: its runtime glue takes them off `internal_max`; generated glue does not
            // know the owner and leaves the bound too high.
            if !crate::refs::drop_leases(entry.kind, entry.value, in_d) {
                (entry.drop_fn)(entry.value);
            }
        }
    }
    // Before the payload is reclaimed: drop glue that leaves a counted lease behind (a trace and a drop that
    // disagree) would otherwise leave a lease attributed to a destroyed owner.
    #[cfg(feature = "debug-runtime")]
    debug::ledger::check_owner_empty(id.as_usize());
}

/// Takes the payload of a destroyed arena back into the pool and marks it `Dead`; the control block stays.
fn recycle_payload(control: &mut ArenaControl, pool: &mut ArenaPool) {
    let payload = control.payload.take().expect("Alive arena has no payload");
    debug_assert_eq!(payload.drops.capacity(), 0, "drops must be drained before recycle");
    control.state = ArenaState::Dead;
    for i in 0..payload.small.len as usize {
        let blk = payload.small.blocks[i];
        pool.release_class_block(blk.ptr, blk.class as usize);
    }
    debug_assert!(pool.small_live >= payload.small.live, "pool small_live underflow");
    pool.small_live = pool.small_live.saturating_sub(payload.small.live);
    if let Some(arena) = payload.paged {
        pool.release(arena);
    }
}

/// Drains the worklist to quiescence. The caller has already set `IN_DESTRUCTION`; the guard clears it on the way out.
fn drain_to_quiescence() {
    let guard = DrainGuard;
    drain();
    let stuck = AWAITING.get() != 0;
    drop(guard);
    assert!(!stuck, "scoped dynamic child outlived its parent");
    // A stable boundary: every drop of this destruction has run. Quadratic in live arenas, so audit mode only.
    #[cfg(feature = "debug-runtime")]
    if debug::ledger::audit_enabled() {
        verify_live_leases();
    }
}

fn finalize(id: ArenaId) {
    let should_free = RUNTIME.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let (parent, mode, weak_count) = {
            let RuntimeState { controls, pool, .. } = &mut *runtime;
            let control = controls
                .get_mut(&id)
                .unwrap_or_else(|| panic!("unknown arena handle {}", id.as_u64()));
            if control.live_scoped_children > 0 {
                // The last scoped child re-queues Finalize.
                if !control.awaiting_children {
                    control.awaiting_children = true;
                    AWAITING.set(AWAITING.get() + 1);
                }
                return false;
            }
            if control.awaiting_children {
                control.awaiting_children = false;
                AWAITING.set(AWAITING.get() - 1);
            }
            let (parent, mode, weak_count) = (control.parent, control.mode, control.weak_count);
            recycle_payload(control, pool);
            (parent, mode, weak_count)
        };
        runtime.live_payloads -= 1;
        if mode == ArenaMode::DynamicScoped {
            let parent = parent.expect("scoped arena has no parent");
            let parent_control = runtime
                .controls
                .get_mut(&parent)
                .unwrap_or_else(|| panic!("unknown arena handle {}", parent.as_u64()));
            assert!(
                parent_control.live_scoped_children > 0,
                "scoped child count underflow"
            );
            parent_control.live_scoped_children -= 1;
            if parent_control.live_scoped_children == 0 && parent_control.awaiting_children {
                PENDING.with(|q| q.borrow_mut().push_back(Task::Finalize(parent)));
            }
        }
        weak_count == 0
    });

    if should_free {
        free_control(id);
    }
}

pub(crate) fn register_glue(arena: *mut c_void, value: *mut c_void, kind: GlueKind, drop_fn: DropFn, trace: Option<TraceFn>) {
    assert!(!value.is_null(), "drop value must not be null");
    assert!(kind != GlueKind::Enum || trace.is_some(), "an Enum entry needs its trace glue");
    // The release procedure follows the kind, like `trace`: the runtime's drop replaces whatever the caller passed.
    let drop_fn = crate::refs::canonical_drop(kind).unwrap_or(drop_fn);
    let id = id_from_token(arena);
    let mode = RUNTIME.with(|runtime| {
        #[cfg(feature = "debug-runtime")]
        let _mutation = debug::Mutation::begin();
        let mut runtime = runtime.borrow_mut();
        let is_r = runtime.config.mode.is_r();
        let control = runtime
            .controls
            .get_mut(&id)
            .unwrap_or_else(|| panic!("unknown arena handle {}", id.as_u64()));
        assert_eq!(control.state, ArenaState::Alive, "drop owner is not Alive");
        // These kinds can make an existing lease an edge of E without changing any count. `BufGrow`/`SegGrow` register
        // before moving handles; no safepoint or checkpoint can fall inside that one MIR operation.
        let mode = control.mode;
        let internal = policy::is_dynamic(mode) && kind.internalizes();
        if internal {
            epoch::changed(epoch::Hook::Register);
        }
        let drops = control.drops_mut();
        let cap_before = drops.capacity();
        drops.push(DropEntry {
            value,
            drop_fn,
            kind,
            trace,
        });
        let cap_after = drops.capacity();
        runtime.note_drop_capacity_change(cap_before, cap_after);
        if internal && is_r {
            let entry = DropEntry { value, drop_fn, kind, trace };
            // SAFETY: a registered value is initialized; the trace only reads it.
            unsafe { runtime.count_registered(arena.addr(), &entry) };
        }
        mode
    });
    // E2: these kinds make a counted lease an internal edge of `arena` without changing any count (a creator count
    // consumed by `register_strong_root`, an in-flight handle adopted by a slot, a registered buffer or enum).
    // `Observation` is a residual root and `Opaque` traces nothing: registering them cannot make anything unreachable.
    if kind.internalizes() {
        #[cfg(test)]
        if tests_hooks::E2_DISABLED.get() {
            tests_hooks::CI_BROKEN.set(true);
            return;
        }
        RUNTIME.with(|runtime| {
            let mut runtime = runtime.borrow_mut();
            if runtime.config.mode == gc_config::GcMode::Off || !runtime.backward_seen {
                return;
            }
            let accepted = policy::CyclePolicy::on_internalize(&mut runtime.policy, id, mode);
            if accepted {
                let has_pending = policy::CyclePolicy::has_pending(&runtime.policy);
                let timing = runtime.config.timing;
                runtime.trigger.note_event(has_pending, timing);
            }
            collector::sync_pending_of(&runtime);
        });
    }
}

/// Test-only switches used by mutation checks: they prove that a regression test fails when a hook is removed.
#[cfg(test)]
pub(crate) mod tests_hooks {
    thread_local! {
        pub(crate) static E2_DISABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// An event was withheld, so the coverage invariant (CI) no longer holds in this runtime and `Incremental` may
        /// rightly find less than `Full`. Lasts as long as the thread, like the runtime it describes.
        pub(crate) static CI_BROKEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Withholds the certificate's view of a decrement: the oracle must notice.
        pub(crate) static RELEASE_NOTE_DISABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Drops one arena from the result of the real analysis: the oracle must notice.
        pub(crate) static LOSE_ONE_GARBAGE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Turns candidate pruning off, so that a test reaches the certificate or the analysis behind it.
        pub(crate) static PRUNE_DISABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Leaves pruning to direct roots (#501), so that a test reaches the certificate or the analysis behind the propagation.
        pub(crate) static PROPAGATION_DISABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Leaves pruning to direct roots and the scan (#511), for differential runs.
        pub(crate) static HINT_DISABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Takes the owner hint for a proof without checking it: the oracle must notice.
        pub(crate) static FALSE_HINT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Visits the whole closure, for differential runs.
        pub(crate) static TRUNCATION_DISABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Stops the closure at every arena, root or not: the oracle must notice.
        pub(crate) static FALSE_BOUNDARY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Counts one candidate as proven without a proof: the oracle must notice.
        pub(crate) static FALSE_PROOF: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Entries the propagation really traced, and the slots it visited in them.
        pub(crate) static PROPAGATION_TRACED: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
        /// Places in the table of S (of D, for a `Full`) at the end of the last analysis.
        pub(crate) static S_ROOM: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// Hashes of an `ArenaId` so far.
        pub(crate) static HASHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        /// Collections the oracle did not check because of `CI_BROKEN`.
        pub(crate) static ORACLE_SKIPPED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
}

/// `Opaque` registration: nothing is traced for it.
pub(crate) fn register_drop_internal(arena: *mut c_void, value: *mut c_void, drop_fn: DropFn) {
    register_glue(arena, value, GlueKind::Opaque, drop_fn, None);
}

/// The kinds the generic entry point accepts; the others have a dedicated protocol or are reserved.
pub(crate) fn generic_glue_kind(raw: u32) -> GlueKind {
    let kind = GlueKind::from_raw(raw);
    assert!(matches!(kind, GlueKind::BufRefs | GlueKind::Enum), "{kind:?} entries have a dedicated registration entry point or are reserved");
    kind
}

/// Registration with a glue kind: `kind` is a `GlueKind` discriminant; `trace` is required for `Enum` only.
#[no_mangle]
pub unsafe extern "C" fn bork_arena_register_glue(arena: *mut c_void, value: *mut c_void, kind: u32, drop_fn: Option<DropFn>, trace: Option<TraceFn>) {
    let kind = generic_glue_kind(kind);
    register_glue(arena, value, kind, drop_fn.expect("drop function must not be null"), trace);
}

#[no_mangle]
pub unsafe extern "C" fn bork_arena_register_drop(
    arena: *mut c_void,
    value: *mut c_void,
    drop_fn: Option<DropFn>,
) {
    let drop_fn = drop_fn.expect("drop function must not be null");
    register_drop_internal(arena, value, drop_fn);
}

/// Logical owner of a counted lease (RFC 0008 §5.1). Derived from the owner arena's mode at attribution time,
/// never stored per reference, and never from where the handle physically lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // the scoped variants have no runtime representation: confinement is a planner/MIR obligation (§5.4)
enum LeaseOwner {
    ExternalRoot,
    Lexical(ArenaId),
    ScopedTemporary,
    ScopedObservation,
    Dynamic(ArenaId),
}

/// Which protocol created a counted lease; I1 binds only the ordered ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LeaseOrigin {
    /// A counted `RefKind::Strong` handle (create, store, rehome).
    Strong,
    /// `RegisterStrongRoot` on a fresh dynamic arena.
    StrongRoot,
    /// A counted `RefKind::Back` handle (adaptive create, store, rehome); backward when the owner is a newer dynamic arena.
    Back,
    /// Hidden ownership of an object's arena (`root_strong_if_dynamic`); may be backward (§7.3, D3 pending).
    HiddenRoot,
}

fn lease_owner(owner: ArenaId, mode: ArenaMode) -> LeaseOwner {
    match mode {
        ArenaMode::DomainRoot => LeaseOwner::ExternalRoot,
        ArenaMode::Lexical => LeaseOwner::Lexical(owner),
        ArenaMode::DynamicFree | ArenaMode::DynamicScoped => LeaseOwner::Dynamic(owner),
    }
}

/// `owner ∈ Scope(scope)` (RFC §5.4) for a lexical `scope`. Temporaries and observations are not visible to the
/// runtime, so they pass here and stay a static obligation.
fn owner_is_confined_to(runtime: &RuntimeState, owner: LeaseOwner, scope: ArenaId) -> bool {
    match owner {
        LeaseOwner::ExternalRoot => false,
        LeaseOwner::Lexical(l) => l == scope || is_ancestor(runtime, scope, l),
        LeaseOwner::Dynamic(d) => {
            let control = &runtime.controls[&d];
            control.mode == ArenaMode::DynamicScoped
                && owner_is_confined_to(runtime, LeaseOwner::Lexical(control.parent.expect("scoped arena has a parent")), scope)
        }
        LeaseOwner::ScopedTemporary | LeaseOwner::ScopedObservation => true,
    }
}

#[cfg(feature = "debug-runtime")]
pub(crate) type Class = debug::ledger::LeaseClass;
#[cfg(not(feature = "debug-runtime"))]
pub(crate) type Class = ();

/// The rules for a counted lease `owner -> target` that need no more than the two arenas (RFC 0008 §5.1-5.5, §7.2): asserts L0 and I1/I5' (only for a
/// `DynamicOwner`) and reports the new edge to the epoch. A lexical or external owner with a newer id is an external root, not a graph edge.
/// Returns the ledger's class and whether the lease is a backward edge, which the caller counts and opens the gate for.
#[inline(always)]
fn judge_lease(owner: LeaseOwner, target: ArenaId, mode: ArenaMode, origin: LeaseOrigin) -> (Class, bool) {
    #[cfg(feature = "debug-runtime")]
    let external = debug::ledger::LeaseClass::External;
    #[cfg(not(feature = "debug-runtime"))]
    let external = ();
    let LeaseOwner::Dynamic(o) = owner else { return (external, false) };
    // Before the gate can activate the epoch: the first epoch is 1.
    epoch::changed(epoch::Hook::Attribute);
    if o == target {
        // BORK_LEASE_AUDIT: L0 and Conf are counted instead of aborting (RFC 0008 §11.2); the lease is still created.
        #[cfg(feature = "debug-runtime")]
        if debug::ledger::audit_reports() {
            debug::ledger::bump(|c| c.self_lease += 1);
            return (debug::ledger::LeaseClass::Ordered, false);
        }
        panic!("L0: a counted lease must not target its own owner arena");
    }
    let backward = o.as_u64() > target.as_u64();
    if backward {
        #[cfg(feature = "debug-runtime")]
        if !matches!(origin, LeaseOrigin::HiddenRoot | LeaseOrigin::Back) {
            debug::ledger::violation("I1");
        }
        #[cfg(feature = "debug-runtime")]
        if mode != ArenaMode::DynamicFree {
            debug::ledger::violation("I5'");
        }
        assert!(
            matches!(origin, LeaseOrigin::HiddenRoot | LeaseOrigin::Back),
            "I1: a Strong or RegisterStrongRoot lease from a dynamic owner must go to a newer arena"
        );
        assert!(mode == ArenaMode::DynamicFree, "I5': a backward lease must target a free dynamic arena");
    }
    #[cfg(feature = "debug-runtime")]
    let class = match (backward, origin) {
        (false, _) => debug::ledger::LeaseClass::Ordered,
        (true, LeaseOrigin::Back) => debug::ledger::LeaseClass::AdaptiveBackward,
        (true, _) => debug::ledger::LeaseClass::HiddenBackward,
    };
    #[cfg(not(feature = "debug-runtime"))]
    let class = ();
    (class, backward)
}

/// Conf (for every owner): a counted lease on a scoped arena stays inside the scope `parent`.
fn check_confined(runtime: &RuntimeState, owner: LeaseOwner, parent: Option<ArenaId>) {
    if !owner_is_confined_to(runtime, owner, parent.expect("scoped arena has a parent")) {
        #[cfg(feature = "debug-runtime")]
        if debug::ledger::audit_reports() {
            debug::ledger::bump(|c| c.scoped_escape += 1);
            return;
        }
        panic!("Conf: counted lease escapes scoped arena (planner bug)");
    }
}

/// Attribution of a root lease `owner -> target` (`StrongRoot`, `HiddenRoot`); handles go through `create_lease`.
/// Returns the ledger's class.
pub(crate) fn attribute_lease(owner: *mut c_void, target: *mut c_void, origin: LeaseOrigin) -> Class {
    let target = id_from_token(target);
    let owner = id_from_token(owner);
    RUNTIME.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        #[cfg(any(test, feature = "debug-runtime"))]
        collector::check_published(&runtime);
        let owner = lease_owner(owner, control(&runtime.controls, owner).mode);
        let ArenaControl { mode, parent, .. } = *control(&runtime.controls, target);
        let (class, backward) = judge_lease(owner, target, mode, origin);
        if backward {
            runtime.open_gate();
            runtime.hidden_backward = runtime
                .hidden_backward
                .checked_add(1)
                .expect("hidden_backward overflow");
        }
        if mode == ArenaMode::DynamicScoped {
            check_confined(&runtime, owner, parent);
        }
        class
    })
}

/// A new handle `source -> target`, all its steps in one borrow and in this order: both arenas are Alive, an adaptive target is free (I5'), the kind,
/// the attribution of a counted lease, its count. Each arena is looked up once; the target again only after a step that needs the whole table: more than
/// one level of parents, a scoped target, or the edge that opens the gate.
///
/// `slot` as in `refs::create_in`. Returns the kind and, for a counted lease, the ledger's class and whether its owner is in D.
// No callback, drop glue or generated code runs in here, so nothing re-enters `RUNTIME`.
#[inline(always)]
pub(crate) fn create_lease(source: *mut c_void, target: *mut c_void, adaptive: bool, slot: Option<usize>) -> (RefKind, Option<(Class, bool)>) {
    #[cfg(feature = "debug-runtime")]
    let _mutation = debug::Mutation::begin();
    let source = id_from_token(source);
    RUNTIME.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let runtime = &mut *runtime;
        #[cfg(any(test, feature = "debug-runtime"))]
        collector::check_published(runtime);
        let from = control(&runtime.controls, source);
        assert_eq!(from.state, ArenaState::Alive);
        let (owner, depth, above) = (lease_owner(source, from.mode), from.depth, from.parent);
        let target = id_from_token(target);
        if source == target {
            if adaptive {
                check_adaptive_target(from.mode);
            }
            return (RefKind::Arena, None);
        }
        let mut to = control_mut(&mut runtime.controls, target);
        assert_eq!(to.state, ArenaState::Alive);
        if adaptive {
            check_adaptive_target(to.mode);
        }
        let ArenaControl { mode, parent, depth: target_depth, .. } = *to;
        if depth > target_depth + 1 {
            if ancestor_at(&runtime.controls, above, depth - 1, target_depth) == Some(target) {
                return (RefKind::Borrow, None);
            }
            to = control_mut(&mut runtime.controls, target);
        } else if depth > target_depth && above == Some(target) {
            return (RefKind::Borrow, None);
        }
        let kind = kind_by_age(source, target, adaptive);
        let origin = match kind {
            RefKind::Strong => LeaseOrigin::Strong,
            RefKind::Back => LeaseOrigin::Back,
            _ => {
                add_weak_target(to);
                return (kind, None);
            }
        };
        let (class, backward) = judge_lease(owner, target, mode, origin);
        if backward {
            if !runtime.backward_seen {
                runtime.open_gate();
                to = control_mut(&mut runtime.controls, target);
            }
            runtime.adaptive_backward = runtime
                .adaptive_backward
                .checked_add(1)
                .expect("adaptive_backward overflow");
        }
        if mode == ArenaMode::DynamicScoped {
            check_confined(runtime, owner, parent);
            to = control_mut(&mut runtime.controls, target);
        }
        let in_d = matches!(owner, LeaseOwner::Dynamic(_));
        let edge = slot.filter(|_| in_d).map(|slot| (source.as_usize(), slot));
        add_strong(to, &mut runtime.policy, &mut runtime.last_edge, &mut runtime.owner_hint, edge);
        (kind, Some((class, in_d)))
    })
}

#[cfg(test)]
pub(crate) fn backward_seen() -> bool {
    RUNTIME.with(|runtime| runtime.borrow().backward_seen)
}

unsafe extern "C" fn drop_strong_root(value: *mut c_void) {
    release_strong_internal(value);
}

#[no_mangle]
pub unsafe extern "C" fn bork_arena_register_strong_root(owner: *mut c_void, target: *mut c_void) {
    #[allow(clippy::let_unit_value)] // `Class` is `()` without the ledger
    let _class = attribute_lease(owner, target, LeaseOrigin::StrongRoot);
    // The creator's initial count becomes the owner's lease; no retain happens here.
    #[cfg(feature = "debug-runtime")]
    debug::ledger::root_from_initial(owner.addr(), target.addr(), _class);
    register_glue(owner, target, GlueKind::StrongRoot, drop_strong_root, None);
}

#[no_mangle]
pub extern "C" fn bork_arena_root() -> *mut c_void {
    #[cfg(feature = "debug-runtime")]
    let _mutation = debug::Mutation::begin();
    root_token()
}

#[no_mangle]
pub extern "C" fn bork_arena_push() -> *mut c_void {
    new_control(ArenaId::new(1), ArenaMode::Lexical, 0)
}

#[no_mangle]
pub unsafe extern "C" fn bork_arena_push_child(parent: *mut c_void) -> *mut c_void {
    let parent = if parent.is_null() {
        ArenaId::new(1)
    } else {
        id_from_token(parent)
    };
    new_control(parent, ArenaMode::Lexical, 0)
}

#[no_mangle]
pub unsafe extern "C" fn bork_arena_create_dynamic(parent: *mut c_void, scoped: u8) -> *mut c_void {
    let parent = if scoped == 0 {
        ArenaId::new(1)
    } else {
        assert!(!parent.is_null(), "scoped dynamic arena requires a parent");
        id_from_token(parent)
    };
    let mode = if scoped == 0 {
        ArenaMode::DynamicFree
    } else {
        with_control(parent.token(), |control| {
            assert_eq!(control.mode, ArenaMode::Lexical);
        });
        ArenaMode::DynamicScoped
    };
    let arena = new_control(parent, mode, 1);
    #[cfg(feature = "debug-runtime")]
    debug::ledger::acquire(debug::ledger::Kind::Initial, None, arena.addr(), None);
    arena
}

#[no_mangle]
pub unsafe extern "C" fn bork_arena_reset(arena: *mut c_void) -> *mut c_void {
    let id = id_from_token(arena);
    let parent = with_control(arena, |control| {
        assert_eq!(
            control.mode,
            ArenaMode::Lexical,
            "only lexical arenas reset"
        );
        control.parent.expect("lexical arena has no parent")
    });
    destroy_control(id);
    new_control(parent, ArenaMode::Lexical, 0)
}

#[no_mangle]
pub unsafe extern "C" fn bork_arena_pop(arena: *mut c_void) {
    let id = id_from_token(arena);
    with_control(arena, |control| {
        assert_eq!(control.mode, ArenaMode::Lexical);
    });
    destroy_control(id);
}

#[no_mangle]
pub unsafe extern "C" fn bork_arena_id(arena: *mut c_void) -> u64 {
    with_control(arena, |control| control.arena_id.as_u64())
}

#[no_mangle]
pub unsafe extern "C" fn bork_arena_depth(arena: *mut c_void) -> usize {
    with_control(arena, |control| control.depth)
}

#[no_mangle]
pub unsafe extern "C" fn bork_arena_state(arena: *mut c_void) -> ArenaState {
    state_of(arena)
}

#[no_mangle]
pub unsafe extern "C" fn bork_arena_strong_count(arena: *mut c_void) -> usize {
    if arena.is_null() {
        return 0;
    }
    with_control(arena, |control| control.strong_count)
}

/// Pins `arena`'s control record while a count is read, so releasing the last reference cannot
/// free it first. Returns whether a lease was taken (a null `None` token has none). Unlike
/// `bork_arena_retain_weak` it also works on a dead arena.
#[no_mangle]
pub unsafe extern "C" fn bork_arena_count_lease_retain(arena: *mut c_void) -> bool {
    if arena.is_null() {
        return false;
    }
    retain_weak_internal(arena);
    true
}

/// Releases a lease taken by `bork_arena_count_lease_retain`; frees the control if it was the last.
#[no_mangle]
pub unsafe extern "C" fn bork_arena_count_lease_release(arena: *mut c_void) {
    if !arena.is_null() {
        release_weak_internal(arena);
    }
}

/// Diagnostic: weak leases on `arena`, which include every child arena created under it.
/// A null token (a `None` Ref) reads as 0.
#[no_mangle]
pub unsafe extern "C" fn bork_arena_weak_count(arena: *mut c_void) -> usize {
    if arena.is_null() {
        return 0;
    }
    weak_count_of(arena)
}

pub(crate) fn retain_strong_internal(arena: *mut c_void) {
    retain_lease(arena, None);
}

/// Retains `arena`; `edge` is the `(owner, slot)` the lease is stored in, if that owner is in D.
#[inline(always)]
pub(crate) fn retain_lease(arena: *mut c_void, edge: Option<(usize, usize)>) {
    #[cfg(feature = "debug-runtime")]
    let _mutation = debug::Mutation::begin();
    let id = id_from_token(arena);
    RUNTIME.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let RuntimeState { controls, policy, last_edge, owner_hint, .. } = &mut *runtime;
        add_strong(control_mut(controls, id), policy, last_edge, owner_hint, edge);
    });
}

/// Counts a lease on `control`; `edge` as in `retain_lease`.
#[inline(always)]
fn add_strong(control: &mut ArenaControl, policy: &mut policy::ActivePolicy, last_edge: &mut (usize, usize, usize), owner_hint: &mut policy::OwnerHint, edge: Option<(usize, usize)>) {
    assert!(policy::is_dynamic(control.mode), "strong reference target must be dynamic");
    assert_eq!(
        control.state,
        ArenaState::Alive,
        "strong target is not Alive"
    );
    let before = control.strong_count;
    assert!(before > 0, "cannot resurrect an arena");
    control.strong_count = before.checked_add(1).expect("arena strong_count overflow");
    let id = control.arena_id;
    if let Some((owner, slot)) = edge {
        control.internal_max.add();
        *last_edge = (owner, slot, id.as_usize());
        // Off and `tracing` keep every bound unknown and never ask the hint.
        if control.internal_max != InternalMax::UNKNOWN {
            owner_hint.record(owner, slot, id.as_usize());
        }
    }
    policy.note_rc(id, before, control.strong_count);
}

/// Keeps `target` alive for as long as `owner` lives, if `target` is a live dynamic arena; any other arena
/// (lexical, already freed) is left alone, as its lifetime is not counted.
#[no_mangle]
pub unsafe extern "C" fn bork_arena_root_strong_if_dynamic(owner: *mut c_void, target: *mut c_void) {
    // Same arena: the object copy needs no lease (a self-lease would pin the arena from inside), so it is no L0 violation.
    let dynamic = !target.is_null()
        && owner != target
        && with_control(target, |c| {
            c.state == ArenaState::Alive && matches!(c.mode, ArenaMode::DynamicFree | ArenaMode::DynamicScoped)
        });
    if dynamic {
        #[allow(clippy::let_unit_value)] // as above
        let _class = attribute_lease(owner, target, LeaseOrigin::HiddenRoot);
        retain_strong_internal(target);
        #[cfg(feature = "debug-runtime")]
        debug::ledger::acquire(debug::ledger::Kind::Root, Some(owner.addr()), target.addr(), Some(_class));
        register_glue(owner, target, GlueKind::StrongRoot, drop_strong_root, None);
    }
}

#[no_mangle]
pub unsafe extern "C" fn bork_arena_retain_strong(arena: *mut c_void) {
    retain_strong_internal(arena);
    #[cfg(feature = "debug-runtime")]
    debug::ledger::acquire(debug::ledger::Kind::Retain, None, arena.addr(), None);
}

pub(crate) fn release_strong_internal(arena: *mut c_void) {
    release_lease(arena, false);
}

/// Releases `arena`; `edge` only if the lease was stored in a slot, or registered as a root, of an owner in D.
#[inline(always)]
pub(crate) fn release_lease(arena: *mut c_void, edge: bool) {
    #[cfg(feature = "debug-runtime")]
    let _mutation = debug::Mutation::begin();
    let id = id_from_token(arena);
    let destroy = RUNTIME.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let runtime = &mut *runtime;
        let control = runtime
            .controls
            .get_mut(&id)
            .unwrap_or_else(|| panic!("unknown arena handle {}", id.as_u64()));
        assert!(control.strong_count > 0, "arena strong_count underflow");
        control.strong_count -= 1;
        if edge {
            control.internal_max.sub();
            // The lease `store` counted may be the one that goes: a later registration must count again.
            if runtime.last_edge.2 == arena.addr() {
                runtime.last_edge = (0, 0, 0);
            }
        }
        let (alive, mode) = (control.state == ArenaState::Alive, control.mode);
        let destroy = control.strong_count == 0 && alive;
        if control.strong_count > 0 && alive && runtime.config.mode != gc_config::GcMode::Off && runtime.backward_seen {
            // A certificate exists only under these same conditions, so it sees every decrement of a member of D; a
            // release to zero changes the graph epoch instead (`destroy_control`).
            #[cfg(test)]
            let noted = !tests_hooks::RELEASE_NOTE_DISABLED.get();
            #[cfg(not(test))]
            let noted = true;
            if noted {
                runtime.policy.note_rc(id, control.strong_count + 1, control.strong_count);
            }
            // E1: an Alive arena lost a lease but stays held; something it kept alive may now be unreachable.
            runtime.trigger.note_decrement();
            let accepted = policy::CyclePolicy::on_decrement_nonzero(&mut runtime.policy, id, mode);
            if accepted {
                let has_pending = policy::CyclePolicy::has_pending(&runtime.policy);
                let timing = runtime.config.timing;
                runtime.trigger.note_event(has_pending, timing);
            }
            collector::sync_pending_of(runtime);
        }
        destroy
    });
    if destroy {
        destroy_control(id);
    }
}

#[no_mangle]
pub unsafe extern "C" fn bork_arena_release_strong(arena: *mut c_void) {
    #[cfg(feature = "debug-runtime")]
    debug::ledger::release_raw(arena.addr());
    release_strong_internal(arena);
}

#[no_mangle]
pub unsafe extern "C" fn bork_arena_retain_weak(arena: *mut c_void) {
    with_control_mut(arena, add_weak_target);
}

#[no_mangle]
pub unsafe extern "C" fn bork_arena_release_weak(arena: *mut c_void) {
    release_weak_internal(arena);
}

pub(crate) fn weak_upgrade_internal(arena: *mut c_void) -> bool {
    let can_upgrade = with_control(arena, |control| {
        control.state == ArenaState::Alive && control.strong_count > 0
    });
    if can_upgrade {
        retain_strong_internal(arena);
    }
    can_upgrade
}

#[no_mangle]
pub unsafe extern "C" fn bork_arena_weak_upgrade(arena: *mut c_void) -> bool {
    let upgraded = weak_upgrade_internal(arena);
    // The raw caller owns this count and releases it with `bork_arena_release_strong`. Observe and rehome record
    // their own kinds around `weak_upgrade_internal`.
    #[cfg(feature = "debug-runtime")]
    if upgraded {
        debug::ledger::acquire(debug::ledger::Kind::Retain, None, arena.addr(), None);
    }
    upgraded
}

/// The ancestor at depth `to` of an arena at depth `from`, `at`. A child is one level below its parent and keeps the control of its parent, so the chain
/// has exactly that length.
fn ancestor_at(controls: &IdMap<ArenaControl>, mut at: Option<ArenaId>, from: usize, to: usize) -> Option<ArenaId> {
    for _ in to..from {
        at = control(controls, at.expect("broken arena parent chain")).parent;
    }
    at
}

fn is_ancestor(runtime: &RuntimeState, ancestor: ArenaId, source: ArenaId) -> bool {
    let ancestor_depth = control(&runtime.controls, ancestor).depth;
    let source = control(&runtime.controls, source);
    source.depth > ancestor_depth && ancestor_at(&runtime.controls, source.parent, source.depth - 1, ancestor_depth) == Some(ancestor)
}

/// The kind of a handle whose target is neither its source nor an ancestor of it. `adaptive` (RFC 0008 §5.2): a handle from a newer owner is a counted
/// `Back` instead of a `Weak`.
fn kind_by_age(source: ArenaId, target: ArenaId, adaptive: bool) -> RefKind {
    match (source.as_u64() < target.as_u64(), adaptive) {
        (true, _) => RefKind::Strong,
        (false, true) => RefKind::Back,
        (false, false) => RefKind::Weak,
    }
}

pub(crate) fn classify_internal(source: *mut c_void, target: *mut c_void) -> RefKind {
    let source = id_from_token(source);
    let target = id_from_token(target);
    if source == target {
        return RefKind::Arena;
    }
    if RUNTIME.with(|runtime| is_ancestor(&runtime.borrow(), target, source)) {
        return RefKind::Borrow;
    }
    kind_by_age(source, target, false)
}

/// I5' (RFC 0008 §6.3): every live adaptive target, whatever the resulting kind, is a free dynamic arena.
fn check_adaptive_target(mode: ArenaMode) {
    #[cfg(feature = "debug-runtime")]
    if mode != ArenaMode::DynamicFree {
        debug::ledger::violation("I5'");
    }
    assert!(mode == ArenaMode::DynamicFree, "I5': an adaptive Ref must target a free dynamic arena, found {mode:?}");
}

#[no_mangle]
pub unsafe extern "C" fn bork_arena_classify(source: *mut c_void, target: *mut c_void) -> RefKind {
    classify_internal(source, target)
}

fn alive_payload(controls: &mut IdMap<ArenaControl>, id: ArenaId) -> (&mut Payload, ArenaMode) {
    let control = controls
        .get_mut(&id)
        .unwrap_or_else(|| panic!("unknown arena handle {}", id.as_u64()));
    assert_eq!(control.state, ArenaState::Alive, "arena is not Alive");
    assert_ne!(
        control.mode,
        ArenaMode::DomainRoot,
        "domain root has no allocatable payload"
    );
    let mode = control.mode;
    (control.payload.as_mut().expect("arena has no payload"), mode)
}

fn with_payload<R>(arena: *mut c_void, f: impl FnOnce(&mut Payload, &mut ArenaPool) -> R) -> R {
    #[cfg(feature = "debug-runtime")]
    let _mutation = debug::Mutation::begin();
    let id = id_from_token(arena);
    RUNTIME.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let RuntimeState { controls, pool, .. } = &mut *runtime;
        let (payload, _) = alive_payload(controls, id);
        f(payload, pool)
    })
}

fn with_payload_charged<R>(
    arena: *mut c_void,
    promo_bytes: u64,
    f: impl FnOnce(&mut Payload, &mut ArenaPool) -> R,
) -> R {
    #[cfg(feature = "debug-runtime")]
    let _mutation = debug::Mutation::begin();
    let id = id_from_token(arena);
    RUNTIME.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let tracking = runtime.config.mode != gc_config::GcMode::Off && runtime.backward_seen;
        let (out, need_sync) = {
            let RuntimeState { controls, pool, trigger, config, .. } = &mut *runtime;
            let (payload, mode) = alive_payload(controls, id);
            let is_dyn = matches!(mode, ArenaMode::DynamicFree | ArenaMode::DynamicScoped);
            if !(tracking && is_dyn) {
                (f(payload, pool), false)
            } else {
                let small_before = pool.small_allocated;
                let paged_before = payload.paged.as_deref().map(|a| a.allocated_total);
                let out = f(payload, pool);
                let small_delta = pool
                    .small_allocated
                    .checked_sub(small_before)
                    .expect("small_allocated underflow") as u64;
                let paged_delta = match (paged_before, payload.paged.as_deref().map(|a| a.allocated_total)) {
                    (Some(b), Some(a)) => a.checked_sub(b).expect("paged allocated_total underflow") as u64,
                    (None, Some(_)) => promo_bytes,
                    (_, None) => 0,
                };
                let delta = small_delta.checked_add(paged_delta).expect("alloc delta overflow");
                let need_sync = if delta > 0 {
                    let was_due = trigger.pressure_due(config.work_threshold);
                    trigger.note_alloc(delta);
                    !was_due && trigger.pressure_due(config.work_threshold)
                } else {
                    false
                };
                (out, need_sync)
            }
        };
        if need_sync {
            collector::sync_pending_of(&runtime);
        }
        out
    })
}

pub(crate) fn alloc_internal(arena: *mut c_void, size: usize, align: usize) -> *mut c_void {
    let stored = storage_size(size);
    let promo_bytes = block_size(stored) as u64;
    with_payload_charged(arena, promo_bytes, |payload, pool| {
        // Give zero-sized debug objects distinct identities without making bytes readable.
        let ptr: *mut c_void = payload.alloc(pool, stored, align).cast();
        #[cfg(feature = "debug-runtime")]
        debug::diag::allocated(
            arena as usize,
            ptr as usize,
            size,
            payload.debug_page(pool, ptr.cast()),
        );
        ptr
    })
}

#[no_mangle]
pub unsafe extern "C" fn bork_arena_alloc(
    arena: *mut c_void,
    size: usize,
    align: usize,
) -> *mut c_void {
    alloc_internal(arena, size, align)
}

pub(crate) fn grow_internal(
    arena: *mut c_void,
    ptr: *mut c_void,
    old: usize,
    new: usize,
    align: usize,
) -> *mut c_void {
    #[cfg(feature = "debug-runtime")]
    debug::diag::check(ptr as usize, old, false);
    let promo_bytes = if new > old { block_size(new) as u64 } else { 0 };
    with_payload_charged(arena, promo_bytes, |payload, pool| {
        let grown: *mut c_void = payload.grow(pool, ptr.cast(), old, new, align).cast();
        #[cfg(feature = "debug-runtime")]
        if new > old {
            debug::diag::grown(
                arena as usize,
                ptr as usize,
                grown as usize,
                new,
                payload.debug_page(pool, grown.cast()),
            );
        }
        grown
    })
}

/// Resizes a block from `arena`. The block may move; the old pointer is then dead.
#[no_mangle]
pub unsafe extern "C" fn bork_arena_grow(
    arena: *mut c_void,
    ptr: *mut c_void,
    old_size: usize,
    new_size: usize,
    align: usize,
) -> *mut c_void {
    grow_internal(arena, ptr, old_size, new_size, align)
}

/// Bytes allocated from the arena and not freed yet (block sizes); for tests (#369).
#[no_mangle]
pub unsafe extern "C" fn bork_arena_live_bytes(arena: *mut c_void) -> usize {
    with_control(arena, |control| {
        assert_eq!(control.state, ArenaState::Alive, "arena is not Alive");
        assert_ne!(
            control.mode,
            ArenaMode::DomainRoot,
            "domain root has no allocatable payload"
        );
        control.payload.as_deref().expect("arena has no payload").live_bytes()
    })
}

/// Returns a block (with the size it was allocated or last grown to) for reuse.
#[no_mangle]
pub unsafe extern "C" fn bork_arena_free(arena: *mut c_void, ptr: *mut c_void, size: usize) {
    #[cfg(feature = "debug-runtime")]
    if size != 0 {
        debug::diag::check_handle(arena as usize, ptr as usize);
        debug::diag::check(ptr as usize, size, true);
        debug::diag::freed(ptr as usize);
    }
    with_payload(arena, |payload, pool| payload.free(pool, ptr.cast(), size));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(ptr: *mut u8, n: usize, v: u8) {
        unsafe { std::ptr::write_bytes(ptr, v, n) };
    }

    fn all(ptr: *mut u8, n: usize, v: u8) -> bool {
        unsafe { std::slice::from_raw_parts(ptr, n) }
            .iter()
            .all(|b| *b == v)
    }

    #[test]
    fn exceeding_a_page_adds_a_page() {
        let mut arena = Arena::new();
        let a = arena.alloc(2000, 1);
        let b = arena.alloc(2000, 1);
        let c = arena.alloc(2000, 1);
        assert_eq!(arena.pages.len(), 2);
        assert!(a != b && b != c);
    }

    #[test]
    fn zero_size_overaligned_alloc_uses_a_nonzero_layout() {
        let mut arena = Arena::new();
        let ptr = arena.alloc_large(0, 8192); // direct: whether `alloc` reaches it depends on the page address
        assert!(!ptr.is_null());
        assert_eq!(ptr as usize % 8192, 0);
        assert_eq!(arena.large.len(), 1);
        assert!(arena.large[0].1.size() >= PAGE_SIZE);
        arena.free(ptr, 0);
        arena.reset();
        assert!(arena.large.is_empty());
    }

    #[test]
    fn stats_count_requested_peak_and_held_bytes() {
        let mut arena = Arena::new();
        let a = arena.alloc(64, 8);
        let b = arena.alloc(64, 8);
        arena.free(a, 64);
        arena.free(b, 64);
        // 128 bytes were requested over the arena's life, and both blocks were live at once.
        assert_eq!((arena.allocated_total, arena.peak_live), (128, 128));
        assert_eq!(arena.live_bytes, 0);
        assert_eq!(arena.peak_footprint, PAGE_SIZE);
        let big = arena.alloc(PAGE_SIZE * 3, 8);
        assert!(arena.peak_footprint >= PAGE_SIZE * 4, "a large block adds to the held memory");
        assert_eq!(arena.large_bytes, PAGE_SIZE * 3);
        // Growth in place and by `realloc` both count the bytes they add.
        let before = arena.allocated_total;
        let big = arena.grow(big, PAGE_SIZE * 3, PAGE_SIZE * 5, 8);
        assert_eq!(arena.allocated_total, before + PAGE_SIZE * 2);
        assert_eq!(arena.large_bytes, PAGE_SIZE * 5);
        arena.free(big, PAGE_SIZE * 5);
        assert_eq!(arena.large_bytes, 0);
        let small = arena.alloc(64, 8);
        let before = arena.allocated_total;
        arena.grow(small, 64, 256, 8);
        assert_eq!(arena.allocated_total, before + 192);
    }

    #[test]
    fn mid_size_allocs_do_not_rescan_old_pages() {
        let mut arena = Arena::new();
        let allocs = 4000;
        for _ in 0..allocs {
            arena.alloc(1800, 1);
        }
        assert!(arena.pages.len() >= allocs / 2);
        assert!(arena.probes <= 3 * allocs, "{} probes", arena.probes);
    }

    #[test]
    fn older_tail_grown_by_rewind_is_found() {
        let mut arena = Arena::new();
        let a = arena.alloc(2000, 1);
        let b = arena.alloc(2040, 1); // page 0 is now full
        arena.alloc(2000, 1);
        arena.alloc(2000, 1); // a miss records that older pages have no room
        arena.free(b, 2040); // rewinds page 0 by 2040 bytes
        let c = arena.alloc(2000, 1);
        assert!(arena.pages[0].contains(c), "rewound tail of page 0 is reusable");
        let _ = a;
    }

    #[test]
    fn tail_bound_survives_reset() {
        let mut arena = Arena::new();
        for _ in 0..6 {
            arena.alloc(1800, 1);
        }
        arena.reset();
        let p = arena.alloc(1800, 1);
        assert!(arena.pages[0].contains(p));
        let q = arena.alloc(1800, 1);
        assert!(arena.pages[0].contains(q), "page 0 still has room");
        let r = arena.alloc(1800, 1);
        assert!(arena.pages.len() == 2 && arena.pages[1].contains(r));
    }

    #[test]
    fn old_page_tail_is_reused() {
        let mut arena = Arena::new();
        arena.alloc(2000, 1);
        arena.alloc(1900, 1); // page 0 tail: 196 bytes
        arena.alloc(2000, 1);
        arena.alloc(2000, 1); // page 1 tail: 96 bytes
        let small = arena.alloc(150, 1);
        assert!(arena.pages[0].contains(small), "tail of page 0 has room");
    }

    #[test]
    fn large_block_is_contiguous_and_freed() {
        let mut arena = Arena::new();
        let p = arena.alloc(10_000, 8);
        fill(p, 10_000, 7);
        assert_eq!(arena.large.len(), 1);
        arena.free(p, 10_000);
        assert!(arena.large.is_empty());
    }

    #[test]
    fn freeing_last_block_rewinds() {
        let mut arena = Arena::new();
        arena.alloc(100, 1);
        let b = arena.alloc(100, 1);
        arena.free(b, 100);
        assert_eq!(arena.alloc(100, 1), b);
    }

    #[test]
    fn freed_hole_is_reused_by_same_class() {
        let mut arena = Arena::new();
        let a = arena.alloc(64, 8);
        arena.alloc(8, 8);
        arena.free(a, 64);
        assert_eq!(arena.alloc(64, 8), a);
    }

    #[test]
    fn aligned_block_behind_a_misaligned_head_is_found() {
        let mut arena = Arena::new();
        let a = arena.alloc(32, 16);
        arena.alloc(1, 1);
        let b = arena.alloc(32, 1);
        arena.alloc(1, 1);
        arena.free(a, 32);
        arena.free(b, 32); // list head is b
        let p = arena.alloc(32, 16);
        if b as usize % 16 != 0 {
            assert_eq!(p, a);
            assert_eq!(arena.alloc(32, 1), b, "b stays on the list");
        }
        assert_eq!(p as usize % 16, 0);
    }

    #[test]
    fn misaligned_free_block_is_skipped() {
        let mut arena = Arena::new();
        arena.alloc(1, 1);
        let a = arena.alloc(32, 1);
        arena.alloc(8, 8);
        arena.free(a, 32);
        let p = arena.alloc(32, 16);
        assert_eq!(p as usize % 16, 0);
    }

    #[test]
    fn grow_last_block_stays_in_place() {
        let mut arena = Arena::new();
        let p = arena.alloc(64, 8);
        fill(p, 64, 3);
        let g = arena.grow(p, 64, 256, 8);
        assert_eq!(g, p);
        assert!(all(g, 64, 3));
    }

    #[test]
    fn grow_blocked_block_moves_and_keeps_data() {
        let mut arena = Arena::new();
        let p = arena.alloc(64, 8);
        fill(p, 64, 5);
        arena.alloc(8, 8);
        let g = arena.grow(p, 64, 256, 8);
        assert_ne!(g, p);
        assert!(all(g, 64, 5));
        // the old hole is recycled
        assert_eq!(arena.alloc(64, 8), p);
    }

    #[test]
    fn block_grown_in_place_past_threshold_still_grows_and_frees() {
        let mut arena = Arena::new();
        let p = arena.alloc(100, 8);
        let g = arena.grow(p, 100, 3000, 8);
        assert_eq!(g, p);
        let g2 = arena.grow(g, 3000, 6000, 8);
        assert!(arena.large.len() == 1 && all(g2, 100, 0));
        arena.free(g2, 6000);
        assert!(arena.large.is_empty());
        let q = arena.alloc(100, 8);
        let h = arena.grow(q, 100, 3000, 8);
        arena.free(h, 3000);
        assert_eq!(arena.alloc(100, 8), q, "rewound");
    }

    #[test]
    fn small_block_in_large_storage_frees_its_system_allocation() {
        let mut arena = Arena::new();
        // What alloc falls back to when a page cannot satisfy the alignment.
        let p = arena.alloc_large(64, 8192);
        arena.live_bytes += 64; // `alloc` counts; this test bypasses it
        assert_eq!(arena.large.len(), 1);
        arena.free(p, 64);
        assert!(arena.large.is_empty());
    }

    #[test]
    fn grow_small_to_large_and_large_realloc() {
        let mut arena = Arena::new();
        let p = arena.alloc(1000, 8);
        fill(p, 1000, 9);
        arena.alloc(8, 8);
        let big = arena.grow(p, 1000, 5000, 8);
        assert_eq!(arena.large.len(), 1);
        assert!(all(big, 1000, 9));
        let bigger = arena.grow(big, 5000, 20_000, 8);
        assert!(all(bigger, 1000, 9));
        assert_eq!(arena.large.len(), 1);
        assert_eq!(arena.large[0].1.size(), 20_480);
    }

    #[test]
    fn tiny_block_freed_mid_page_is_recycled() {
        let mut arena = Arena::new();
        let a = arena.alloc(4, 1);
        let _b = arena.alloc(4, 1);
        arena.free(a, 4);
        assert_eq!(arena.alloc(4, 1), a);
    }

    #[test]
    fn tiny_last_block_rewinds_and_grows_in_place() {
        let mut arena = Arena::new();
        let a = arena.alloc(3, 1);
        assert_eq!(arena.grow(a, 3, 12, 1), a);
        assert_eq!(arena.pages[0].offset, MIN_CLASS);
        arena.free(a, 12);
        assert_eq!(arena.pages[0].offset, 0);
    }

    #[test]
    fn small_element_vec_growth_is_bounded() {
        let mut arena = Arena::new();
        let (mut buf, mut cap) = (arena.alloc(1, 1), 1);
        let mut pins = Vec::new();
        while cap < 100_000 {
            pins.push(arena.alloc(1, 1)); // keeps `buf` from growing in place
            buf = arena.grow(buf, cap, cap * 2, 1);
            cap *= 2;
        }
        let used: usize = arena.pages.iter().map(|p| p.offset).sum::<usize>()
            + arena.large.iter().map(|(_, l)| l.size()).sum::<usize>();
        assert!(used <= 4 * cap, "{used} bytes used for a {cap}-byte buffer");
        let _ = buf;
    }

    #[test]
    fn reset_caps_spare_pages() {
        let mut arena = Arena::new();
        for _ in 0..2 {
            for _ in 0..MAX_SPARE_PAGES * 8 {
                arena.alloc(1800, 1);
            }
            assert!(arena.pages.len() > MAX_SPARE_PAGES * 2);
            arena.reset();
            assert_eq!(arena.pages.len(), 1);
            assert_eq!(arena.spare.len(), MAX_SPARE_PAGES);
        }
        for _ in 0..MAX_SPARE_PAGES * 4 {
            arena.alloc(1800, 1); // still works past the spare pool
        }
        assert!(arena.spare.is_empty(), "spare pages are reused first");
    }

    #[test]
    fn reset_keeps_first_page_and_drops_the_rest() {
        let mut arena = Arena::new();
        let first = arena.alloc(8, 8);
        for _ in 0..3 {
            arena.alloc(1500, 1); // third one needs page 2
        }
        arena.alloc(10_000, 1);
        arena.reset();
        assert_eq!(arena.pages.len(), 1);
        assert!(arena.large.is_empty());
        assert_eq!(arena.spare.len(), 1);
        assert_eq!(arena.alloc(8, 8), first);
        for _ in 0..3 {
            arena.alloc(1500, 1);
        }
        assert!(arena.spare.is_empty(), "page 2 came from spare");
    }

    #[test]
    fn exported_grow_and_free_keep_data_and_recycle() {
        let arena = bork_arena_push();
        unsafe {
            let p = bork_arena_alloc(arena, 64, 8).cast::<u8>();
            fill(p, 64, 4);
            let wall = bork_arena_alloc(arena, 8, 8);
            let g = bork_arena_grow(arena, p.cast(), 64, 256, 8).cast::<u8>();
            assert_ne!(g, p);
            assert!(all(g, 64, 4));
            bork_arena_free(arena, g.cast(), 256);
            bork_arena_free(arena, wall, 8);
            assert_eq!(bork_arena_alloc(arena, 64, 8), p.cast(), "old hole reused");
            bork_arena_pop(arena);
        }
    }

    /// What `bufGrow` does per step (#369): allocate the bigger block, copy, free the old one. Live bytes
    /// must follow the current capacity, not the sum of every capacity, and freed blocks must be reused.
    #[test]
    fn grow_and_free_keeps_live_bytes_bounded_and_reuses_blocks() {
        let arena = bork_arena_push();
        unsafe {
            let mut cap = 16usize;
            let mut buf = bork_arena_alloc(arena, cap * 4, 4);
            // A neighbour after `buf` keeps in-place growth impossible, as in the prelude.
            let _wall = bork_arena_alloc(arena, 8, 8);
            let base = bork_arena_live_bytes(arena);
            for _ in 0..6 {
                let next = bork_arena_alloc(arena, cap * 2 * 4, 4);
                bork_arena_free(arena, buf, cap * 4);
                buf = next;
                cap *= 2;
                assert_eq!(bork_arena_live_bytes(arena), base - 16 * 4 + cap * 4, "only the current buffer is live");
            }
            // A freed block of a size class comes back instead of fresh memory.
            let hole = bork_arena_alloc(arena, 64, 8);
            bork_arena_free(arena, hole, 64);
            assert_eq!(bork_arena_alloc(arena, 64, 8), hole, "freed block reused");
            bork_arena_pop(arena);
        }
    }

    #[test]
    fn recycled_arena_starts_with_no_live_bytes() {
        let arena = bork_arena_push();
        unsafe {
            bork_arena_alloc(arena, 1024, 8);
            bork_arena_pop(arena);
            let again = bork_arena_push();
            assert_eq!(bork_arena_live_bytes(again), 0);
            bork_arena_pop(again);
        }
    }

    #[test]
    fn runtime_arena_survives_more_than_a_page() {
        let arena = bork_arena_push();
        unsafe {
            let p = bork_arena_alloc(arena, 10_000, 1).cast::<u8>();
            fill(p, 10_000, 1);
            let q = bork_arena_alloc(arena, 8, 8);
            let g = bork_arena_grow(arena, q, 8, 64, 8);
            assert!(!g.is_null());
            bork_arena_free(arena, g, 64);
            bork_arena_pop(arena);
        }
    }

    #[test]
    fn grow_honors_increased_alignment_for_page_and_large() {
        let mut arena = Arena::new();
        // Force a misaligned offset relative to 64 inside the page regardless of base address.
        arena.alloc(16, 64);
        let p = arena.alloc(32, 1);
        assert_ne!(p as usize % 64, 0, "precondition: p must not already be 64-byte aligned");
        fill(p, 32, 0xAB);
        let g = arena.grow(p, 32, 64, 64);
        assert_ne!(g, p);
        assert_eq!(g as usize % 64, 0);
        assert_eq!(arena.peak_live, 16 + 64, "moving grow peak_live excludes transient old + new");
        assert!(all(g, 32, 0xAB));
        arena.free(g, 64);

        let big = arena.alloc(PAGE_SIZE * 2, 16);
        fill(big, PAGE_SIZE * 2, 0xCD);
        let before = arena.allocated_total;
        let gbig = arena.grow(big, PAGE_SIZE * 2, PAGE_SIZE * 3, 8192);
        assert_eq!(gbig as usize % 8192, 0);
        assert_eq!(arena.large[0].1.align(), 8192);
        assert_eq!(arena.allocated_total, before + PAGE_SIZE * 3);
        assert!(all(gbig, PAGE_SIZE * 2, 0xCD));
        assert_eq!(arena.large.len(), 1);
        assert_eq!(arena.large_bytes, PAGE_SIZE * 3);
        arena.free(gbig, PAGE_SIZE * 3);
        assert_eq!(arena.large_bytes, 0);
        assert!(arena.large.is_empty());
    }

    #[test]
    fn hot_metadata_sizes() {
        use std::mem::size_of;
        assert_eq!(size_of::<BlockRef>(), 2 * size_of::<usize>());
        assert_eq!(
            size_of::<SmallPayload>(),
            (2 * SMALL_BLOCKS + 2) * size_of::<usize>()
        );
        #[cfg(target_pointer_width = "64")]
        {
            assert!(
                size_of::<ArenaControl>() <= 64,
                "ArenaControl is {} bytes",
                size_of::<ArenaControl>()
            );
            assert!(
                size_of::<Payload>() <= 112,
                "Payload is {} bytes",
                size_of::<Payload>()
            );
        }
    }

    #[test]
    fn control_table_growth_is_bounded() {
        std::thread::spawn(|| {
            let mut round_caps = Vec::new();
            for _ in 0..5 {
                let mut arenas = Vec::with_capacity(1000);
                let mut max_cap = 0;
                for _ in 0..1000 {
                    let a = unsafe { bork_arena_create_dynamic(std::ptr::null_mut(), 0) };
                    arenas.push(a);
                    let cap = RUNTIME.with(|r| r.borrow().controls.capacity());
                    max_cap = max_cap.max(cap);
                }
                for a in arenas {
                    unsafe { bork_arena_release_strong(a) };
                }
                assert_eq!(control_count(), 1, "only DomainRoot must remain");
                round_caps.push(max_cap);
            }
            assert!(
                round_caps[4] <= round_caps[0] * 2 + 16,
                "control table grew across steady rounds: {round_caps:?}"
            );
        })
        .join()
        .unwrap();
    }

    #[test]
    fn dead_control_with_weak_drops_payload() {
        std::thread::spawn(|| unsafe {
            let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
            let id = ArenaId::from_token(a);
            bork_arena_retain_weak(a);
            bork_arena_release_strong(a);
            RUNTIME.with(|r| {
                let r = r.borrow();
                let c = r.controls.get(&id).expect("weak keeps control alive");
                assert_eq!(c.state, ArenaState::Dead);
                assert!(c.payload.is_none(), "dead control must not hold payload");
                assert_eq!(c.weak_count, 1);
            });
            bork_arena_release_weak(a);
            assert!(!RUNTIME.with(|r| r.borrow().controls.contains_key(&id)));
        })
        .join()
        .unwrap();
    }

    #[test]
    #[should_panic(expected = "weak reference target must be dynamic")]
    fn weak_reference_target_must_be_dynamic() {
        let lexical = bork_arena_push();
        with_control_mut(lexical, add_weak_target);
    }
}

#[cfg(all(test, feature = "debug-runtime"))]
mod debug_tests {
    use super::*;
    #[test]
    fn mirrors_lifetime_reset_and_payload() {
        let owner = bork_arena_push();
        let before = debug::test_arenas();
        let record = before.iter().find(|a| a.id == owner.addr()).unwrap();
        assert_eq!(record.state, 0);
        assert_eq!(record.used, 0);
        let first_base = unsafe { (*(record.pages as *const debug::DebugPage)).base };
        unsafe {
            bork_arena_alloc(owner, 9, 1);
        }
        assert_eq!(
            debug::test_arenas()
                .iter()
                .find(|a| a.id == owner.addr())
                .unwrap()
                .used,
            MIN_CLASS, // a 9-byte request occupies a whole minimum block
        );
        let new = unsafe { bork_arena_reset(owner) };
        assert_ne!(new, owner);
        let records = debug::test_arenas();
        assert!(!records.iter().any(|a| a.id == owner.addr()));
        let reused = records.iter().find(|a| a.id == new.addr()).unwrap();
        assert_eq!(
            unsafe { (*(reused.pages as *const debug::DebugPage)).base },
            first_base
        );
        unsafe {
            bork_arena_pop(new);
        }
    }
    #[test]
    fn mirrors_every_page_and_large_block() {
        let owner = bork_arena_push();
        unsafe {
            bork_arena_alloc(owner, 1500, 1);
            bork_arena_alloc(owner, 1500, 1);
            bork_arena_alloc(owner, 1500, 1);
            bork_arena_alloc(owner, 10_000, 1);
        }
        let records = debug::test_arenas();
        let a = records.iter().find(|a| a.id == owner.addr()).unwrap();
        assert_eq!(a.page_count, 3);
        assert_eq!(a.used, 3000 + 1500 + 12_288);
        let pages = unsafe { std::slice::from_raw_parts(a.pages as *const debug::DebugPage, 3) };
        assert_eq!(pages[0].used, 3000);
        assert_eq!(pages[2].capacity, 12_288);
        unsafe {
            bork_arena_pop(owner);
        }
    }
    #[test]
    fn retains_dead_weak_metadata() {
        let arena = unsafe { bork_arena_create_dynamic(std::ptr::null_mut(), 0) };
        unsafe {
            bork_arena_retain_weak(arena);
            bork_arena_release_strong(arena);
        }
        let records = debug::test_arenas();
        let a = records.iter().find(|a| a.id == arena.addr()).unwrap();
        assert_eq!(
            (a.state, a.strong_count, a.weak_count, a.page_count),
            (2, 0, 1, 0)
        );
        unsafe {
            bork_arena_release_weak(arena);
        }
        assert!(!debug::test_arenas().iter().any(|a| a.id == arena.addr()));
    }
}
