use super::*;

fn in_fresh_thread<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    std::thread::spawn(move || with_force_paged(false, f)).join().unwrap()
}

fn with_force_paged<R>(force: bool, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            FORCE_PAGED_OVERRIDE.set(self.0);
        }
    }
    let _reset = Reset(FORCE_PAGED_OVERRIDE.replace(Some(force)));
    f()
}

fn fill(ptr: *mut u8, n: usize, v: u8) {
    unsafe { std::ptr::write_bytes(ptr, v, n) };
}

fn all(ptr: *mut u8, n: usize, v: u8) -> bool {
    unsafe { std::slice::from_raw_parts(ptr, n) }
        .iter()
        .all(|b| *b == v)
}

fn class_pages_initialized() -> usize {
    RUNTIME.with(|r| r.borrow().pool.classes.iter().filter(|c| c.is_some()).count())
}

fn class_live_bytes() -> usize {
    RUNTIME.with(|r| {
        r.borrow()
            .pool
            .classes
            .iter()
            .filter_map(|c| c.as_ref())
            .map(|a| a.live_bytes)
            .sum()
    })
}

fn small_pool_counters() -> (usize, usize, usize) {
    RUNTIME.with(|r| {
        let p = &r.borrow().pool;
        (p.small_live, p.small_peak_live, p.small_allocated)
    })
}

fn payload_shape(arena: *mut c_void) -> (usize, bool, usize) {
    with_control(arena, |c| {
        let p = c.payload.as_deref().expect("payload");
        (p.small.len as usize, p.paged.is_some(), p.small.live)
    })
}

fn same_class_page(class: usize, a: *mut u8, b: *mut u8) -> bool {
    RUNTIME.with(|r| {
        r.borrow().pool.classes[class]
            .as_ref()
            .is_some_and(|arena| arena.pages.iter().any(|p| p.contains(a) && p.contains(b)))
    })
}

// --- Group A: class selection, lazy init, promotion ---

#[test]
fn class_selection_covers_range_and_rejects_overflow() {
    assert_eq!(small_class(0, 1), Some(0));
    assert_eq!(small_class(1, 1), Some(0));
    assert_eq!(small_class(16, 16), Some(0));
    assert_eq!(small_class(17, 1), Some(1));
    assert_eq!(small_class(32, 32), Some(1));
    assert_eq!(small_class(33, 1), Some(2));
    assert_eq!(small_class(64, 64), Some(2));
    assert_eq!(small_class(128, 128), Some(3));
    assert_eq!(small_class(256, 256), Some(4));
    assert_eq!(small_class(512, 512), Some(5));
    assert_eq!(small_class(1024, 1024), Some(6));
    assert_eq!(small_class(2048, 2048), Some(7));
    assert_eq!(small_class(1, 2048), Some(7));
    assert_eq!(small_class(2049, 1), None);
    assert_eq!(small_class(16, 4096), None);
    assert_eq!(small_class(usize::MAX, 1), None);
    assert_eq!(small_class(usize::MAX, 4096), None);
    assert_eq!(small_class(0, 4096), None);
}

#[test]
fn classes_initialize_lazily_and_force_paged_creates_none() {
    in_fresh_thread(|| unsafe {
        assert_eq!(class_pages_initialized(), 0);
        let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        assert_eq!(class_pages_initialized(), 0);
        assert_eq!(payload_shape(a), (0, false, 0));

        let p = bork_arena_alloc(a, 24, 8).cast::<u8>();
        assert_eq!(class_pages_initialized(), 1);
        assert_eq!(p as usize % 32, 0);
        let q = bork_arena_alloc(a, 500, 8).cast::<u8>();
        assert_eq!(class_pages_initialized(), 2);
        assert_eq!(q as usize % 512, 0);
        bork_arena_release_strong(a);
    });

    in_fresh_thread(|| unsafe {
        with_force_paged(true, || {
            let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
            assert_eq!(payload_shape(a).1, true);
            bork_arena_alloc(a, 24, 8);
            bork_arena_alloc(a, 500, 8);
            assert_eq!(class_pages_initialized(), 0);
            bork_arena_release_strong(a);
        });
    });
}

#[test]
fn small_arenas_share_class_page_without_private_page() {
    in_fresh_thread(|| unsafe {
        let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let b = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let pa = bork_arena_alloc(a, 20, 4).cast::<u8>();
        let pb = bork_arena_alloc(b, 20, 4).cast::<u8>();
        assert!(same_class_page(1, pa, pb));
        assert_eq!(payload_shape(a).1, false);
        assert_eq!(payload_shape(b).1, false);
        let pages = RUNTIME.with(|r| r.borrow().pool.classes[1].as_ref().unwrap().pages.len());
        assert_eq!(pages, 1);
        bork_arena_release_strong(a);
        bork_arena_release_strong(b);
    });
}

#[test]
fn promotion_by_slot_limit_size_and_align_keeps_existing_blocks() {
    // P1: fifth live block promotes.
    in_fresh_thread(|| unsafe {
        let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let mut ptrs = Vec::new();
        for i in 0..SMALL_BLOCKS {
            let p = bork_arena_alloc(a, 20, 4).cast::<u8>();
            fill(p, 20, (i + 1) as u8);
            ptrs.push(p);
        }
        assert_eq!(payload_shape(a).1, false);
        let fifth = bork_arena_alloc(a, 20, 4).cast::<u8>();
        assert_eq!(payload_shape(a).1, true);
        assert_eq!(payload_shape(a).0, SMALL_BLOCKS);
        assert!(!ptrs.contains(&fifth));
        for (i, p) in ptrs.iter().enumerate() {
            assert!(all(*p, 20, (i + 1) as u8));
        }
        bork_arena_release_strong(a);
        assert_eq!(class_live_bytes(), 0);
        assert_eq!(small_pool_counters().0, 0);
    });

    // P2a: size > 2048 promotes.
    in_fresh_thread(|| unsafe {
        let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let p = bork_arena_alloc(a, 32, 8).cast::<u8>();
        fill(p, 32, 0x33);
        let big = bork_arena_alloc(a, 2049, 8).cast::<u8>();
        assert_eq!(payload_shape(a).1, true);
        assert_eq!(payload_shape(a).0, 1);
        assert_ne!(p, big);
        assert!(all(p, 32, 0x33));
        bork_arena_release_strong(a);
        assert_eq!(class_live_bytes(), 0);
    });

    // P2b: align > 2048 promotes.
    in_fresh_thread(|| unsafe {
        let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let p = bork_arena_alloc(a, 32, 8).cast::<u8>();
        fill(p, 32, 0x44);
        let aligned = bork_arena_alloc(a, 16, 4096).cast::<u8>();
        assert_eq!(aligned as usize % 4096, 0);
        assert_eq!(payload_shape(a).1, true);
        assert!(all(p, 32, 0x44));
        bork_arena_release_strong(a);
        assert_eq!(class_live_bytes(), 0);
    });
}

// --- Group B: free, reuse, grow, alignment, zero-sized ---

#[test]
fn free_reuses_block_across_arenas_with_stronger_alignment() {
    in_fresh_thread(|| unsafe {
        let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let p = bork_arena_alloc(a, 40, 1).cast::<u8>();
        assert_eq!(p as usize % 64, 0, "class block must be aligned to cap");
        bork_arena_free(a, p.cast(), 40);
        assert_eq!(class_live_bytes(), 0);
        assert_eq!(small_pool_counters().0, 0);

        let b = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let q = bork_arena_alloc(b, 64, 64).cast::<u8>();
        assert_eq!(q, p);
        assert_eq!(q as usize % 64, 0);
        bork_arena_release_strong(a);
        bork_arena_release_strong(b);
        assert_eq!(class_live_bytes(), 0);
    });
}

#[test]
fn grow_in_place_across_classes_to_paged_and_after_promotion() {
    in_fresh_thread(|| unsafe {
        let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let p = bork_arena_alloc(a, 20, 4).cast::<u8>();
        fill(p, 20, 0x11);
        assert_eq!(class_live_bytes(), 32);
        assert_eq!(bork_arena_live_bytes(a), 20);

        // In-place grow within class 32.
        let p2 = bork_arena_grow(a, p.cast(), 20, 32, 32).cast::<u8>();
        assert_eq!(p2, p);
        assert!(all(p2, 20, 0x11));
        assert_eq!(class_live_bytes(), 32);
        assert_eq!(bork_arena_live_bytes(a), 32);

        // Moving grow to class 128.
        let p3 = bork_arena_grow(a, p2.cast(), 32, 100, 8).cast::<u8>();
        assert_ne!(p3, p2);
        assert!(all(p3, 20, 0x11));
        assert_eq!(class_live_bytes(), 128);
        assert_eq!(bork_arena_live_bytes(a), 100);
        assert_eq!(payload_shape(a).1, false);

        // Moving grow Small -> Paged.
        let p4 = bork_arena_grow(a, p3.cast(), 100, 3000, 8).cast::<u8>();
        assert_ne!(p4, p3);
        assert!(all(p4, 20, 0x11));
        assert_eq!(class_live_bytes(), 0);
        assert_eq!(payload_shape(a).0, 0);
        assert_eq!(payload_shape(a).1, true);
        assert_eq!(bork_arena_live_bytes(a), 3000);

        // Grow a Paged block after promotion.
        let p5 = bork_arena_grow(a, p4.cast(), 3000, 6000, 8).cast::<u8>();
        assert!(all(p5, 20, 0x11));
        assert_eq!(bork_arena_live_bytes(a), 6000);
        bork_arena_release_strong(a);
    });

    // Grow an existing Small block AFTER promotion by slot limit.
    in_fresh_thread(|| unsafe {
        let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let first = bork_arena_alloc(a, 20, 4).cast::<u8>();
        fill(first, 20, 0x5A);
        for _ in 0..SMALL_BLOCKS {
            bork_arena_alloc(a, 20, 4);
        }
        assert_eq!(payload_shape(a).1, true);
        let grown = bork_arena_grow(a, first.cast(), 20, 200, 8).cast::<u8>();
        assert_ne!(grown, first);
        assert!(all(grown, 20, 0x5A));
        assert_eq!(payload_shape(a).0, SMALL_BLOCKS - 1);
        bork_arena_release_strong(a);
        assert_eq!(class_live_bytes(), 0);
        assert_eq!(small_pool_counters().0, 0);
    });
}

#[test]
fn replacing_one_of_four_blocks_does_not_promote() {
    in_fresh_thread(|| unsafe {
        let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let mut ptrs = Vec::new();
        for i in 0..SMALL_BLOCKS {
            let p = bork_arena_alloc(a, 16, 8).cast::<u8>();
            fill(p, 16, i as u8 + 1);
            ptrs.push(p);
        }
        assert_eq!(payload_shape(a), (4, false, 64));
        let grown = bork_arena_grow(a, ptrs[1].cast(), 16, 64, 8).cast::<u8>();
        assert_ne!(grown, ptrs[1]);
        assert!(all(grown, 16, 2));
        assert_eq!(payload_shape(a), (4, false, 64 - 16 + 64));
        assert_eq!(class_live_bytes(), 3 * 16 + 64);
        bork_arena_release_strong(a);
        assert_eq!(class_live_bytes(), 0);
    });
}

#[test]
fn zero_sized_alloc_free_and_moving_grow_match_contract() {
    in_fresh_thread(|| unsafe {
        let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let p = bork_arena_alloc(a, 0, 1).cast::<u8>();
        let expected_after_alloc = if cfg!(feature = "debug-runtime") { MIN_CLASS } else { 0 };
        assert_eq!(bork_arena_live_bytes(a), expected_after_alloc);
        assert_eq!(class_live_bytes(), MIN_CLASS);
        // free(ptr, 0) is a no-op; block remains until grow or arena destruction.
        bork_arena_free(a, p.cast(), 0);
        assert_eq!(class_live_bytes(), MIN_CLASS);
        // Moving grow returns the old 16 B block to class 0 immediately.
        let q = bork_arena_grow(a, p.cast(), 0, 64, 8).cast::<u8>();
        assert_ne!(q, p);
        assert_eq!(class_live_bytes(), 64);
        assert_eq!(bork_arena_live_bytes(a), 64);
        let b = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let reused = bork_arena_alloc(b, 8, 8).cast::<u8>();
        assert_eq!(reused, p, "old zero-sized block must be returned immediately");
        bork_arena_free(a, q.cast(), 64);
        assert_eq!(bork_arena_live_bytes(a), 0);
        bork_arena_release_strong(b);
        bork_arena_release_strong(a);
        assert_eq!(class_live_bytes(), 0);
        assert_eq!(small_pool_counters().0, 0);
    });
}

#[test]
fn moving_small_grow_counts_full_new_block_in_allocated_bytes() {
    in_fresh_thread(|| unsafe {
        let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let p = bork_arena_alloc(a, 16, 8);
        let q = bork_arena_grow(a, p, 16, 64, 8);
        assert_ne!(q, p);
        assert_eq!(bork_arena_live_bytes(a), 64);
        let snap = RUNTIME.with(|r| r.borrow().stats_snapshot());
        assert_eq!(snap.allocated_bytes, 80, "16 B original + 64 B copied block");
        assert_eq!(snap.peak_live_bytes, 64);
        bork_arena_release_strong(a);
    });
}

#[test]
fn grow_past_small_alignment_promotes_even_when_pointer_is_already_aligned() {
    #[repr(align(4096))]
    struct AlignedPage([u8; 4096]);
    // Declared before `pool` so it outlives the pool's free-list reference on drop.
    let mut buf = AlignedPage([0; 4096]);
    let buf_ptr = buf.0.as_mut_ptr();
    let mut pool = ArenaPool::new(false);
    pool.classes[7]
        .get_or_insert_with(Arena::new)
        .push_free(buf_ptr, 7);
    let mut payload = Payload::empty();
    pool.dynamic_small += 1;
    let p = payload.alloc(&mut pool, 1, 2048);
    assert_eq!((p, p as usize % 4096), (buf_ptr, 0));
    let q = payload.grow(&mut pool, p, 1, 2, 4096);
    assert!(payload.paged.is_some(), "align > 2048 must promote even if ptr % 4096 == 0");
    assert_eq!(q as usize % 4096, 0);
    assert_ne!(q, p);
}

#[test]
fn paged_moving_grow_from_zero_sized_block_releases_old_bytes() {
    in_fresh_thread(|| unsafe {
        with_force_paged(true, || {
            let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
            let p = bork_arena_alloc(a, 0, 1);
            let _wall = bork_arena_alloc(a, 8, 8);
            let wall_bytes = block_size(8);
            let q = bork_arena_grow(a, p, 0, 64, 8);
            assert_ne!(q, p);
            assert_eq!(bork_arena_live_bytes(a), 64 + wall_bytes);
            bork_arena_release_strong(a);
        });
    });
}

// --- Group C: destruction, isolation, Weak, DynamicScoped ---

#[test]
fn destroying_arena_a_does_not_corrupt_neighbor_b_on_same_page() {
    in_fresh_thread(|| unsafe {
        let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let b = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let pa = bork_arena_alloc(a, 64, 8).cast::<u8>();
        let pb = bork_arena_alloc(b, 64, 8).cast::<u8>();
        assert!(same_class_page(2, pa, pb));
        fill(pa, 64, 0xAA);
        fill(pb, 64, 0xBB);
        bork_arena_release_strong(a);
        assert!(all(pb, 64, 0xBB));
        // Reallocate into A's freed block from C and overwrite it; B must stay intact.
        let c = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let pc = bork_arena_alloc(c, 64, 8).cast::<u8>();
        assert_eq!(pc, pa);
        fill(pc, 64, 0xCC);
        assert!(all(pb, 64, 0xBB));
        bork_arena_release_strong(c);
        bork_arena_release_strong(b);
        assert_eq!(class_live_bytes(), 0);
    });
}

#[test]
fn dynamic_scoped_keeps_small_and_promoted_blocks_until_parent_drops() {
    in_fresh_thread(|| unsafe {
        let lex = bork_arena_push();
        let sc = bork_arena_create_dynamic(lex, 1);
        let p = bork_arena_alloc(sc, 32, 8).cast::<u8>();
        fill(p, 32, 0x77);
        assert_eq!(payload_shape(sc).1, false);
        bork_arena_release_strong(sc);
        assert_eq!(class_live_bytes(), 0);
        assert_eq!(small_pool_counters().0, 0);

        let sc2 = bork_arena_create_dynamic(lex, 1);
        let q = bork_arena_alloc(sc2, 32, 8).cast::<u8>();
        fill(q, 32, 0x88);
        let _big = bork_arena_alloc(sc2, 3000, 8);
        assert_eq!(payload_shape(sc2).1, true);
        assert!(all(q, 32, 0x88));
        bork_arena_release_strong(sc2);
        assert_eq!(class_live_bytes(), 0);
        bork_arena_pop(lex);
    });
}

#[test]
#[should_panic(expected = "domain root has no allocatable payload")]
fn domain_root_rejects_allocations() {
    let root = bork_arena_root();
    alloc_internal(root, 16, 8);
}

// --- Group D: accounting ---

#[test]
fn logical_and_physical_accounting_stay_separate_and_match_paged() {
    let run_seq = |force_paged: bool| {
        in_fresh_thread(move || unsafe {
            with_force_paged(force_paged, || {
                let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
                let p = bork_arena_alloc(a, 20, 4);
                let mut log = vec![bork_arena_live_bytes(a)];
                let p = bork_arena_grow(a, p, 20, 30, 4);
                log.push(bork_arena_live_bytes(a));
                let p = bork_arena_grow(a, p, 30, 100, 8);
                log.push(bork_arena_live_bytes(a));
                bork_arena_free(a, p, 100);
                log.push(bork_arena_live_bytes(a));
                let (s_live, s_peak, s_alloc) = small_pool_counters();
                if !force_paged {
                    assert_eq!((s_live, s_peak, s_alloc), (0, 100, 130));
                    assert_eq!(class_live_bytes(), 0);
                } else {
                    assert_eq!((s_live, s_peak, s_alloc), (0, 0, 0));
                }
                bork_arena_release_strong(a);
                log
            })
        })
    };
    let small_log = run_seq(false);
    let paged_log = run_seq(true);
    assert_eq!(small_log, paged_log);
    assert_eq!(small_log, vec![20, 30, 100, 0]);
}

// --- Section 16: allocator complexity gate ---

#[test]
fn small_class_reuse_has_bounded_probes() {
    in_fresh_thread(|| {
        for class in 0..CLASSES {
            let cap = MIN_CLASS << class;
            let mut arena = Arena::new();
            let mut ptrs = Vec::new();
            for _ in 0..256 {
                let p = arena.alloc_class_block(class);
                assert_eq!(p as usize % cap, 0);
                ptrs.push(p);
            }
            // Free in mixed order.
            for i in (0..ptrs.len()).step_by(2) {
                arena.release_class_block(ptrs[i], cap);
            }
            for i in (1..ptrs.len()).step_by(2) {
                arena.release_class_block(ptrs[i], cap);
            }
            arena.free_probes = 0;
            arena.probes = 0;
            for _ in 0..256 {
                let p = arena.alloc_class_block(class);
                assert_eq!(p as usize % cap, 0);
            }
            assert_eq!(arena.free_probes, 256, "class {cap}: one free-list pop per reuse");
            assert_eq!(arena.probes, 0, "class {cap}: no page bumps during reuse");
        }
    });
}

#[test]
fn small_class_full_pages_are_not_rescanned() {
    in_fresh_thread(|| {
        for class in 0..CLASSES {
            let mut arena = Arena::new();
            let n = 512usize;
            arena.probes = 0;
            for _ in 0..n {
                arena.alloc_class_block(class);
            }
            assert!(arena.pages.len() > 1 || class == 0);
            let cap = MIN_CLASS << class;
            let max_pages = n.div_ceil((PAGE_SIZE / cap - 1).max(1));
            assert!(
                arena.pages.len() <= max_pages,
                "class {cap}: {} pages exceeds density bound {max_pages}",
                arena.pages.len()
            );
            assert!(
                arena.probes <= n,
                "class {cap}: {} probes for {n} allocs across {} pages",
                arena.probes,
                arena.pages.len()
            );
        }
    });
}

fn run_mixed_scale(total_allocs: usize) {
    in_fresh_thread(move || unsafe {
        let mut live: Vec<(*mut c_void, *mut u8, usize)> = Vec::new();
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..total_allocs {
            let r = next();
            let size = MIN_CLASS << ((r as usize) % CLASSES);
            let align = 1usize << (((r >> 8) as usize) % (size.trailing_zeros() as usize + 1));
            let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
            let p = bork_arena_alloc(a, size, align).cast::<u8>();
            assert_eq!(p as usize % align, 0);
            live.push((a, p, size));
            if live.len() > 2048 {
                let idx = (next() as usize) % live.len();
                let (old_a, _, _) = live.swap_remove(idx);
                bork_arena_release_strong(old_a);
            }
        }
        for (a, _, _) in live {
            bork_arena_release_strong(a);
        }
        assert_eq!(class_live_bytes(), 0);
        assert_eq!(small_pool_counters().0, 0);
        let (max_free_probes, max_page_probes) = RUNTIME.with(|r| {
            let r = r.borrow();
            let fp: usize = r.pool.classes.iter().filter_map(|c| c.as_ref()).map(|a| a.free_probes).sum();
            let pp: usize = r.pool.classes.iter().filter_map(|c| c.as_ref()).map(|a| a.probes).sum();
            (fp, pp)
        });
        assert!(
            max_free_probes + max_page_probes > 0,
            "expected class allocator probes for {total_allocs}"
        );
        assert!(
            max_free_probes + max_page_probes <= total_allocs * 2,
            "excessive probes for {total_allocs}: free={max_free_probes} page={max_page_probes}"
        );
    });
}

#[test]
#[cfg(not(feature = "debug-runtime"))]
fn small_allocator_mixed_classes_scale_linearly() {
    run_mixed_scale(10_000);
    run_mixed_scale(100_000);
}

#[test]
#[ignore = "explicit 1M scale check"]
fn small_allocator_mixed_classes_scale_linearly_1m() {
    run_mixed_scale(1_000_000);
}

// --- Section 18: small_arena_churn (10k live arenas x 100 rounds = 1M create/reclaim cycles) ---

#[test]
#[ignore = "explicit 1M churn benchmark"]
fn small_arena_churn() {
    in_fresh_thread(|| unsafe {
        const LIVE: usize = 10_000;
        const ROUNDS: usize = 100;
        let t0 = std::time::Instant::now();
        let mut live: Vec<*mut c_void> = Vec::with_capacity(LIVE);
        let mut seed = 0xD1B5_4A32_D192_ED03u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        let mut make_arena = |idx: usize| {
            let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
            let class = (next() as usize) % CLASSES;
            let size = MIN_CLASS << class;
            bork_arena_alloc(a, size, size);
            if idx % 32 == 0 {
                // Promote a fraction of arenas by exceeding SMALL_BLOCKS.
                for _ in 0..SMALL_BLOCKS {
                    bork_arena_alloc(a, 16, 8);
                }
            }
            a
        };

        // Phase 1: initial fill.
        for i in 0..LIVE {
            live.push(make_arena(i));
        }

        let pages_after_fill: [usize; CLASSES] = RUNTIME.with(|r| {
            let r = r.borrow();
            std::array::from_fn(|c| r.pool.classes[c].as_ref().map_or(0, |a| a.pages.len()))
        });
        let total_after_fill: usize = pages_after_fill.iter().sum();

        // Phase 2 & 3: steady-state replacement (1M cycles) + block reuse.
        let mut max_pages_total = total_after_fill;
        for round in 0..ROUNDS {
            for i in 0..LIVE {
                bork_arena_release_strong(live[i]);
                live[i] = make_arena(round * LIVE + i);
            }
            let cur_total: usize = RUNTIME.with(|r| {
                r.borrow().pool.classes.iter().filter_map(|c| c.as_ref()).map(|a| a.pages.len()).sum()
            });
            max_pages_total = max_pages_total.max(cur_total);
        }

        let mid = RUNTIME.with(|r| r.borrow().stats_snapshot());
        let (pages_end, reused_pops, page_bumps): ([usize; CLASSES], usize, usize) = RUNTIME.with(|r| {
            let r = r.borrow();
            let pages = std::array::from_fn(|c| r.pool.classes[c].as_ref().map_or(0, |a| a.pages.len()));
            let fp = r.pool.classes.iter().filter_map(|c| c.as_ref()).map(|a| a.free_probes).sum();
            let pp = r.pool.classes.iter().filter_map(|c| c.as_ref()).map(|a| a.probes).sum();
            (pages, fp, pp)
        });
        let total_end: usize = pages_end.iter().sum();

        // Phase 4: free everything.
        for a in live {
            bork_arena_release_strong(a);
        }
        let final_snap = RUNTIME.with(|r| r.borrow().stats_snapshot());
        let elapsed = t0.elapsed();

        let peak_rss_kb = std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find(|l| l.starts_with("VmHWM:"))
                    .and_then(|l| l.split_whitespace().nth(1))
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "n/a".to_owned());

        eprintln!(
            "small_arena_churn: elapsed={:.3}s peak_rss_kb={} total_arenas={} pages_after_fill={} pages_end={} max_pages={} pages_per_class={:?} reused_pops={} page_bumps={} controls_cap={} peak_controls_cap={} live_payloads={} class_live={} small_live={}",
            elapsed.as_secs_f64(),
            peak_rss_kb,
            LIVE * (ROUNDS + 1),
            total_after_fill,
            total_end,
            max_pages_total,
            pages_end,
            reused_pops,
            page_bumps,
            final_snap.controls_capacity,
            final_snap.peak_controls_capacity,
            final_snap.live_payloads,
            final_snap.class_live_bytes,
            RUNTIME.with(|r| r.borrow().pool.small_live),
        );
        // Steady-state high-water mark must stay bounded (not proportional to 1M historical arenas).
        assert!(
            total_end <= total_after_fill * 2,
            "held class pages grew unboundedly: fill={total_after_fill} end={total_end}"
        );
        assert_eq!(mid.live_payloads, LIVE + 1);
        assert_eq!(final_snap.class_live_bytes, 0);
        assert_eq!(RUNTIME.with(|r| r.borrow().pool.small_live), 0);
        assert_eq!(final_snap.live_payloads, 1);
        assert_eq!(control_count(), 1);
    });
}

// --- Section 14: M6/M7 GC integration tests (GC1-GC5) across Tracing, Rc, RcHybrid ---

const GC_POLICIES: [gc_config::GcConfig; 3] = [
    gc_config::GcConfig { mode: gc_config::GcMode::Tracing, eager: false },
    gc_config::GcConfig { mode: gc_config::GcMode::Rc, eager: false },
    gc_config::GcConfig { mode: gc_config::GcMode::RcHybrid, eager: false },
];

thread_local! {
    static DROP_HITS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

extern "C" fn record_drop(value: *mut c_void) {
    DROP_HITS.with(|v| v.borrow_mut().push(value.addr()));
}

unsafe fn make_ref_edge(from: *mut c_void, to: *mut c_void) -> *mut c_void {
    use crate::refs::*;
    let size = std::mem::size_of::<RefHandle>();
    let slot = bork_arena_alloc(from, size, std::mem::align_of::<RefHandle>());
    std::ptr::write_bytes(slot.cast::<u8>(), 0, size);
    let obj = bork_arena_alloc(to, 8, 8);
    let h = bork_ref_create_adaptive(from, to, obj);
    bork_ref_store_take_adaptive(slot.cast(), from, h);
    bork_arena_register_ref_drop(from, slot.cast());
    slot
}

fn drop_hits() -> Vec<usize> {
    DROP_HITS.with(|v| v.borrow().clone())
}

#[test]
fn gc1_small_only_scc_is_collected_across_all_policies() {
    for cfg in GC_POLICIES {
        collector_tests::collector_test(cfg, move || with_force_paged(false, || unsafe {
            DROP_HITS.with(|v| v.borrow_mut().clear());
            let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
            let b = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
            bork_arena_register_drop(a, a, Some(record_drop));
            bork_arena_register_drop(b, b, Some(record_drop));
            bork_arena_retain_weak(a);
            make_ref_edge(a, b);
            make_ref_edge(b, a);
            assert_eq!(payload_shape(a).1, false);
            assert_eq!(payload_shape(b).1, false);
            bork_arena_release_strong(a);
            bork_arena_release_strong(b);
            assert_eq!(collector::force_collect(), 2, "policy {:?}", cfg.mode);
            let mut hits = drop_hits();
            hits.sort_unstable();
            let mut expected = vec![a.addr(), b.addr()];
            expected.sort_unstable();
            assert_eq!(hits, expected, "drop glue must run once per member");
            assert_eq!(class_live_bytes(), 0);
            assert_eq!(small_pool_counters().0, 0);
            let id_a = ArenaId::from_token(a);
            RUNTIME.with(|r| {
                let r = r.borrow();
                let c = r.controls.get(&id_a).expect("weak keeps dead control");
                assert_eq!(c.state, ArenaState::Dead);
                assert!(c.payload.is_none());
                assert_eq!(c.weak_count, 1);
            });
            bork_arena_release_weak(a);
            assert!(!RUNTIME.with(|r| r.borrow().controls.contains_key(&id_a)));
        }));
    }
}

#[test]
fn gc2_mixed_small_and_promoted_scc_is_collected_across_all_policies() {
    for cfg in GC_POLICIES {
        collector_tests::collector_test(cfg, move || with_force_paged(false, || unsafe {
            let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
            let b = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
            // Small blocks on `a` before promoting `a` to Paged.
            let small_on_a = bork_arena_alloc(a, 24, 8).cast::<u8>();
            fill(small_on_a, 24, 0x22);
            let big_on_a = bork_arena_alloc(a, 3000, 8).cast::<u8>();
            fill(big_on_a, 3000, 0x55);
            assert_eq!(payload_shape(a).1, true);
            assert_eq!(payload_shape(a).0, 1);
            assert_eq!(payload_shape(b).1, false);
            make_ref_edge(a, b);
            make_ref_edge(b, a);
            bork_arena_release_strong(a);
            bork_arena_release_strong(b);
            assert_eq!(collector::force_collect(), 2, "policy {:?}", cfg.mode);
            assert_eq!(class_live_bytes(), 0);
            assert_eq!(small_pool_counters().0, 0);
        }));
    }
}

#[test]
fn gc3_live_neighbor_on_same_page_survives_scc_collection_across_all_policies() {
    for cfg in GC_POLICIES {
        collector_tests::collector_test(cfg, move || with_force_paged(false, || unsafe {
            let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
            let neighbor = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
            let b = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
            let slot_size = std::mem::size_of::<crate::refs::RefHandle>();
            let class = small_class(slot_size, std::mem::align_of::<crate::refs::RefHandle>()).unwrap();
            let s_a = make_ref_edge(a, b).cast::<u8>();
            let p_n = bork_arena_alloc(neighbor, slot_size, std::mem::align_of::<crate::refs::RefHandle>()).cast::<u8>();
            let s_b = make_ref_edge(b, a).cast::<u8>();
            fill(p_n, slot_size, 0x99);
            assert!(
                same_class_page(class, s_a, p_n) && same_class_page(class, s_b, p_n),
                "test must place neighbor and SCC nodes on the same physical class page"
            );
            bork_arena_retain_weak(neighbor);
            bork_arena_release_strong(a);
            bork_arena_release_strong(b);
            assert_eq!(collector::force_collect(), 2, "policy {:?}", cfg.mode);
            assert!(all(p_n, slot_size, 0x99));
            assert!(bork_arena_weak_upgrade(neighbor));
            bork_arena_release_strong(neighbor);
            assert_eq!(class_live_bytes(), MIN_CLASS << class);
            #[cfg(feature = "debug-runtime")]
            {
                assert!(!debug::diag::is_invalid(p_n.addr(), slot_size, neighbor.addr()));
                assert!(debug::diag::is_invalid(s_a.addr(), slot_size, a.addr()));
                assert!(debug::diag::is_invalid(s_b.addr(), slot_size, b.addr()));
            }
            // Reallocate reclaimed block from SCC into a fresh arena without touching neighbor.
            let c = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
            let p_c = bork_arena_alloc(c, slot_size, std::mem::align_of::<crate::refs::RefHandle>()).cast::<u8>();
            assert!(p_c == s_a || p_c == s_b);
            fill(p_c, slot_size, 0xEE);
            assert!(all(p_n, slot_size, 0x99));
            bork_arena_release_strong(c);
            bork_arena_release_weak(neighbor);
            bork_arena_release_strong(neighbor);
            assert_eq!(class_live_bytes(), 0);
        }));
    }
}

#[test]
fn gc4_dead_weak_never_accesses_new_owner_reusing_same_block() {
    for cfg in GC_POLICIES {
        collector_tests::collector_test(cfg, move || with_force_paged(false, || unsafe {
            let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
            let b = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
            let pa = make_ref_edge(a, b);
            let pb = make_ref_edge(b, a);
            let id_a = bork_arena_id(a);
            bork_arena_retain_weak(a);
            bork_arena_release_strong(a);
            bork_arena_release_strong(b);
            assert_eq!(collector::force_collect(), 2, "policy {:?}", cfg.mode);
            assert!(!bork_arena_weak_upgrade(a));

            let c = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
            let id_c = bork_arena_id(c);
            assert_ne!(id_a, id_c);
            let pc = bork_arena_alloc(
                c,
                std::mem::size_of::<crate::refs::RefHandle>(),
                std::mem::align_of::<crate::refs::RefHandle>(),
            );
            assert!(pc == pa || pc == pb, "expected reuse of a collected SCC block");
            assert!(!bork_arena_weak_upgrade(a), "expired Weak must never reach new arena");
            bork_arena_release_strong(c);
            bork_arena_release_weak(a);
        }));
    }
}

#[test]
fn stats_snapshot_matches_definitions_and_tracks_domain_root() {
    in_fresh_thread(|| unsafe {
        let initial = RUNTIME.with(|r| r.borrow().stats_snapshot());
        assert_eq!(initial.peak_controls, 1);
        assert_eq!(initial.live_payloads, 1);
        assert_eq!(initial.peak_payloads, 1);
        assert_eq!(initial.peak_controls_capacity, initial.controls_capacity);
        assert_eq!(initial.class_reserved_bytes, 0);
        assert_eq!(initial.class_live_bytes, 0);
        assert_eq!(initial.drop_capacity_bytes, 0);

        let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let b = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let _pa = bork_arena_alloc(a, 20, 4);
        let _pb = bork_arena_alloc(b, 20, 4);
        bork_arena_register_drop(a, a, Some(record_drop));
        let mid = RUNTIME.with(|r| r.borrow().stats_snapshot());
        assert_eq!(mid.peak_controls, 3);
        assert_eq!(mid.live_payloads, 3);
        assert_eq!(mid.peak_payloads, 3);
        assert_eq!(mid.allocated_bytes, 40);
        assert_eq!(mid.peak_live_bytes, 40);
        assert_eq!(mid.class_live_bytes, 64);
        assert_eq!(mid.class_reserved_bytes, PAGE_SIZE);
        assert!(mid.drop_capacity_bytes >= std::mem::size_of::<DropEntry>());
        assert_eq!(mid.peak_drop_capacity_bytes, mid.drop_capacity_bytes);
        // Verify meta_bytes excludes physical page data buffers and does not double-count inline class Arena.
        let expected_hm = mid.controls_capacity
            * (std::mem::size_of::<ArenaId>() + std::mem::size_of::<ArenaControl>() + 1);
        let expected_class_meta = RUNTIME.with(|r| {
            r.borrow()
                .pool
                .classes
                .iter()
                .filter_map(|c| c.as_ref())
                .map(arena_dynamic_meta)
                .sum::<usize>()
        });
        assert_eq!(
            mid.meta_bytes,
            expected_hm
                + mid.live_payloads * std::mem::size_of::<Payload>()
                + mid.drop_capacity_bytes
                + expected_class_meta
        );

        bork_arena_release_strong(a);
        bork_arena_release_strong(b);
        let after = RUNTIME.with(|r| r.borrow().stats_snapshot());
        assert_eq!(after.live_payloads, 1);
        assert_eq!(after.peak_payloads, 3);
        assert_eq!(after.class_live_bytes, 0);
        assert_eq!(after.class_reserved_bytes, PAGE_SIZE);
        assert_eq!(after.drop_capacity_bytes, 0);
        assert_eq!(after.peak_drop_capacity_bytes, mid.peak_drop_capacity_bytes);
        assert_eq!(after.peak_live_bytes, 40);
        assert_eq!((after.dynamic_small, after.dynamic_paged), (2, 0));
    });

    in_fresh_thread(|| unsafe {
        let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        bork_arena_alloc(a, 3000, 8);
        let s = RUNTIME.with(|r| r.borrow().stats_snapshot());
        assert_eq!((s.dynamic_small, s.dynamic_paged), (0, 1));
        bork_arena_release_strong(a);
    });

    in_fresh_thread(|| unsafe {
        with_force_paged(true, || {
            let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
            bork_arena_alloc(a, 20, 4);
            let s = RUNTIME.with(|r| r.borrow().stats_snapshot());
            assert_eq!(s.class_reserved_bytes, 0);
            assert_eq!(s.class_live_bytes, 0);
            assert_eq!(s.arenas, 1);
            assert_eq!((s.dynamic_small, s.dynamic_paged), (0, 1));
            bork_arena_release_strong(a);
        });
    });
}

thread_local! {
    static SCOPED_WAIT_STATE: RefCell<Option<(*mut c_void, *mut c_void, *mut u8, *mut u8)>> = const { RefCell::new(None) };
    static SCOPED_WAIT_OK: Cell<bool> = const { Cell::new(false) };
}

extern "C" fn release_scoped_children_during_parent_drop(_: *mut c_void) {
    let Some((sc_small, sc_promoted, p, q)) = SCOPED_WAIT_STATE.with(|s| s.borrow_mut().take()) else {
        return;
    };
    unsafe {
        // Both children must still hold intact bytes while the parent waits to finalize.
        let ok = all(p, 20, 0x1A) && all(q, 20, 0x2B) && class_live_bytes() == 64;
        SCOPED_WAIT_OK.set(ok);
        bork_arena_release_strong(sc_small);
        bork_arena_release_strong(sc_promoted);
    }
}

#[test]
fn gc5_dynamic_scoped_parent_waits_for_small_and_promoted_children() {
    in_fresh_thread(|| unsafe {
        SCOPED_WAIT_OK.set(false);
        let lex = bork_arena_push();
        let sc_small = bork_arena_create_dynamic(lex, 1);
        let sc_promoted = bork_arena_create_dynamic(lex, 1);
        let p = bork_arena_alloc(sc_small, 20, 4).cast::<u8>();
        let q = bork_arena_alloc(sc_promoted, 20, 4).cast::<u8>();
        bork_arena_alloc(sc_promoted, 3000, 8);
        fill(p, 20, 0x1A);
        fill(q, 20, 0x2B);
        assert_eq!(payload_shape(sc_small).1, false);
        assert_eq!(payload_shape(sc_promoted).1, true);
        SCOPED_WAIT_STATE.with(|s| *s.borrow_mut() = Some((sc_small, sc_promoted, p, q)));
        bork_arena_register_drop(lex, lex, Some(release_scoped_children_during_parent_drop));
        bork_arena_pop(lex);
        assert!(SCOPED_WAIT_OK.get(), "children must stay alive until parent drop releases them");
        assert_eq!(class_live_bytes(), 0);
        assert_eq!(small_pool_counters().0, 0);
        assert_eq!(control_count(), 1);
    });
}

// --- Section 15: diagnostic invariants D1-D5 ---

#[cfg(feature = "debug-runtime")]
#[test]
fn small_blocks_keep_page_coverage_and_owner() {
    use super::debug::diag;

    // D1: unallocated tail of physical class page is rejected.
    in_fresh_thread(|| unsafe {
        let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let p = bork_arena_alloc(a, 24, 8).cast::<u8>();
        assert!(!diag::is_invalid(p.addr(), 24, a.addr()));
        assert!(diag::is_invalid(p.addr(), 25, a.addr()), "tail beyond logical size must be rejected");
        let tail = p.add(32);
        assert!(diag::is_invalid(tail.addr(), 1, a.addr()), "unallocated class page tail must be rejected");
        // Verify debug registry exposes the single small block (ptr, logical_used, cap), not the full 4096 B page.
        let recs = debug::test_arenas();
        let rec = recs.iter().find(|r| r.id == a.addr()).unwrap();
        assert_eq!(rec.page_count, 1);
        let dp = *(rec.pages as *const debug::DebugPage);
        assert_eq!((dp.base, dp.used, dp.capacity), (p.addr(), 24, 32));
        let z = bork_arena_alloc(a, 0, 1).cast::<u8>();
        let recs = debug::test_arenas();
        let rec = recs.iter().find(|r| r.id == a.addr()).unwrap();
        let pages = std::slice::from_raw_parts(rec.pages as *const debug::DebugPage, rec.page_count);
        assert!(pages.iter().any(|d| d.base == z.addr() && d.used == 0 && d.capacity == MIN_CLASS));
        bork_arena_release_strong(a);
    });

    // D2: A frees block, B gets same address; destroying A must not invalidate B.
    in_fresh_thread(|| unsafe {
        let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let pa = bork_arena_alloc(a, 32, 8).cast::<u8>();
        bork_arena_free(a, pa.cast(), 32);
        let b = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let pb = bork_arena_alloc(b, 32, 8).cast::<u8>();
        assert_eq!(pa, pb);
        bork_arena_release_strong(a);
        assert!(!diag::is_invalid(pb.addr(), 32, b.addr()), "destroying A must not invalidate B");
        assert!(diag::is_invalid(pb.addr(), 32, a.addr()), "A must no longer own reused block");
        bork_arena_release_strong(b);
    });

    // D3: A is destroyed, B gets same address; diagnostics recognize B as new owner.
    in_fresh_thread(|| unsafe {
        let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let pa = bork_arena_alloc(a, 64, 8).cast::<u8>();
        bork_arena_release_strong(a);
        let b = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let pb = bork_arena_alloc(b, 64, 8).cast::<u8>();
        assert_eq!(pa, pb);
        assert!(!diag::is_invalid(pb.addr(), 64, b.addr()));
        assert!(diag::is_invalid(pb.addr(), 64, a.addr()));
        bork_arena_release_strong(b);
    });

    // D4: zero-sized alloc + moving grow returns old block immediately before A dies; B reuses it.
    in_fresh_thread(|| unsafe {
        let a = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let pa = bork_arena_alloc(a, 0, 1).cast::<u8>();
        let grown = bork_arena_grow(a, pa.cast(), 0, 64, 8).cast::<u8>();
        assert_ne!(grown, pa);
        assert!(diag::is_invalid(pa.addr(), 1, a.addr()), "old zero-sized block must be freed");
        let b = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let pb = bork_arena_alloc(b, 8, 8).cast::<u8>();
        assert_eq!(pb, pa);
        assert!(!diag::is_invalid(pb.addr(), 8, b.addr()));
        bork_arena_release_strong(a);
        assert!(!diag::is_invalid(pb.addr(), 8, b.addr()), "destroying A must not hurt B's reused block");
        assert!(diag::is_invalid(pb.addr(), 8, a.addr()));
        bork_arena_release_strong(b);
    });
}
