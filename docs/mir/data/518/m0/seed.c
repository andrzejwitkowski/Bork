/* seed.c: fixes the random keys of the runtime's maps without touching the archive (LD_PRELOAD). M518_SEED: the seed; M518_TELL: say when it is asked. */
#include <stdint.h>
#include <stdlib.h>
#include <sys/types.h>
#include <unistd.h>
ssize_t getrandom(void *p, size_t n, unsigned f) {
    uint64_t x = strtoull(getenv("M518_SEED") ? getenv("M518_SEED") : "0", 0, 10); (void)f;
    if (getenv("M518_TELL")) (void)!write(2, "asked\n", 6);
    for (size_t i = 0; i < n; i++) { x += 0x9e3779b97f4a7c15u; uint64_t z = x; z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9u; z = (z ^ (z >> 27)) * 0x94d049bb133111ebu; ((uint8_t *)p)[i] = z >> 56; }
    return n;
}
