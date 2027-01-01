// early.c FILE SECONDS - truncates, extends and overwrites a file and at once looks at what it has written through mmap(), while
// three processes next to it keep asking the Mac about the file and reading it. The program has to see what it has written, not
// what the others managed to read before that. It prints how many times it has seen the old contents.
#define _GNU_SOURCE
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

enum { SIZE = 4 << 20, PAGE = 4096, NEIGHBORS = 3 };

static void read_forever(const char *path) {
    char page[PAGE];
    struct statx about;
    int file = open(path, O_RDONLY);
    srandom(getpid());
    for (;;) {
        statx(file, "", AT_EMPTY_PATH | AT_STATX_FORCE_SYNC, STATX_BASIC_STATS, &about);
        for (int i = 0; i < 6; i++)
            if (pread(file, page, PAGE, random() % SIZE / PAGE * PAGE) < 0) _exit(1);
    }
}

static int differs(int file, long at, long length, unsigned char byte) {
    unsigned char *seen = mmap(0, SIZE, PROT_READ, MAP_SHARED, file, 0);
    long i = 0;
    while (i < length && seen[at + i] == byte) i++;
    munmap(seen, SIZE);
    return i < length;
}

int main(int count, char **args) {
    if (count < 3) return 2;
    int file = open(args[1], O_RDWR | O_CREAT | O_TRUNC, 0644);
    if (file < 0 || ftruncate(file, SIZE)) return 2;
    pid_t neighbors[NEIGHBORS];
    for (int i = 0; i < NEIGHBORS; i++)
        if (!(neighbors[i] = fork())) read_forever(args[1]);

    char *piece = malloc(SIZE);
    long rounds = 0, old = 0;
    int cut = 0;
    for (time_t end = time(0) + atoi(args[2]); time(0) < end; rounds++) {
        unsigned char byte = 1 + rounds % 250;
        long length = 100000 + random() % 900000, at = random() % (SIZE - length);
        memset(piece, byte, length);
        // Now it extends the truncated file, now it overwrites the middle of the whole one, sometimes several times in a row.
        int whole = random() % 2;
        if ((!whole || cut) && ftruncate(file, whole ? SIZE : at)) return 2;
        cut = !whole;
        if (pwrite(file, piece, length, at) != length) return 2;
        old += differs(file, at, length, byte);
    }
    for (int i = 0; i < NEIGHBORS; i++) kill(neighbors[i], SIGKILL);
    while (wait(0) > 0);
    fprintf(stderr, "written %ld times\n", rounds);
    printf("old %ld\n", old);
    return old > 0;
}
