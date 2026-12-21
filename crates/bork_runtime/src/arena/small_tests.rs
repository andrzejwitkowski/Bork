use super::*;

fn in_fresh_thread<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    std::thread::spawn(f).join().unwrap()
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
        let b = bork_arena_create_dynamic(std::ptr::null_mut(), 0);
        let reused = bork_arena_alloc(b, 8, 8).cast::<u8>();
        assert_eq!(reused, p, "old zero-sized block must be returned immediately");
        bork_arena_release_strong(b);
        bork_arena_release_strong(a);
        assert_eq!(class_live_bytes(), 0);
        assert_eq!(small_pool_counters().0, 0);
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
                    assert_eq!((s_live, s_peak, s_alloc), (0, 100, 100));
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
            let n = 512;
            arena.probes = 0;
            for _ in 0..n {
                arena.alloc_class_block(class);
            }
            assert!(arena.pages.len() > 1 || class == 0);
            assert!(
                arena.probes <= n,
                "class {}: {} probes for {n} allocs across {} pages",
                MIN_CLASS << class,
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
