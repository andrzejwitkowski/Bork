/* rare.c: the two maps the programs hardly use. Prints the ns per arena of the timed part.
   many N R: under a certificate, N arenas get one lease more and lose it again, R times. More than 8 changed arenas are kept in `Memo::many`, up to 1024.
   seen N R: a dead ring of N arenas is collected, R times; the poll alone is timed. `destroy_set` puts every arena of the ring into `seen`. */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
typedef struct { void *control, *object; uintptr_t kind; } Ref;
void *bork_arena_create_dynamic(void *, uint8_t); void *bork_arena_alloc(void *, size_t, size_t); void bork_arena_retain_strong(void *); void bork_arena_release_strong(void *);
void bork_ref_create_adaptive_out(Ref *, void *, void *, void *); void bork_ref_store_take_adaptive_ptr(Ref *, void *, const Ref *); void bork_arena_register_ref_drop(void *, Ref *); void bork_gc_poll_tracked(void);
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e9 + t.tv_nsec; }
static void *arena(void) { return bork_arena_create_dynamic(0, 0); }
static void edge(void *from, void *to) { Ref h, *slot = bork_arena_alloc(from, sizeof *slot, 8); memset(slot, 0, sizeof *slot); bork_ref_create_adaptive_out(&h, from, to, bork_arena_alloc(to, 8, 8)); bork_ref_store_take_adaptive_ptr(slot, from, &h); bork_arena_register_ref_drop(from, slot); }
int main(int c, char **v) {
    long n = atol(v[2]), rounds = atol(v[3]); void **a = malloc(n * sizeof *a); double spent = 0; (void)c;
    void *held = arena(), *owner = arena(); edge(owner, held); /* opens the gate */ bork_gc_poll_tracked();
    if (v[1][0] == 'm') {
        for (long i = 0; i < n; i++) a[i] = arena();
        edge(a[1], a[0]); /* the owner hint points here now, so nothing short of an analysis proves `held` */
        bork_arena_release_strong(held); bork_gc_poll_tracked(); /* no garbage: certified */
        double t = now();
        for (long r = 0; r < rounds; r++) { for (long i = 0; i < n; i++) bork_arena_retain_strong(a[i]); for (long i = 0; i < n; i++) bork_arena_release_strong(a[i]); }
        spent = now() - t;
        /* the work that waits is settled by the certificate if it still holds */
        t = now(); bork_gc_poll_tracked(); fprintf(stderr, "last poll %.0f ns\n", now() - t);
    } else for (long r = 0; r < rounds; r++) {
        for (long i = 0; i < n; i++) a[i] = arena();
        for (long i = 0; i < n; i++) edge(a[i], a[(i + 1) % n]);
        for (long i = 0; i < n; i++) bork_arena_release_strong(a[i]);
        double t = now(); bork_gc_poll_tracked(); spent += now() - t;
    }
    printf("%.3f\n", spent / (double)(n * rounds)); fflush(stdout); if (getenv("BORK_ARENA_STATS")) exit(0); _exit(0);
}
