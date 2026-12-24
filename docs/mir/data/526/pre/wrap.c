/* Counts the calls of the program into the runtime (linker --wrap). -DSKIP: a rehome hands its input through and the drop of that input right after it is left out, which is
   what the program would do if a rehome whose result goes straight into a store of the same owner were not emitted. Only valid where every rehome does. */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
typedef struct { void *control, *object; uintptr_t kind; } Ref;
static unsigned long n[5]; static int skip;
void __real_bork_ref_rehome_adaptive_out(Ref *, void *, const Ref *); void __real_bork_ref_drop_value_ptr(const Ref *); void __real_bork_ref_store_take_adaptive_ptr(Ref *, void *, const Ref *); void __real_bork_ref_clone_same_owner_out(Ref *, const Ref *);
__attribute__((destructor)) static void report(void) { if (getenv("W526")) fprintf(stderr, "rehome %lu store_take %lu clone %lu drop_value %lu\n", n[0], n[1], n[2], n[3]); }
void __wrap_bork_ref_rehome_adaptive_out(Ref *out, void *owner, const Ref *in) { n[0]++;
#ifdef SKIP
    *out = *in; skip = 1; (void)owner;
#else
    __real_bork_ref_rehome_adaptive_out(out, owner, in);
#endif
}
void __wrap_bork_ref_drop_value_ptr(const Ref *in) { n[3]++; if (skip) { skip = 0; return; } __real_bork_ref_drop_value_ptr(in); }
void __wrap_bork_ref_store_take_adaptive_ptr(Ref *slot, void *owner, const Ref *in) { n[1]++; __real_bork_ref_store_take_adaptive_ptr(slot, owner, in); }
void __wrap_bork_ref_clone_same_owner_out(Ref *out, const Ref *in) { n[2]++; __real_bork_ref_clone_same_owner_out(out, in); }
