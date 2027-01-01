// twice.c FILE SECONDS - writes one page in two ways at once, io_submit with O_DIRECT and the usual pwrite, and then in a
// third one, through mmap and msync. Others read it and keep asking about the file. Once a write is over, Linux must have
// what the Mac has, and the time of the file cannot be the old one. Prints how many times it was not so.
#define _GNU_SOURCE
#include <fcntl.h>
#include <linux/aio_abi.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

enum { PAGES = 8, PAGE = 4096 };

static const char *path;
static volatile unsigned char *seen;

static void *read_forever(void *from) {
    for (long page = (long)from;; page++) (void)seen[page % PAGES * PAGE];
}

static void *ask_forever(void *none) {
    struct stat about;
    for (;;) stat(path, &about);
    return none;
}

static long now(void) {
    struct timespec time;
    clock_gettime(CLOCK_MONOTONIC, &time);
    return time.tv_sec * 1000000000L + time.tv_nsec;
}

static int late(void) {
    struct stat about;
    struct statx fresh;
    stat(path, &about);
    statx(AT_FDCWD, path, AT_STATX_FORCE_SYNC, STATX_MTIME, &fresh);
    return about.st_mtim.tv_nsec != fresh.stx_mtime.tv_nsec;
}

int main(int count, char **args) {
    if (count < 3) return 2;
    path = args[1];
    int file = open(path, O_RDWR | O_CREAT | O_TRUNC, 0644), direct = open(path, O_RDWR | O_DIRECT);
    unsigned char *first = aligned_alloc(PAGE, PAGE), *second = aligned_alloc(PAGE, PAGE), *real = aligned_alloc(PAGE, PAGE);
    aio_context_t queue = 0;
    if (file < 0 || direct < 0 || ftruncate(file, PAGES * PAGE) || syscall(SYS_io_setup, 1, &queue)) return 2;
    seen = mmap(0, PAGES * PAGE, PROT_READ | PROT_WRITE, MAP_SHARED, file, 0);
    pthread_t thread;
    pthread_create(&thread, 0, read_forever, (void *)0);
    pthread_create(&thread, 0, read_forever, (void *)(PAGES / 2));
    pthread_create(&thread, 0, ask_forever, 0);

    long rounds = 0, old = 0, times = 0;
    for (time_t end = time(0) + atoi(args[2]); time(0) < end; rounds++) {
        long at = random() % PAGES * PAGE;
        memset(first, 1 + rounds % 120, PAGE);
        memset(second, 128 + rounds % 120, PAGE);
        struct iocb write = {.aio_fildes = direct, .aio_lio_opcode = IOCB_CMD_PWRITE, .aio_buf = (unsigned long)first, .aio_nbytes = PAGE, .aio_offset = at};
        struct iocb *writes = &write;
        struct io_event done;
        if (syscall(SYS_io_submit, queue, 1, &writes) != 1) return 2;
        for (long until = now() + random() % 60000; now() < until;);
        if (pwrite(file, second, PAGE, at) != PAGE) return 2;
        if (syscall(SYS_io_getevents, queue, 1, 1, &done, 0) != 1 || done.res != PAGE) return 2;

        times += late();
        unsigned char byte = seen[at];
        if (pread(direct, real, PAGE, at) != PAGE) return 2;
        old += byte != real[0];

        seen[at] = rounds;
        if (msync((void *)(seen + at), PAGE, MS_SYNC)) return 2;
        times += late();
    }
    fprintf(stderr, "written %ld times\n", rounds);
    printf("old %ld, old times %ld\n", old, times);
    return old || times;
}
