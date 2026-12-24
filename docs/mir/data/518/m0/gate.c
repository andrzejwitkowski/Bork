/* gate.c: cost of opening the backward gate in a runtime archive. gate N STEP: N live dynamic arenas, one of STEP created ones survives. */
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
void *bork_arena_create_dynamic(void *, uint8_t); void *bork_arena_alloc(void *, size_t, size_t); void bork_arena_release_strong(void *);
void bork_ref_create_adaptive_out(void *, void *, void *, void *);
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }
static long kb(const char *key) { char l[256]; long v = 0; FILE *f = fopen("/proc/self/status", "r"); while (fgets(l, sizeof l, f)) if (!strncmp(l, key, strlen(key))) v = atol(l + strlen(key) + 1); fclose(f); return v; }
int main(int c, char **v) {
    long n = atol(v[1]), step = atol(v[2]); void **a = malloc(n * sizeof *a), *h[2][8]; double t0 = now();
    for (long i = 0; i < n; i++) { a[i] = bork_arena_create_dynamic(0, 0); for (long k = 1; k < step; k++) bork_arena_release_strong(bork_arena_create_dynamic(0, 0)); }
    void *o = bork_arena_alloc(a[0], 16, 8); long r0 = kb("VmRSS:"); double t1 = now();
    bork_ref_create_adaptive_out(h[0], a[n - 1], a[0], o); double t2 = now(); /* from the newest arena to the oldest: opens the gate */
    bork_ref_create_adaptive_out(h[1], a[n - 1], a[0], o); double t3 = now();
    printf("%ld %ld %.3f %.6f %.6f %ld %ld\n", n, step, t1 - t0, t2 - t1, t3 - t2, r0, kb("VmHWM:")); fflush(stdout);
#ifdef COUNT
    exit(0); /* the counters report at exit */
#else
    _exit(0);
#endif
}
