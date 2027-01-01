// trick.c changes a page of a program past the change counter of the file. No rights, only a file open for writing.
// trick zero FILE: EXT4_IOC_MOVE_EXT with FILE as the donor. The block goes to another file, and the page becomes zeros
// trick hold FILE SLOW command: process_vm_writev holds the page and waits for its data from the file SLOW. Meanwhile
//   FILE is closed and the command runs, and then the write comes: another number. Exit code 0: the command was first
// For comparison, in the open:
// trick write FILE: an ordinary write in place changes the same number
// trick direct FILE ms: direct writes from pages of the program, over and over. No change, but pages are often held
#define _GNU_SOURCE
#include <fcntl.h>
#include <sched.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
enum { PAGE = 4096, PAGES = 1024 }; // so many pages the kernel holds at a time
struct move_extent {
    uint32_t reserved, donor;
    uint64_t orig_start, donor_start, len, moved_len;
};
static char page[PAGE];
static void no(const char *what) {
    perror(what);
    exit(2);
}
static double ms(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}
static void last_cpu(void) {
    cpu_set_t c;
    CPU_ZERO(&c);
    CPU_SET(sysconf(_SC_NPROCESSORS_ONLN) - 1, &c);
    sched_setaffinity(0, sizeof c, &c);
}
static long pins(void) {
    static char b[1 << 16];
    int f = open("/proc/vmstat", O_RDONLY), n = read(f, b, sizeof b - 1);
    close(f);
    b[n > 0 ? n : 0] = 0;
    char *a = strstr(b, "nr_foll_pin_acquired ");
    return a ? atol(a + 21) : 0;
}
static long find(int f) { // the page with the number 5ca1ab1e. It also stays in `page`
    for (long at = 0; pread(f, page, PAGE, at) == PAGE; at += PAGE)
        if (memmem(page, PAGE, "\x1e\xab\xa1\x5c", 4)) return at;
    fprintf(stderr, "the number is not in the file\n");
    exit(2);
}
static int zero(const char *name) {
    int f = open(name, O_RDWR), other;
    if (f < 0) no(name);
    long at = find(f);
    char temp[512];
    snprintf(temp, sizeof temp, "%s.other", name);
    if ((other = open(temp, O_RDWR | O_CREAT | O_TRUNC, 0600)) < 0) no(temp);
    memset(page, 0x55, PAGE);
    for (int i = 0; i < 4; i++)
        if (write(other, page, PAGE) != PAGE) no(temp);
    if (fsync(other) || fsync(f)) no("fsync");
    struct move_extent m = {.donor = f, .donor_start = at / PAGE, .len = 1};
    if (ioctl(other, _IOWR('f', 15, struct move_extent), &m) || m.moved_len != 1) no("EXT4_IOC_MOVE_EXT");
    close(other);
    unlink(temp);
    fsync(f);
    close(f);
    f = open(name, O_RDONLY);
    posix_fadvise(f, 0, 0, POSIX_FADV_DONTNEED); // any program can do this too
    int left = 0;
    if (pread(f, page, PAGE, at) != PAGE) no(name);
    for (int i = 0; i < PAGE; i++) left += page[i] != 0;
    printf("swap of blocks: page %ld, bytes left that are not zero %d\n", at / PAGE, left);
    return left != 0;
}
static int hold(const char *name, const char *slow, const char *command) {
    int f = open(name, O_RDONLY), s = open(slow, O_RDONLY), ready[2], leave[2], left[2];
    char c = 0;
    if (f < 0 || s < 0) no(slow);
    long at = find(f);
    close(f);
    memcpy(memmem(page, PAGE, "\x1e\xab\xa1\x5c", 4), "\xde\xc0\xad\x0b", 4);
    char *far = mmap(0, PAGES * PAGE, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0),
         *last = far + (PAGES - 1) * PAGE;
    if (pipe(ready) || pipe(leave) || pipe(left)) no("pipe");
    pid_t holder = fork();
    if (!holder) {
        prctl(PR_SET_PDEATHSIG, SIGKILL);
        // Yama lets only an ancestor into another's memory, and the writer here is a sibling. But a process may let anybody in, with no rights
        prctl(PR_SET_PTRACER, PR_SET_PTRACER_ANY, 0, 0, 0);
        if ((f = open(name, O_RDWR)) < 0) no(name);
        if (mmap(last, PAGE, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_FIXED, f, at) == MAP_FAILED) no("mmap");
        *(volatile char *)last = *last;
        write(ready[1], &c, 1);
        read(leave[0], &c, 1);
        munmap(last, PAGE);
        close(f);
        write(left[1], &c, 1);
        pause();
    }
    char *cold = mmap(0, (PAGES - 1) * PAGE, PROT_READ, MAP_PRIVATE, s, 0);
    if (cold == MAP_FAILED) no(slow);
    madvise(cold, (PAGES - 1) * PAGE, MADV_RANDOM);
    posix_fadvise(s, 0, 0, POSIX_FADV_DONTNEED);
    read(ready[0], &c, 1);
    long before = pins();
    double start = ms();
    pid_t writer = fork();
    if (!writer) {
        last_cpu();
        if (sched_setscheduler(0, SCHED_IDLE, &(struct sched_param){0}))
            no("SCHED_IDLE"); // after each page it lets its neighbor go first
        struct iovec from[2] = {{cold, (PAGES - 1) * PAGE}, {page, PAGE}}, to = {far, PAGES * PAGE};
        long n = process_vm_writev(holder, from, 2, &to, 1, 0);
        if (n != PAGES * PAGE) no("process_vm_writev");
        _exit(0);
    }
    for (int i = 0; i < 2000 && pins() - before < PAGES / 2; i++) usleep(500);
    // The pages are held. From now on the writer shares a processor with a neighbor and runs only when that one lets it
    pid_t noise = fork();
    if (!noise) {
        prctl(PR_SET_PDEATHSIG, SIGKILL);
        last_cpu();
        for (;;) __asm__("nop");
    }
    write(leave[1], &c, 1);
    read(left[0], &c, 1);
    int status, r = system(command);
    double done = ms();
    int early = waitpid(writer, &status, WNOHANG) == 0;
    kill(noise, SIGKILL);
    if (early) waitpid(writer, &status, 0);
    printf("a write to a held page: the command took %.0f ms (code %d), the write came %s\n", done - start, r,
        early ? "after it" : "BEFORE it, the round does not count");
    if (early) printf("        the write took %.0f ms\n", ms() - start);
    kill(holder, SIGKILL);
    return status || !early;
}
static int overwrite(const char *name) {
    int f = open(name, O_RDWR);
    if (f < 0) no(name);
    long at = find(f);
    memcpy(memmem(page, PAGE, "\x1e\xab\xa1\x5c", 4), "\xde\xc0\xad\x0b", 4);
    if (pwrite(f, page, PAGE, at) != PAGE) no(name);
    return 0;
}
static int direct(const char *name, double most) {
    enum { SIZE = 128 * PAGE };
    char temp[512];
    snprintf(temp, sizeof temp, "%s.direct", name);
    int f = open(name, O_RDONLY), to = open(temp, O_WRONLY | O_CREAT | O_TRUNC | O_DIRECT, 0600);
    if (f < 0 || to < 0) no(temp);
    char *m = mmap(0, SIZE, PROT_READ, MAP_PRIVATE | MAP_POPULATE, f, 0);
    long n = 0;
    if (m == MAP_FAILED) no(name);
    for (double start = ms(); ms() - start < most; n++)
        if (pwrite(to, m, SIZE, 0) != SIZE) no("direct write");
    unlink(temp);
    printf("direct writes from pages of the program: %ld\n", n);
    return 0;
}
int main(int c, char **v) {
    if (c == 3 && !strcmp(v[1], "write")) return overwrite(v[2]);
    if (c == 4 && !strcmp(v[1], "direct")) return direct(v[2], atof(v[3]));
    if (c == 3 && !strcmp(v[1], "zero")) return zero(v[2]);
    if (c == 5 && !strcmp(v[1], "hold")) return hold(v[2], v[3], v[4]);
    return fprintf(stderr, "trick zero|write FILE | hold FILE SLOW command | direct FILE ms\n"), 2;
}
