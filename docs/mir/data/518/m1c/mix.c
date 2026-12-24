/* mix.c: the opening of the gate when only a part of the controls belongs to D. mix N SHARE REST: N controls, SHARE percent of them live dynamic arenas; the rest
   lexical arenas (REST l), dead ones whose controls weak leases keep (d), or both in turns (b). Prints: N, share, in D, ms, resident memory before (KB), the peak while the gate opens, after. */
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
void *bork_arena_create_dynamic(void *, uint8_t); void *bork_arena_push(void); void *bork_arena_alloc(void *, size_t, size_t); void bork_arena_retain_weak(void *); void bork_arena_release_strong(void *);
void bork_ref_create_adaptive_out(void *, void *, void *, void *);
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }
static long kb(const char *key) { char l[256]; long v = 0; FILE *f = fopen("/proc/self/status", "r"); while (fgets(l, sizeof l, f)) if (!strncmp(l, key, strlen(key))) v = atol(l + strlen(key) + 1); fclose(f); return v; }
int main(int c, char **v) {
    long n = atol(v[1]), share = atol(v[2]), in_d = 0, other = 0; void *first = 0, *last = 0, *h[8]; (void)c;
    for (long i = 0; i < n; i++)
        if (i * share / 100 != (i + 1) * share / 100 || i == 0 || i == n - 1) { last = bork_arena_create_dynamic(0, 0); if (!first) first = last; in_d++; }
        else if (v[3][0] == 'l' || (v[3][0] == 'b' && (other++ & 1))) bork_arena_push();
        else { void *x = bork_arena_create_dynamic(0, 0); bork_arena_retain_weak(x); bork_arena_release_strong(x); }
    void *o = bork_arena_alloc(first, 16, 8); int f = open("/proc/self/clear_refs", O_WRONLY); if (f < 0 || write(f, "5", 1) != 1) return 1; close(f);
    long before = kb("VmRSS:"); double t = now(); bork_ref_create_adaptive_out(h, last, first, o); t = now() - t;
    printf("%ld %ld %ld %.4f %ld %ld %ld\n", n, share, in_d, t, before, kb("VmHWM:"), kb("VmRSS:")); fflush(stdout); _exit(0);
}
