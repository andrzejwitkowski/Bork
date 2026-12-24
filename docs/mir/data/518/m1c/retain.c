/* retain.c: what one analysis of N arenas takes and leaves behind. retain N: a chain of N arenas is built before the gate opens; then its first arena is a candidate
   and an ordinary poll visits the whole chain. After it, a dead cycle of two. Prints: N, resident memory before, peak during, after, after the small one (KB), the two times (ms). */
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
typedef struct { void *control, *object; uintptr_t kind; } Ref;
void *bork_arena_create_dynamic(void *, uint8_t); void *bork_arena_alloc(void *, size_t, size_t); void bork_arena_retain_strong(void *); void bork_arena_release_strong(void *);
void bork_ref_create_adaptive_out(Ref *, void *, void *, void *); void bork_ref_store_take_adaptive_ptr(Ref *, void *, const Ref *); void bork_arena_register_ref_drop(void *, Ref *); void bork_gc_poll(void);
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }
static long kb(const char *key) { char l[256]; long v = 0; FILE *f = fopen("/proc/self/status", "r"); while (fgets(l, sizeof l, f)) if (!strncmp(l, key, strlen(key))) v = atol(l + strlen(key) + 1); fclose(f); return v; }
static void edge(void *from, void *to) { Ref h, *slot = bork_arena_alloc(from, sizeof *slot, 8); memset(slot, 0, sizeof *slot); bork_ref_create_adaptive_out(&h, from, to, bork_arena_alloc(to, 8, 8)); bork_ref_store_take_adaptive_ptr(slot, from, &h); bork_arena_register_ref_drop(from, slot); }
static double poll(void) { double t = now(); bork_gc_poll(); return now() - t; }
int main(int c, char **v) {
    long n = atol(v[1]); void *first = bork_arena_create_dynamic(0, 0), *last = first; (void)c;
    for (long i = 1; i < n; i++) { void *next = bork_arena_create_dynamic(0, 0); edge(last, next); bork_arena_release_strong(next); last = next; }
    void *a = bork_arena_create_dynamic(0, 0), *b = bork_arena_create_dynamic(0, 0); edge(b, a); poll(); /* the gate, and what its edge queued */
    bork_arena_retain_strong(first); bork_arena_release_strong(first);
    int f = open("/proc/self/clear_refs", O_WRONLY); if (f < 0 || write(f, "5", 1) != 1) return 1; close(f); /* the peak starts again from here */
    long before = kb("VmRSS:"); double large = poll(); long peak = kb("VmHWM:"), after = kb("VmRSS:");
    void *x = bork_arena_create_dynamic(0, 0), *y = bork_arena_create_dynamic(0, 0); edge(x, y); edge(y, x); bork_arena_release_strong(x); bork_arena_release_strong(y);
    double small = poll(); printf("%ld %ld %ld %ld %ld %.4f %.4f\n", n, before, peak, after, kb("VmRSS:"), large, small); fflush(stdout); _exit(0);
}
