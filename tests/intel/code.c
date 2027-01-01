// code.c: everything that ready code of programs for Intel can get wrong.
// To run: code CHECK [NUMBER]. Exit code 0 and "ok": everything is right.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <ftw.h>
#include <pthread.h>
#include <sched.h>
#include <setjmp.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/auxv.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <ucontext.h>
#include <unistd.h>
#define NI __attribute__((noinline))
#define BAD(...) return printf(__VA_ARGS__), puts(""), 1
typedef long fn(long);
extern char **environ;

// Three libraries are the same to the byte, except for the numbers inside, and usually land at the same address.
static int dl(int n) {
    void *last = 0;
    int same = 0;
    for (int i = 0; i < 300; i++) {
        int w = (i * 7 + i / 3) % 3;
        char name[] = "libw0.so";
        name[4] += w;
        void *h = dlopen(name, RTLD_NOW);
        if (!h) BAD("dlopen: %s", dlerror());
        fn *step = dlsym(h, "w_step"), *twice = dlsym(h, "w_twice"), *far = dlsym(h, "w_far");
        same += (void *)step == last;
        last = step;
        for (long k = 0; k < 40; k++) {
            if (step(k) != k * (w + 2) + 1000 + w) BAD("dl: step, round %d, library %d: %ld", i, w, step(k));
            if (n > 1 && twice(k) != (k * (w + 2) + 1000 + w) * (w + 2) + 1000 + w)
                BAD("dl: twice, round %d, library %d", i, w);
            if (n > 2 && far(k) != k + 77 + w) BAD("dl: far, round %d, library %d", i, w);
        }
        dlclose(h);
    }
    if (same < 30) BAD("dl: the address came again only %d times", same);
    return 0;
}

// The program rewrites itself: the function lies in the file, next to a neighbor on the same page.
__asm__(".section .text.patch,\"ax\",@progbits\n.balign 4096\n"
        ".globl neighbour\nneighbour: lea 7(%rdi), %rax\nret\n.balign 64\n"
        ".globl victim\nvictim: mov $1111, %eax\nadd %rdi, %rax\nret\n.balign 64\n"
        ".globl caller\ncaller: call victim\nadd $5, %rax\nret\n.balign 4096\n.text\n");
extern fn neighbour, victim, caller;
static _Atomic int stop, wrong;
static void *spin(void *p) {
    while (!stop)
        if (neighbour(1) != 8) wrong++;
    return 0;
}
static int patch(int threads) {
    char *page = (char *)((uintptr_t)victim & -4096), *number = (char *)victim + 1;
    pthread_t t[8];
    if (victim(1) != 1112 || caller(1) != 1117 || neighbour(1) != 8) BAD("patch: before the change");
    for (int i = 0; i < threads; i++) pthread_create(t + i, 0, spin, 0);
    for (int i = 0; i < 300; i++) {
        int all = PROT_READ | PROT_WRITE | (threads || i & 1 ? PROT_EXEC : 0), n = 5000 + i;
        if (mprotect(page, 4096, all)) BAD("patch: mprotect: %m");
        memcpy(number, &n, 4);
        if (!(i & 2) && mprotect(page, 4096, PROT_READ | PROT_EXEC)) BAD("patch: mprotect: %m");
        if (i & 2 && !(all & PROT_EXEC)) mprotect(page, 4096, all | PROT_EXEC);
        if (victim(i) != n + i || caller(i) != n + i + 5 || neighbour(i) != i + 7) BAD("patch: round %d: %ld", i, victim(i));
        // And once more without any warning, if the page is still open for writing
        if (i & 2) {
            n += 100000;
            memcpy(number, &n, 4);
            if (victim(i) != n + i || caller(i) != n + i + 5) BAD("patch: without mprotect, round %d: %ld", i, victim(i));
        }
    }
    stop = 1;
    for (int i = 0; i < threads; i++) pthread_join(t[i], 0);
    if (wrong) BAD("patch: the neighbor was wrong %d times", wrong);
    return 0;
}

// All code of the library is opened for writing with one call and changed,
// while another thread runs in a loop inside it and does not come out.
static volatile long cell2[2];
static int calm;
static void *inside(void *p) {
    ((void (*)(volatile long *))p)(cell2);
    return 0;
}
static int spins(int n, const char *spin, const char *place) {
    for (int i = 0; i < n; i++) {
        char name[] = "libw0.so", line[512];
        name[4] += i % 3;
        void *h = dlopen(name, RTLD_NOW);
        if (!h) BAD("dlopen: %s", dlerror());
        unsigned char *at = ((unsigned char *(*)(void))dlsym(h, place))();
        uintptr_t from = 0, to = 0, a, b;
        pthread_t t;
        FILE *f = fopen("/proc/self/maps", "r");
        while (fgets(line, sizeof line, f))
            if (sscanf(line, "%lx-%lx", &a, &b) == 2 && (uintptr_t)at >= a && (uintptr_t)at < b) from = a, to = b;
        fclose(f);
        if (!from || at[0] != 0xb8) BAD("whole: found no code");
        cell2[0] = cell2[1] = 0;
        pthread_create(&t, 0, inside, dlsym(h, spin));
        while (cell2[1] != 111111 + i % 3) sched_yield();
        for (int k = 0; k < 3; k++) {
            int want = 500000 + i * 10 + k;
            if (mprotect((void *)from, to - from, PROT_READ | PROT_WRITE | PROT_EXEC)) BAD("whole: mprotect: %m");
            usleep(calm ? 20000 : i % 4 * 200);
            memcpy(at + 1, &want, 4);
            if (i & 1 && mprotect((void *)from, to - from, PROT_READ | PROT_EXEC)) BAD("whole: mprotect: %m");
            for (int ms = 0; cell2[1] != want; ms++) {
                if (ms > 2000) {
                    printf("whole: round %d.%d: the thread sees %ld, but memory has %d\n", i, k, cell2[1], want);
                    fflush(stdout);
                    _exit(1);
                }
                usleep(1000);
            }
        }
        cell2[0] = 1;
        pthread_join(t, 0);
        dlclose(h);
    }
    return 0;
}

static int whole(int n) { return spins(n, "w_spin", "w_place"); }
// The same, but the change waits until the thread inside has translated its loop anew. This
// shows whether the doors of the ready code are closed, and not a race with the translation.
static int doors(int n) {
    calm = 1;
    return whole(n);
}
// And this loop has nothing but direct calls. By itself the thread will never go back from it to the translator: only a
// closed door lets it out.
static int chain(int n) {
    calm = 1;
    return spins(n, "w_chain", "w_ring");
}

// The addresses of two functions differ by exactly 1 MB. In the fast table of the translator they
// share one cell, so each swap goes through the big table. The change of the first function may come
// right during a swap, and a thread that took the old code then would run it until the next swap.
static struct {
    int (*f)(void), (*g)(void);
    volatile int told, stop;
    volatile long rounds[3];
} pair;
static void *swapper(void *p) {
    long old = 0;
    while (!pair.stop) {
        pair.g();
        for (int k = 0; k < 2000; k++) {
            int told = pair.told;
            old += pair.f() < told;
        }
        ++*(volatile long *)p;
    }
    return (void *)old;
}
static int twins(int n) {
    unsigned char *m = mmap(0, (1 << 20) + 4096, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0),
                  code[] = {0xb8, 0, 0, 0, 0, 0xc3};
    pthread_t t[3];
    long old = 0, seen[3];
    void *r;
    memcpy(m + 3, code, 6);
    memcpy(m + 3 + (1 << 20), code, 6);
    pair.f = (void *)(m + 3);
    pair.g = (void *)(m + 3 + (1 << 20));
    for (int j = 0; j < 3; j++) pthread_create(t + j, 0, swapper, (void *)&pair.rounds[j]);
    time_t began = time(0); // on a busy Mac 5000 edits take more than a minute, so we watch the time too
    for (int i = 1; i <= n; i++) {
        if (i > 40 && time(0) - began > 20) n = i;
        *(volatile int *)(m + 4) = i;
        pair.told = i;
        for (int j = 0; j < 3; j++) seen[j] = pair.rounds[j];
        for (int j = 0; j < 3; j++)
            while (pair.rounds[j] - seen[j] < 4) sched_yield();
    }
    pair.stop = 1;
    for (int j = 0; j < 3; j++) pthread_join(t[j], &r), old += (long)r;
    if (old) BAD("twins: old code ran %ld times in %d changes", old, n);
    return 0;
}

// Another file is mapped over the library.
static int over(int n) {
    void *h = dlopen("libw0.so", RTLD_NOW);
    if (!h) BAD("dlopen: %s", dlerror());
    fn *step = dlsym(h, "w_step"), *twice = dlsym(h, "w_twice");
    Dl_info d;
    dladdr(step, &d);
    uint64_t sum = 0;
    if (step(1) != 1002 || twice(1) != 3004) BAD("over: at first");
    char *page = (char *)((uintptr_t)step & -4096), name[4096];
    long at = page - (char *)d.dli_fbase;
    snprintf(name, sizeof name, "%s", d.dli_fname);
    char *w = strstr(name, "libw0");
    w[4] = '1';
    // The code has the same offset in the file as in memory: lld with -z noseparate-code or plain ld lays it out this way
    int fd = open(name, O_RDONLY);
    if (fd < 0) BAD("over: %s: %m", name);
    for (int i = 0; i < n; i++) {
        if (mmap(page, 4096, PROT_READ | PROT_EXEC, MAP_PRIVATE | MAP_FIXED, fd, at) != page) BAD("over: mmap: %m");
        sum += step(1);
        if (step(1) != 1004 || twice(1) != 4013) BAD("over: the other library: %ld %ld", step(1), twice(1));
        int old = open(d.dli_fname, O_RDONLY);
        if (mmap(page, 4096, PROT_READ | PROT_EXEC, MAP_PRIVATE | MAP_FIXED, old, at) != page) BAD("over: mmap: %m");
        close(old);
        if (step(1) != 1002 || twice(1) != 3004) BAD("over: the first one is back: %ld", step(1));
    }
    return 0;
}

// A signal handler sees the registers of the program and may change them, and the program goes on from the new place.
__asm__(
    ".globl probe, probe_at, probe_next\nprobe: mov $0x1234567, %ecx\nmov %rdi, %rdx\nstc\nprobe_at: mov (%rsi), %rax\nlea 100(%rax), %rax\nprobe_next: adc $0, %rax\nadd %rcx, %rax\nret\n");
extern long probe(long, void *);
extern char probe_at[], probe_next[];
static volatile int hits;
static char *nowhere;
static const char *what;
static void fault(int s, siginfo_t *i, void *p) {
    greg_t *g = ((ucontext_t *)p)->uc_mcontext.gregs;
    hits++;
    if (g[REG_RIP] != (long)probe_at) what = "RIP";
    else if (g[REG_RCX] != 0x1234567) what = "RCX";
    else if (g[REG_RDX] != 777) what = "RDX";
    else if (i->si_addr != nowhere) what = "address";
    else if (!(g[REG_EFL] & 1)) what = "carry";
    g[REG_RIP] = (long)probe_next;
    g[REG_RAX] = 5;
    g[REG_RCX] = 10;
    g[REG_EFL] |= 1;
}
static sigjmp_buf jump;
static volatile uintptr_t fault_rip;
static void escape(int s, siginfo_t *i, void *p) {
    fault_rip = ((ucontext_t *)p)->uc_mcontext.gregs[REG_RIP];
    hits++;
    siglongjmp(jump, 1);
}
static int faults(int n) {
    nowhere = mmap(0, 8192, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    struct sigaction a = {.sa_sigaction = fault, .sa_flags = SA_SIGINFO};
    sigaction(SIGSEGV, &a, 0);
    for (int i = 0; i < n; i++) {
        long r = probe(777, nowhere);
        if (what) BAD("faults: %s", what);
        if (r != 16) BAD("faults: %ld", r);
    }
    if (hits != n) BAD("faults: %d times", hits);
    // A fault inside libc: a jump out of the handler, and so many times over
    void *(*volatile copy)(void *, const void *, size_t) = memcpy;
    size_t (*volatile length)(const char *) = strlen; // or clang would build them into the program
    a.sa_sigaction = escape;
    sigaction(SIGSEGV, &a, 0);
    hits = 0;
    char from[256];
    memset(from, 1, sizeof from);
    Dl_info d;
    for (int i = 0; i < n; i++) {
        if (!sigsetjmp(jump, 1)) {
            if (i & 1) copy(nowhere + i % 64, from, 200);
            else hits += (int)length(nowhere + i % 64);
            BAD("faults: there was no fault");
        }
        if (!dladdr((void *)fault_rip, &d) || !strstr(d.dli_fname, "libc.so")) BAD("faults: RIP %lx is not in libc", (long)fault_rip);
    }
    if (hits != n) BAD("faults: %d times in libc", hits);
    return 0;
}

// Timer signals at random places of libc and of the program itself do not change the result.
static int less(const void *a, const void *b) {
    uint32_t x = *(uint32_t *)a, y = *(uint32_t *)b;
    return x < y ? -1 : x > y;
}
static NI uint64_t work(int seed) {
    static __thread uint32_t v[3000];
    uint32_t s = seed;
    uint64_t h = 1469598103934665603ull;
    char text[64];
    double d = 0;
    for (int i = 0; i < 3000; i++) v[i] = s = s * 1664525 + 1013904223;
    qsort(v, 3000, 4, less);
    for (int i = 0; i < 3000; i += 7) {
        int n = snprintf(text, sizeof text, "%u|%x|%s", v[i], v[i], v[i] & 1 ? "odd" : "even");
        for (int k = 0; k < n; k++) h = (h ^ text[k]) * 1099511628211ull;
        d += v[i] / 3.7;
        h += strtoul(text, 0, 10);
    }
    memcpy(&s, &d, 4);
    return h ^ (uint64_t)d ^ s;
}
static volatile long ticks;
static volatile double noise = 1;
static void tick(int s) {
    ticks++;
    noise = noise * 1.5 + 3;
    if (noise > 1e9) noise = 1;
    char b[32];
    snprintf(b, sizeof b, "%ld", ticks);
}
static int alarms(int n) {
    uint64_t want[8];
    for (int i = 0; i < 8; i++) want[i] = work(i);
    struct sigaction a = {.sa_handler = tick, .sa_flags = SA_RESTART | SA_ONSTACK};
    stack_t st = {.ss_sp = malloc(65536), .ss_size = 65536};
    sigaltstack(&st, 0);
    sigaction(SIGALRM, &a, 0);
    struct itimerval t = {{0, 150}, {0, 150}};
    setitimer(ITIMER_REAL, &t, 0);
    for (int i = 0; i < n; i++)
        if (work(i & 7) != want[i & 7]) BAD("alarms: round %d, signals %ld", i, ticks);
    memset(&t, 0, sizeof t);
    setitimer(ITIMER_REAL, &t, 0);
    if (ticks < 10) BAD("alarms: only %ld signals", ticks);
    return 0;
}

// fork while other threads work in the same functions.
static void *busy(void *p) {
    uint64_t w = work((long)p);
    while (!stop)
        if (work((long)p) != w) wrong++;
    return 0;
}
static int forks(int n) {
    pthread_t t[6];
    uint64_t want = work(3);
    for (long i = 0; i < 6; i++) pthread_create(t + i, 0, busy, (void *)i);
    for (int i = 0; i < n; i++) {
        pid_t p = fork();
        int s;
        if (!p) {
            if (i & 1) {
                char *v[] = {"w", "hello", 0};
                execv("/proc/self/exe", v);
                _exit(9);
            }
            _exit(work(3) == want ? 5 : 6);
        }
        if (waitpid(p, &s, 0) != p || !WIFEXITED(s) || WEXITSTATUS(s) != 5) BAD("forks: child %d: %x", i, s);
    }
    stop = 1;
    for (int i = 0; i < 6; i++) pthread_join(t[i], 0);
    if (wrong) BAD("forks: the threads were wrong %d times", wrong);
    return 0;
}

// Unwinding of the stack through ready code of libc and our own: C++ exceptions work the same way.
static __thread char trace[64];
static void leave(char *c) { strncat(trace, c, 1); }
static NI void deep(int n) {
    char c __attribute__((cleanup(leave))) = 'a' + n;
    if (n) deep(n - 1);
    else
        for (;;) pause();
    __asm__("");
}
static char unwound[64];
static void last(void *p) { strcpy(unwound, trace); }
static void *cancelled(void *p) {
    pthread_cleanup_push(last, 0);
    {
        char c __attribute__((cleanup(leave))) = 'Z';
        deep(6);
    }
    pthread_cleanup_pop(0);
    return 0;
}
static int unwind(int n) {
    for (int i = 0; i < n; i++) {
        pthread_t t;
        void *r;
        pthread_create(&t, 0, cancelled, 0);
        if (i & 1) usleep(300);
        int e = pthread_cancel(t);
        if (e) BAD("unwind: pthread_cancel: %s", strerror(e)); // or the thread sleeps on and we wait for it forever
        pthread_join(t, &r);
        if (r != PTHREAD_CANCELED) BAD("unwind: the thread was not cancelled");
        if (i & 1 && strcmp(unwound, "abcdefgZ") && strcmp(unwound, "")) BAD("unwind: '%s'", unwound);
    }
    pthread_t t;
    void *r;
    pthread_create(&t, 0, cancelled, 0);
    usleep(30000);
    int e = pthread_cancel(t);
    if (e) BAD("unwind: pthread_cancel: %s", strerror(e));
    pthread_join(t, &r);
    if (strcmp(unwound, "abcdefgZ")) BAD("unwind: '%s'", unwound);
    return 0;
}

// Clocks: the vdso, the old vsyscall and the system call itself say the same.
static int clocks(int n) {
    struct timespec a, b;
    struct timeval v;
    long (*old)(struct timeval *, void *) = (void *)0xffffffffff600000;
    time_t (*secs)(time_t *) = (void *)0xffffffffff600400;
    for (int i = 0; i < n; i++) {
        syscall(SYS_clock_gettime, CLOCK_REALTIME, &a);
        clock_gettime(CLOCK_REALTIME, &b);
        double d = b.tv_sec - a.tv_sec + (b.tv_nsec - a.tv_nsec) / 1e9;
        if (d < 0 || d > .5) BAD("clocks: vdso %g", d);
        old(&v, 0);
        d = v.tv_sec - b.tv_sec + (v.tv_usec * 1e3 - b.tv_nsec) / 1e9;
        if (d < -1e-5 || d > .5) BAD("clocks: vsyscall %g", d);
        if (labs(secs(0) - v.tv_sec) > 1) BAD("clocks: vsyscall time");
    }
    return 0;
}

// The program sees itself and not the translator.
static char *me;
static int self(int n) {
    char p[4096] = "", line[4096];
    ssize_t s = readlink("/proc/self/exe", p, sizeof p - 1);
    if (s < 0 || !strstr(p, "w.amd64")) BAD("self: exe %s", p);
    int fd = open("/proc/self/cmdline", O_RDONLY);
    s = read(fd, line, sizeof line - 1);
    close(fd);
    if (s <= 0 || strcmp(line, me) || strcmp(line + strlen(line) + 1, "self")) BAD("self: cmdline %s", line);
    FILE *f = fopen("/proc/self/maps", "r");
    int found = 0, libc = 0;
    while (fgets(line, sizeof line, f)) {
        found |= !!strstr(line, "w.amd64");
        libc |= !!strstr(line, "libc.so.6");
    }
    fclose(f);
    if (!found || !libc) BAD("self: maps %d %d", found, libc);
    for (char **e = environ; *e; e++)
        if (!strncmp(*e, "FEX", 3)) BAD("self: %s", *e);
    f = fopen("/proc/self/comm", "r");
    fgets(line, sizeof line, f);
    fclose(f);
    if (strcmp(line, "w.amd64\n")) BAD("self: comm %s", line);
    if (!getauxval(AT_PHDR) || getauxval(AT_FLAGS) || getauxval(AT_BASE_PLATFORM)) BAD("self: auxv");
    char *machine = (char *)getauxval(AT_PLATFORM);
    if (!machine || strcmp(machine, "x86_64")) BAD("self: AT_PLATFORM %s", machine ? machine : "none");
    for (int i = 3; i < 64; i++)
        if (fcntl(i, F_GETFD) != -1 && readlink((snprintf(line, 64, "/proc/self/fd/%d", i), line), p, sizeof p) > 0)
            BAD("self: an extra descriptor %d %s", i, p);
    // Programs that keep tags in pointers count on 47 bits
    for (int i = 0; i < 64; i++) {
        void *q = mmap(0, 1 << 20, PROT_READ, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        if ((uintptr_t)q >> 47) BAD("self: address %p", q);
    }
    if ((uintptr_t)&n >> 47) BAD("self: stack %p", (void *)&n);
    return 0;
}

// A return to another place than the call came from.
__asm__(".globl trick\ntrick: call 1f\nud2\n1: lea 2f(%rip), %rax\nmov %rax, (%rsp)\nret\nud2\n2: lea 3(%rdi), %rax\nret\n"
        ".globl drop\ndrop: call 1f\nud2\n1: add $8, %rsp\nlea 4(%rdi), %rax\nret\n"
        ".globl count\ncount: xor %eax, %eax\ntest %rdi, %rdi\nje 1f\ndec %rdi\ncall count\ninc %rax\n1: ret\n");
extern fn trick, drop, count;
static int returns(int n) {
    for (int i = 0; i < n; i++)
        if (trick(i) != i + 3 || drop(i) != i + 4 || count(i % 500) != i % 500) BAD("returns: %d", i);
    return 0;
}

// A timer signal at a random place: RIP tells what registers, flags, stack and xmm must be. FEX without our changes is
// wrong here: a signal also comes between halves of an instruction. Prints violations and where: there must be none.
__asm__(
    ".globl walk, walk_at, walk_end\nwalk: push %rbx\npush %r12\nxor %r8d, %r8d\nxor %r9d, %r9d\nxor %r10d, %r10d\nxor %r11d, %r11d\nxor %r12d, %r12d\npxor %xmm9, %xmm9\nmov %rsp, %rsi\n"
    ".balign 32\nw0: inc %r8\nw1: lea 1(%r9), %r9\nw2: add $1, %r10\nw3: lea 1(%r11), %r11\nw4: movq %r11, %xmm9\nw5: cmp %r8, %r9\nw6: stc\nw7: adc $0, %r12\nw8: cmp $-1, %r12\n"
    "w9: push %r8\nw10: pop %rbx\nw11: cmp %rdi, %r8\nw12: jne w0\nwalk_end: pop %r12\npop %rbx\nmov %r8, %rax\nret\n"
    ".section .data.rel.ro,\"aw\"\n.balign 8\nwalk_at: .quad w0, w1, w2, w3, w4, w5, w6, w7, w8, w9, w10, w11, w12\n.text\n");
extern long walk(long);
extern const uintptr_t walk_at[13];
extern char walk_end[];
static volatile long seen[13], odd[13], strange;
static void look(int s, siginfo_t *i, void *p) {
    mcontext_t *m = &((ucontext_t *)p)->uc_mcontext;
    greg_t *g = m->gregs;
    uintptr_t rip = g[REG_RIP];
    int at = 0;
    if (rip < walk_at[0] || rip >= (uintptr_t)walk_end) return;
    while (at < 13 && walk_at[at] != rip) at++;
    if (at == 13) {
        strange++;
        return;
    }
    seen[at]++;
    long n = g[REG_R11], f = g[REG_EFL];
    uint64_t x;
    memcpy(&x, &m->fpregs->_xmm[9], 8);
    if (at < 4) {
        if (g[REG_R8] != n + (at > 0) || g[REG_R9] != n + (at > 1) || g[REG_R10] != n + (at > 2) || g[REG_R12] != n ||
            (long)x != n)
            odd[at]++;
        return;
    }
    if (g[REG_R8] != n || g[REG_R9] != n || g[REG_R10] != n || g[REG_R12] != n - (at < 8) || (long)x != n - (at < 5)) {
        odd[at]++;
        return;
    }
    if (at == 6 && (f & 0x41) != 0x40) odd[at]++;
    if (at == 7 && (f & 0x41) != 0x41) odd[at]++;
    if ((at == 9 || at == 10 || at == 11) && (f & 0x41) != 1) odd[at]++;
    if (g[REG_RSP] != g[REG_RSI] - 8 * (at == 10) || (at == 10 && *(long *)g[REG_RSP] != n)) odd[at]++;
}
static int regs(int n) {
    struct sigaction a = {.sa_sigaction = look, .sa_flags = SA_RESTART | SA_SIGINFO | SA_ONSTACK};
    stack_t st = {.ss_sp = malloc(65536), .ss_size = 65536};
    sigaltstack(&st, 0);
    sigaction(SIGALRM, &a, 0);
    struct itimerval t = {{0, 100}, {0, 100}};
    setitimer(ITIMER_REAL, &t, 0);
    long all = 0, bad = 0;
    for (int i = 0; i < n; i++)
        if (walk(3000000) != 3000000) BAD("regs: the count");
    memset(&t, 0, sizeof t);
    setitimer(ITIMER_REAL, &t, 0);
    for (int i = 0; i < 13; i++) all += seen[i], bad += odd[i];
    printf("regs: violations %ld of %ld, not at the start of an instruction %ld, by instruction", bad, all, strange);
    for (int i = 0; i < 13; i++) printf(" %ld/%ld", odd[i], seen[i]);
    puts("");
    if (bad || strange) BAD("regs: the state of the program in the signal is wrong");
    if (all < 100) BAD("regs: only %ld signals", all);
    return 0;
}

// Code moves: a changed copy is put over it (this is how node and mysqld move
// themselves to huge pages), and the code itself is taken to a new place.
static int move(int n) {
    void *h = dlopen("libw0.so", RTLD_NOW);
    if (!h) BAD("dlopen: %s", dlerror());
    fn *step = dlsym(h, "w_step"), *twice = dlsym(h, "w_twice");
    char *page = (char *)((uintptr_t)step & -4096), *keep = 0;
    long in = (char *)step - page;
    if (step(1) != 1002 || twice(1) != 3004) BAD("move: at first");
    for (int i = 0; i < n; i++) {
        char *copy = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        memcpy(copy, page, 4096);
        int32_t was = i ? 1000 + i : 1000, now = 1001 + i;
        char *at = memmem(copy + in, 64, &was, 4);
        if (!at) BAD("move: the number is not there");
        memcpy(at, &now, 4);
        if (mprotect(copy, 4096, PROT_READ | PROT_EXEC)) BAD("move: mprotect: %m");
        if (!i) {
            keep = mremap(
                page, 4096, 4096, MREMAP_MAYMOVE | MREMAP_FIXED, mmap(0, 4096, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0));
            if (keep == MAP_FAILED) BAD("move: mremap: %m");
            if (((fn *)(keep + in))(1) != 1002) BAD("move: at the new place");
            struct sigaction a = {.sa_sigaction = escape, .sa_flags = SA_SIGINFO}, old;
            sigaction(SIGSEGV, &a, &old);
            if (!sigsetjmp(jump, 1)) {
                step(1);
                BAD("move: the old place still works");
            }
            sigaction(SIGSEGV, &old, 0);
            if (fault_rip != (uintptr_t)step) BAD("move: RIP %lx", (long)fault_rip);
        }
        if (mremap(copy, 4096, 4096, MREMAP_MAYMOVE | MREMAP_FIXED, page) != page) BAD("move: mremap over it: %m");
        if (step(1) != now + 2 || twice(1) != (now + 2) * 2 + now) BAD("move: round %d: %ld", i, step(1));
        if (((fn *)(keep + in))(1) != 1002) BAD("move: the code taken away is broken");
    }
    return 0;
}

// A file with the same name, number, size and date but other contents: rewritten
// in place while another process runs it, and replaced by another file.
static int put(const char *path, int w, struct stat *keep) {
    char from[] = "/lib/x86_64-linux-gnu/libw0.so";
    from[strlen(from) - 4] += w;
    int in = open(from, O_RDONLY), out = open(path, O_RDWR | O_CREAT, 0755);
    static char b[1 << 16];
    ssize_t n = read(in, b, sizeof b);
    if (in < 0 || out < 0 || n <= 0 || pwrite(out, b, n, 0) != n) return perror(path), 1;
    if (keep) {
        struct timespec t[2] = {keep->st_atim, keep->st_mtim};
        futimens(out, t);
    }
    close(in);
    close(out);
    return 0;
}
static int look_at(const char *path) { // which library it is, if you ask the library itself
    void *h = dlopen(path, RTLD_NOW);
    if (!h) return -1;
    fn *step = dlsym(h, "w_step"), *twice = dlsym(h, "w_twice"), *far = dlsym(h, "w_far");
    long w = step(0) - 1000;
    for (long k = 0; k < 20; k++)
        if (step(k) != k * (w + 2) + 1000 + w || twice(k) != step(step(k)) || far(k) != k + 77 + w) w = 9;
    dlclose(h);
    return w;
}
static int ask(const char *path) {
    fflush(0);
    pid_t p = fork();
    int s;
    if (!p) {
        char *v[] = {"w.amd64", "which", (char *)path, 0};
        execv("/proc/self/exe", v);
        _exit(99);
    }
    waitpid(p, &s, 0);
    return WIFEXITED(s) ? WEXITSTATUS(s) : -WTERMSIG(s);
}
static int swap(int n) {
    const char *path = "/tmp/libswap.so";
    struct stat a, b;
    unlink(path);
    if (put(path, 0, 0) || stat(path, &a)) return 1;
    for (int i = 0; i < n; i++) {
        int w = i / 3 % 3; // each contents stays for three starts: enough to get ready code, and then to use it
        if (i % 3 == 0) {
            if (put(path, w, &a) || stat(path, &b)) return 1;
            if (a.st_ino != b.st_ino || a.st_size != b.st_size || a.st_mtim.tv_sec != b.st_mtim.tv_sec ||
                a.st_mtim.tv_nsec != b.st_mtim.tv_nsec)
                BAD("swap: not the same file");
        }
        int got = ask(path);
        if (got != w) BAD("swap: round %d: library %d, but it behaves like %d", i, w, got);
        if (look_at(path) != w) BAD("swap: round %d in the same process", i);
        if (i % 3 == 2) usleep(i < 12 ? 450000 : 1000);
    }
    // The file of a running process is replaced: it lives on with the old one, and a new process sees the new one
    void *h = dlopen(path, RTLD_NOW);
    fn *step = dlsym(h, "w_step");
    long was = step(0);
    int w = (was - 999) % 3;
    if (put("/tmp/libswap.new", w, &a) || rename("/tmp/libswap.new", path)) return 1;
    if (step(0) != was || ask(path) != w || step(0) != was) BAD("swap: the file is replaced");
    unlink(path);
    return 0;
}

// This is how Go takes the processor from a goroutine: a signal at a random place, the handler adds a
// call of its own function, as if the program had called it, and that one returns to the same place.
// If the address in the signal is even one instruction behind the registers, work is done twice.
__asm__(
    ".globl leap\nleap: push %rax\npush %rcx\npush %rdx\npushf\nlea taken(%rip), %rax\nincq (%rax)\nmov $-1, %rcx\nxor %edx, %edx\npopf\npop %rdx\npop %rcx\npop %rax\nret\n"
    ".globl stride, stride_end\nstride: push %rbx\npush %r12\nxor %ecx, %ecx\nxor %edx, %edx\nxor %r8d, %r8d\nxor %r9d, %r9d\nxor %ebx, %ebx\nxor %r12d, %r12d\nmovq $0, (%rsi)\n.balign 32\n"
    "1: inc %rcx\nadd $3, %rdx\naddq $1, (%rsi)\nlea (%r8,%rcx), %r8\nxor %rcx, %r9\nmov %r8, 8(%rsi)\nadd %r9, %rbx\npush %rbx\npop %r12\nrol $7, %rbx\ncmp %rdi, %rcx\njne 1b\n"
    "stride_end: mov %rdx, 16(%rsi)\nmov %r9, 24(%rsi)\nmov %rbx, 32(%rsi)\nmov %r12, 40(%rsi)\nmov %rcx, %rax\npop %r12\npop %rbx\nret\n");
extern long stride(long, long *);
extern char leap[], stride_end[];
long taken;
static volatile long tries;
static void preempt_now(int s, siginfo_t *i, void *p) {
    greg_t *g = ((ucontext_t *)p)->uc_mcontext.gregs;
    tries++;
    if (g[REG_RIP] < (long)stride || g[REG_RIP] >= (long)stride_end) return;
    g[REG_RSP] -= 8;
    *(long *)g[REG_RSP] = g[REG_RIP];
    g[REG_RIP] = (long)leap;
}
static int preempt(int n) {
    long want[6], got[6];
    if (stride(2000000, want) != 2000000 || want[0] != 2000000 || want[2] != 6000000) BAD("preempt: the count");
    struct sigaction a = {.sa_sigaction = preempt_now, .sa_flags = SA_RESTART | SA_SIGINFO | SA_ONSTACK};
    stack_t st = {.ss_sp = malloc(65536), .ss_size = 65536};
    sigaltstack(&st, 0);
    sigaction(SIGALRM, &a, 0);
    struct itimerval t = {{0, 100}, {0, 100}};
    setitimer(ITIMER_REAL, &t, 0);
    int bad = 0, first = -1;
    for (int i = 0; i < n; i++) {
        long r = stride(2000000, got);
        if (r != 2000000 || memcmp(want, got, sizeof want)) {
            bad++;
            if (first < 0) first = i, printf("preempt: round %d: in memory %ld, rdx/3 %ld\n", i, got[0], got[2] / 3);
        }
    }
    memset(&t, 0, sizeof t);
    setitimer(ITIMER_REAL, &t, 0);
    if (bad) BAD("preempt: wrong rounds %d of %d, taken away %ld of %ld", bad, n, taken, tries);
    if (taken < 50) BAD("preempt: taken away only %ld of %ld", taken, tries);
    return 0;
}

// The handler changes a register and leaves the return address as it is: the garbage collector of .NET has moved
// an object, or code that reads somebody else's memory has corrected a pointer, and the instruction runs again.
__asm__(
    ".globl fetch, fetch_at\nfetch: mov %rdi, %rdx\nmov %rsi, %rcx\nfetch_at: mov (%rdx), %rax\nadd %rcx, %rax\nsub %rdx, %rax\nret\n"
    ".globl hunt, hunt_end\nhunt: xor %eax, %eax\n1: inc %rax\ncmpq $0, (%rdi)\nje 1b\nhunt_end: mov %rdi, %rax\nret\n");
extern long fetch(long *, long), hunt(long *);
extern char fetch_at[], hunt_end[];
static long there = 40, zero;
static void mend(int s, siginfo_t *i, void *p) {
    greg_t *g = ((ucontext_t *)p)->uc_mcontext.gregs;
    hits++;
    if (g[REG_RIP] != (long)fetch_at) what = "RIP";
    g[REG_RDX] = (long)&there;
}
static void shift(int s, siginfo_t *i, void *p) {
    greg_t *g = ((ucontext_t *)p)->uc_mcontext.gregs;
    if (g[REG_RIP] >= (long)hunt && g[REG_RIP] < (long)hunt_end && g[REG_RDI] == (long)&zero) g[REG_RDI] = (long)&there, hits++;
}
static int mends(int n) {
    nowhere = mmap(0, 8192, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    struct sigaction a = {.sa_sigaction = mend, .sa_flags = SA_SIGINFO};
    sigaction(SIGSEGV, &a, 0);
    for (int i = 0; i < n; i++) {
        long r = fetch((long *)(nowhere + i % 1000 * 8), 2);
        if (what) BAD("mends: %s", what);
        if (r != 42 - (long)&there) BAD("mends: round %d: %ld", i, r + (long)&there);
        if (hits != i + 1) BAD("mends: round %d: faults %d", i, hits);
    }
    a.sa_sigaction = shift;
    sigaction(SIGALRM, &a, 0);
    hits = 0;
    struct itimerval t = {{0, 500}, {0, 500}};
    setitimer(ITIMER_REAL, &t, 0);
    for (int i = 0; i < 100; i++)
        if (hunt(&zero) != (long)&there) BAD("mends: a foreign pointer");
    memset(&t, 0, sizeof t);
    setitimer(ITIMER_REAL, &t, 0);
    if (hits != 100) BAD("mends: corrections %d", hits);
    return 0;
}

// The program writes code for itself, like node, java and php: in the same memory over and over, and changes it there.
static int jits(int n) {
    unsigned char *m = mmap(0, 1 << 16, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    int fd = memfd_create("jit", 0);
    if (ftruncate(fd, 65536)) return 1;
    unsigned char *w = mmap(0, 65536, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0),
                  *x = mmap(0, 65536, PROT_READ | PROT_EXEC, MAP_SHARED, fd, 0);
    for (int i = 0; i < n; i++) {
        unsigned char code[] = {0x48, 0x8d, 0x87, 0, 0, 0, 0, 0xc3};
        int32_t k = i * 3 + 1;
        memcpy(code + 3, &k, 4);
        int at = i * 64 % 4096; // lea k(%rdi), %rax; ret
        memcpy(m + at, code, 8);
        if (((fn *)(m + at))(i) != i + k) BAD("jits: round %d", i);
        k = -k;
        memcpy(m + at + 3, &k, 4);
        if (((fn *)(m + at))(i) != i + k) BAD("jits: a change in place, round %d", i);
        memcpy(w + at, code, 8);
        if (((fn *)(x + at))(i) != i - k) BAD("jits: through the other address, round %d", i);
        mprotect(m, 4096, PROT_READ | PROT_EXEC);
        if (((fn *)(m + at))(i) != i + k) BAD("jits: after mprotect, round %d", i);
        mprotect(m, 4096, PROT_READ | PROT_WRITE | PROT_EXEC);
    }
    return 0;
}

// .NET keeps code in memory that is visible in two places: it runs at one address
// and is changed at the other, and the window for changes is opened anew each time.
static int windows(int n) {
    int fd = memfd_create("jit", 0), all = 8 * 4096;
    if (ftruncate(fd, all)) return 1;
    unsigned char *x = mmap(0, all, PROT_READ | PROT_EXEC, MAP_SHARED, fd, 0),
                  code[] = {0x48, 0x8d, 0x87, 0, 0, 0, 0, 0xc3}; // lea k(%rdi), %rax; ret
    for (int i = 0; i < n; i++) {
        int at = i % 8 * 4096 + i / 8 * 64 % 4096;
        int32_t k = i * 3 + 1;
        unsigned char *w = mmap(0, all, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        fn *f = (fn *)(x + at);
        memcpy(code + 3, &k, 4);
        memcpy(w + at, code, 8);
        if (f(i) != i + k) BAD("windows: the first write, round %d", i);
        k += 7;
        memcpy(w + at + 3, &k, 4);
        if (f(i) != i + k) BAD("windows: a change through the same window, round %d", i);
        munmap(w, all);
        w = mmap(0, all, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        k += 7;
        memcpy(w + at + 3, &k, 4);
        if (f(i) != i + k) BAD("windows: a new window to code that has already run, round %d", i);
        mprotect(w, all, PROT_READ);
        if (f(i) != i + k) BAD("windows: the window is closed, round %d", i);
        mprotect(w, all, PROT_READ | PROT_WRITE);
        k += 7;
        memcpy(w + at + 3, &k, 4);
        if (f(i) != i + k) BAD("windows: the window is open again, round %d", i);
        munmap(w, all);
    }
    return 0;
}

// The window to the code is split into pieces, and one mprotect touches two of them. The change is in the third one.
static int pieces(int n) {
    int fd = memfd_create("jit", 0), all = 8 * 4096;
    if (ftruncate(fd, all)) return 1;
    unsigned char *x = mmap(0, all, PROT_READ | PROT_EXEC, MAP_SHARED, fd, 0), code[] = {0x48, 0x8d, 0x87, 0, 0, 0, 0, 0xc3};
    for (int i = 0; i < n; i++) {
        unsigned char *w = mmap(0, all, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        int at = (5 + i % 3) * 4096 + i / 3 * 64 % 4096;
        int32_t k = i * 3 + 1;
        fn *f = (fn *)(x + at);
        mprotect(w, 2 * 4096, PROT_READ);
        mprotect(w + 4096, 4 * 4096, PROT_READ | PROT_WRITE); // the pieces: 0; 1-4; 5-7
        memcpy(code + 3, &k, 4);
        memcpy(w + at, code, 8);
        if (f(i) != i + k) BAD("pieces: the first write, round %d", i);
        k += 7;
        memcpy(w + at + 3, &k, 4);
        if (f(i) != i + k) BAD("pieces: a change, round %d", i);
        munmap(w, all);
    }
    return 0;
}

// Code and data are on one page that is open for everything (programs with an executable
// stack have such pages). The code has already run, and the kernel itself writes to the data.
static int mixed(int n) {
    unsigned char *m = mmap(0, 4096, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0),
                  code[] = {0x48, 0x8d, 0x87, 7, 0, 0, 0, 0xc3};
    fn *f = (fn *)m;
    memcpy(m, code, 8);
    int *p = (int *)(m + 1024);
#define RUN(what, call)                                      \
    {                                                        \
        if (f(1) != 8) BAD("mixed: the code");                    \
        if (!(call)) BAD("mixed: " what ", round %d: %m", i); \
    }
    for (int i = 0; i < n; i++) {
        RUN("pipe2", syscall(SYS_pipe2, p, 0) == 0) if (write(p[1], "abcdefgh", 8) != 8) return 1;
        RUN("read", read(p[0], m + 2048, 8) == 8 && !memcmp(m + 2048, "abcdefgh", 8))
        RUN("getrandom", syscall(SYS_getrandom, m + 2100, 16, 0) == 16)
            RUN("clock_gettime", syscall(SYS_clock_gettime, 0, m + 3000) == 0)
                RUN("fstat", fstat(p[0], (struct stat *)(m + 3200)) == 0) RUN("getcwd", getcwd((char *)m + 3600, 400))
                    close(p[0]);
        close(p[1]);
    }
    return 0;
}

// The memory order of Intel: one thread writes first x and then y, the other reads first y and then
// x. A new y with an old x means that the order is lost. The writes are plain, without barriers:
// volatile does not let the compiler swap them, and only the rules of Intel do not let the processor.
static struct {
    volatile long x __attribute__((aligned(256))), y __attribute__((aligned(256)));
} cell;
static long lost, rounds = 1;
static pthread_barrier_t both;
static void *writer(void *p) {
    pthread_barrier_wait(&both);
    for (long i = 1; i <= rounds; i++) {
        cell.x = i;
        cell.y = i;
    }
    return 0;
}
static void *reader(void *p) {
    pthread_barrier_wait(&both);
    for (;;) {
        long y = cell.y, x = cell.x;
        lost += x < y;
        if (y >= rounds) return 0;
    }
}
static int order(int n) {
    // A program may replace the list of facts that the kernel keeps about it. The kernel also finds the order there.
    static unsigned long facts[2 * 8];
    static char room[4096];
    unsigned long r = (unsigned long)room;
    struct prctl_mm_map map = {r, r + 8, r, r + 8, r, r + 8, r, r, r + 8, r, r + 8, (void *)facts, sizeof(facts), -1u};
    if (prctl(PR_SET_MM, PR_SET_MM_MAP, 8, sizeof(map), 0) != -1 || (errno != EFAULT && errno != EINVAL))
        BAD("order: a foreign address was accepted: %s", strerror(errno));
    if (prctl(PR_SET_MM, PR_SET_MM_MAP, &map, sizeof(map), 0)) printf("order: PR_SET_MM_MAP: %s\n", strerror(errno));
    rounds = n * 1000000l;
    pthread_t a, b;
    pthread_barrier_init(&both, 0, 2);
    pthread_create(&a, 0, writer, 0);
    pthread_create(&b, 0, reader, 0);
    pthread_join(a, 0);
    pthread_join(b, 0);
    if (lost) BAD("order: out of order %ld of %ld", lost, rounds);
    return 0;
}

// A server with root rights has gone into a folder of a user, and instead of the door /proc/geckon-x86
// there is a pipe: anything that opens it hangs. FEX goes to the door at an mmap of code and at the end
// (the program was running before it changed the root), and at the start (the program begins right there).
static void bring(const char *from, const char *to) {
    char b[65536];
    int in = open(from, O_RDONLY), out = open(to, O_WRONLY | O_CREAT, 0755);
    for (ssize_t k; (k = read(in, b, sizeof b)) > 0;)
        if (write(out, b, k) != k) break;
    close(in);
    close(out);
}
static int gone(const char *p, const struct stat *st, int type, struct FTW *f) { return remove(p); }
static int jail(int n) {
    char d[64], to[200], line[4600];
    snprintf(d, sizeof d, "/tmp/jail-%d", getpid());
    mkdir(d, 0755);
    snprintf(to, sizeof to, "%s/proc", d);
    mkdir(to, 0755);
    strcat(to, "/geckon-x86");
    if (mkfifo(to, 0666)) BAD("jail: %s", strerror(errno));
    snprintf(to, sizeof to, "%s/w", d);
    bring("/proc/self/exe", to);
    snprintf(to, sizeof to, "%s/lib64", d);
    mkdir(to, 0755);
    FILE *f = fopen("/proc/self/maps", "r");
    while (fgets(line, sizeof line, f)) {
        line[strcspn(line, "\n")] = 0;
        char *a = strchr(line, '/'), *b = strrchr(line, '/');
        if (a && strstr(b, ".so") && strstr(line, " 00000000 ")) {
            snprintf(to, sizeof to, "%s/lib64%s", d, b);
            bring(a, to);
        }
    }
    fclose(f);
    int code = open("/proc/self/exe", O_RDONLY), bad = 0;
    fflush(0);
    for (int fresh = 0; fresh < 2; fresh++) {
        pid_t p = fork();
        int s = 0, ms = 0;
        if (!p) {
            if (chroot(d) || chdir("/")) _exit(50);
            if (fresh) {
                char *v[] = {"w", "hello", 0}, *e[] = {"LD_LIBRARY_PATH=/lib64", 0};
                execve("/w", v, e);
                _exit(52);
            }
            for (int i = 0; i < n; i++)
                if (mmap(0, 4096, PROT_READ | PROT_EXEC, MAP_PRIVATE, code, 4096) == MAP_FAILED) _exit(51);
            exit(5);
        }
        while (!waitpid(p, &s, WNOHANG)) {
            usleep(10000);
            if (++ms == 1000) kill(p, SIGKILL);
        } // an alarm would not wake one that hangs
        if (s != 5 << 8)
            printf("jail: %s, ended with %#x instead of 0x500\n", fresh ? "a start in another root" : "the program went into another root", s),
                bad = 1;
    }
    close(code);
    nftw(d, gone, 8, FTW_DEPTH | FTW_PHYS);
    return bad;
}

static void grave(int s, siginfo_t *i, void *p) {
    greg_t *g = ((ucontext_t *)p)->uc_mcontext.gregs;
    Dl_info d = {};
    char b[400];
    int n =
        snprintf(b, sizeof b, "SIGSEGV: RIP %llx, address %p, RSP %llx, code %d", g[REG_RIP], i->si_addr, g[REG_RSP], i->si_code);
    if (dladdr((void *)g[REG_RIP], &d))
        n += snprintf(b + n, sizeof b - n, " in %s+%lx (%s)", d.dli_fname, (long)(g[REG_RIP] - (long)d.dli_fbase), d.dli_sname);
    b[n++] = 10;
    write(1, b, n);
    long *sp = (long *)g[REG_RSP];
    for (int i = 0; i < 200; i++)
        if (dladdr((void *)sp[i], &d) && sp[i] != (long)d.dli_fbase) {
            n = snprintf(b, sizeof b, "  +%d: %s+%lx (%s)\n", i * 8, d.dli_fname, (long)(sp[i] - (long)d.dli_fbase), d.dli_sname);
            write(1, b, n);
        }
    _exit(77);
}
int main(int c, char **v) {
    if (getenv("W_SEGV")) {
        struct sigaction a = {.sa_sigaction = grave, .sa_flags = SA_SIGINFO | SA_ONSTACK};
        stack_t st = {.ss_sp = malloc(65536), .ss_size = 65536};
        sigaltstack(&st, 0);
        sigaction(SIGSEGV, &a, 0);
    }
    me = v[0];
    const char *t = c > 1 ? v[1] : "";
    int n = c > 2 ? atoi(v[2]) : 0, r = 2;
    if (getenv("LOCKED")) mlockall(MCL_CURRENT | MCL_FUTURE); // the same, but all memory is locked
    if (!strcmp(t, "hello")) return 5;
    if (!strcmp(t, "which")) return look_at(v[2]);
    if (!strcmp(t, "images")) { // as which library it behaves, and how many files of ready code are mapped meanwhile
        void *h = dlopen(v[2], RTLD_NOW);
        if (!h) return puts(dlerror()), 1;
        int w = look_at(v[2]), many = 0;
        char line[4600], last[80] = "";
        FILE *f = fopen("/proc/self/maps", "r");
        while (fgets(line, sizeof line, f)) {
            char *b = strrchr(line, '/');
            if (b && strspn(b + 1, "0123456789abcdef") == 64 && strncmp(last, b, 65))
                snprintf(last, sizeof last, "%.65s", b), many++;
        }
        return printf("library %d, ready %d\n", w, many), 0;
    }
    setvbuf(stdout, 0, _IOLBF, 0);
#define T(f, d) \
    if (!strcmp(t, #f)) r = f(n ? n : d)
    T(dl, 3);
    T(patch, 0);
    T(over, 100);
    T(faults, 2000);
    T(alarms, 300);
    T(forks, 100);
    T(unwind, 200);
    T(clocks, 2000);
    T(self, 1);
    T(returns, 3000);
    T(regs, 40);
    T(move, 100);
    T(swap, 40);
    T(jits, 3000);
    T(preempt, 60);
    T(mends, 2000);
    T(order, 40);
    T(whole, 24);
    T(doors, 6);
    T(chain, 6);
    T(twins, 20000);
    T(windows, 600);
    T(pieces, 600);
    T(mixed, 200);
    T(jail, 3);
    if (r == 2) puts("no such check");
    if (!r) printf("%s ok\n", t);
    return r;
}
