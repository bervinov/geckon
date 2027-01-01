// signals.c: signals behave as in Linux. One program for amd64, i386 and native arm64, the answers must match. signals [CHECK]
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <fenv.h>
#include <poll.h>
#include <pthread.h>
#include <sched.h>
#include <semaphore.h>
#include <setjmp.h>
#include <signal.h>
#include <spawn.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/select.h>
#include <sys/signalfd.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <ucontext.h>
#include <unistd.h>
#define BAD(...) return printf(__VA_ARGS__), puts(""), 1
#define NI __attribute__((noinline))
static uint64_t bit(int s) { return 1ull << (s - 1); }
static uint64_t now(void) {
    uint64_t m = 0;
    syscall(SYS_rt_sigprocmask, SIG_BLOCK, 0, &m, 8);
    return m;
}
static void set(uint64_t m) { syscall(SYS_rt_sigprocmask, SIG_SETMASK, &m, 0, 8); }
static void on(int s, void (*f)(int, siginfo_t *, void *), int flags, uint64_t mask) {
    struct sigaction a = {.sa_sigaction = f, .sa_flags = SA_SIGINFO | flags};
    sigemptyset(&a.sa_mask);
    for (int i = 1; i < 32; i++)
        if (mask & bit(i)) sigaddset(&a.sa_mask, i);
    sigaction(s, &a, 0);
}
static volatile int hits, other, depth, deepest;
static volatile uint64_t inside, saved;
static volatile int mode;
static void count(int s, siginfo_t *i, void *p) { other++; }
static void look(int s, siginfo_t *i, void *p) {
    uint64_t *m = (uint64_t *)&((ucontext_t *)p)->uc_sigmask;
    hits++;
    inside = now();
    memcpy((void *)&saved, m, 8);
    if (mode == 1) {
        uint64_t v = saved | bit(SIGUSR2);
        memcpy(m, &v, 8);
    }
    if (mode == 2) {
        uint64_t v = saved & ~bit(SIGUSR2);
        memcpy(m, &v, 8);
    }
    if (mode == 3) {
        sigset_t b;
        sigemptyset(&b);
        sigaddset(&b, SIGUSR2);
        sigprocmask(SIG_BLOCK, &b, 0);
    }
    if (mode == 4) kill(getpid(), SIGUSR2);
}
static int masks(void) {
    set(bit(SIGHUP));
    on(SIGUSR1, look, 0, bit(SIGWINCH));
    on(SIGUSR2, count, 0, 0);
    on(SIGHUP, count, 0, 0);
    raise(SIGUSR1);
    if (hits != 1) BAD("masks: the handler was not called");
    if (inside != (bit(SIGHUP) | bit(SIGUSR1) | bit(SIGWINCH))) BAD("masks: in the handler %llx", (long long)inside);
    if (saved != bit(SIGHUP)) BAD("masks: in the frame %llx", (long long)saved);
    if (now() != bit(SIGHUP)) BAD("masks: afterwards %llx", (long long)now());
    on(SIGUSR1, look, SA_NODEFER, 0);
    raise(SIGUSR1);
    if (inside != bit(SIGHUP)) BAD("masks: NODEFER %llx", (long long)inside);
    on(SIGUSR1, look, 0, 0);
    mode = 1;
    raise(SIGUSR1);
    if (now() != (bit(SIGHUP) | bit(SIGUSR2))) BAD("masks: the handler blocked it, the result is %llx", (long long)now());
    raise(SIGUSR2);
    if (other) BAD("masks: the blocked one came");
    mode = 2;
    raise(SIGUSR1);
    if (now() != bit(SIGHUP)) BAD("masks: the handler unblocked it, the result is %llx", (long long)now());
    if (other != 1) BAD("masks: the pending one did not come");
    mode = 3;
    raise(SIGUSR1);
    if (now() != bit(SIGHUP)) BAD("masks: a block made inside the handler stayed: %llx", (long long)now());
    raise(SIGUSR2);
    if (other != 2) BAD("masks: the signal is lost");
    mode = 4;
    set(bit(SIGUSR2));
    raise(SIGUSR1);
    if (other != 2) BAD("masks: the blocked one came in the handler");
    set(0);
    if (other != 3) BAD("masks: the blocked one is lost");
    return 0;
}
// Waiting with a mask of its own: the signal is blocked all the time except for this moment
static int waits(void) {
    int e = epoll_create1(0), p[2];
    pipe(p);
    on(SIGALRM, count, SA_RESTART, 0);
    set(bit(SIGALRM));
    sigset_t none;
    sigemptyset(&none);
    struct timespec long_ = {3, 0};
    struct epoll_event v;
    for (int i = 0; i < 40; i++) {
        struct itimerval t = {{0, 0}, {0, 1500}};
        setitimer(ITIMER_REAL, &t, 0);
        struct pollfd f = {p[0], POLLIN};
        fd_set r;
        FD_ZERO(&r);
        FD_SET(p[0], &r);
        int got, was = other;
        errno = 0;
        switch (i % 4) {
        case 0: got = ppoll(&f, 1, &long_, &none); break;
        case 1: got = pselect(p[0] + 1, &r, 0, 0, &long_, &none); break;
        case 2: got = epoll_pwait(e, &v, 1, 3000, &none); break;
        default: got = sigsuspend(&none);
        }
        if (got != -1 || errno != EINTR) BAD("waits: way %d: %d %m", i % 4, got);
        if (other != was + 1) BAD("waits: way %d: the handler was called %d times", i % 4, other - was);
        if (now() != bit(SIGALRM)) BAD("waits: the mask %llx", (long long)now());
    }
    return 0;
}
// A system call waits for a blocked signal while other handlers run: the signal must not get lost in them
static int queued[70000];
static volatile int first, last;
static void keep(int s, siginfo_t *i, void *p) {
    int k = last;
    if (k < 70000) queued[k] = i->si_value.sival_int;
    last = k + 1;
}
static NI uint64_t burn(long n) {
    uint64_t h = 1;
    for (long i = 0; i < n; i++) h = (h ^ i) * 1099511628211ull + (h >> 7);
    return h;
}
static int takes(void) {
    int rt = SIGRTMIN + 3;
    sigset_t w;
    sigemptyset(&w);
    sigaddset(&w, rt);
    sigprocmask(SIG_BLOCK, &w, 0);
    on(SIGALRM, count, 0, 0);
    on(rt, keep, 0, 0);
    struct itimerval t = {{0, 200}, {0, 200}};
    setitimer(ITIMER_REAL, &t, 0);
    uint64_t want = burn(20000);
    pid_t me = getpid(), c = fork();
    if (!c) {
        for (int i = 0; i < 3000; i++) {
            while (sigqueue(me, rt, (union sigval){.sival_int = i})) {
                if (errno != EAGAIN) _exit(1);
                usleep(100);
            }
            if (i % 50 == 0) usleep(300);
        }
        _exit(0);
    }
    for (int i = 0; i < 3000; i++) {
        siginfo_t s;
        struct timespec limit = {5, 0};
        int r;
        while ((r = sigtimedwait(&w, &s, &limit)) < 0 && errno == EINTR);
        if (r != rt) BAD("takes: silence after %d signals", i);
        if (s.si_value.sival_int != i) BAD("takes: expected %d, got %d", i, s.si_value.sival_int);
        if (i % 100 == 0 && burn(20000) != want) BAD("takes: the result");
    }
    waitpid(c, 0, 0);
    if (last) BAD("takes: the blocked one got into the handler");
    return 0;
}
// Many signals while the program computes: each must come once and in order
static int storm(void) {
    int rt = SIGRTMIN + 4, n = 60000;
    on(rt, keep, SA_RESTART, 0);
    on(SIGALRM, count, SA_RESTART, 0);
    struct itimerval t = {{0, 300}, {0, 300}};
    setitimer(ITIMER_REAL, &t, 0);
    uint64_t want = burn(1000);
    pid_t me = getpid(), c = fork();
    if (!c) {
        for (int i = 0; i < n; i++)
            while (sigqueue(me, rt, (union sigval){.sival_int = i})) {
                if (errno != EAGAIN) _exit(1);
                sched_yield();
            }
        _exit(0);
    }
    time_t end = time(0) + 30;
    while (last < n && time(0) < end)
        if (burn(1000) != want) BAD("storm: the result");
    waitpid(c, 0, 0);
    if (last != n) BAD("storm: %d of %d came", last, n);
    for (int i = 0; i < n; i++)
        if (queued[i] != i) BAD("storm: at place %d came %d", i, queued[i]);
    return 0;
}
// A jump out of a handler, many times in a row
static sigjmp_buf out;
static char *hole;
static void away(int s, siginfo_t *i, void *p) {
    hits++;
    siglongjmp(out, 1);
}
static NI int poke(int d) {
    char pad[64];
    memset(pad, d, sizeof pad);
    __asm__("" ::"r"(pad) : "memory");
    return d ? poke(d - 1) + pad[1] : *(volatile char *)hole;
}
static int jumps(void) {
    stack_t st = {.ss_sp = malloc(65536), .ss_size = 65536};
    sigaltstack(&st, 0);
    for (int way = 0; way < 4; way++) {
        on(SIGSEGV, away, way & 1 ? SA_ONSTACK : 0, 0);
        on(SIGUSR1, away, way & 1 ? SA_ONSTACK : 0, 0);
        hits = 0;
        volatile int i = 0;
        for (; i < 20000; i++)
            if (!sigsetjmp(out, 1)) {
                if (way & 2) raise(SIGUSR1);
                else poke(i % 20);
                BAD("jumps: did not get out");
            }
        if (hits != 20000) BAD("jumps: way %d: %d times", way, hits);
        if (now()) BAD("jumps: the mask %llx", (long long)now());
    }
    return 0;
}
static void nest(int s, siginfo_t *i, void *p) {
    depth++;
    if (depth > deepest) deepest = depth;
    if (depth < 30) raise(s);
    hits++;
    depth--;
}
static void edge(int s, siginfo_t *i, void *p) {
    stack_t st;
    sigaltstack(0, &st);
    char here;
    other = st.ss_flags;
    if (&here < (char *)st.ss_sp || &here > (char *)st.ss_sp + st.ss_size) other = -1;
    hits++;
}
static void *write_late(void *p) {
    usleep(30000);
    write(*(int *)p, "x", 1);
    return 0;
}
static int flags(void) {
    on(SIGUSR1, nest, SA_NODEFER, 0);
    raise(SIGUSR1);
    if (deepest != 30 || hits != 30) BAD("flags: nested %d deep", deepest);
    on(SIGUSR1, count, SA_RESETHAND, 0);
    raise(SIGUSR1);
    struct sigaction a;
    sigaction(SIGUSR1, 0, &a);
    if (other != 1 || a.sa_handler != SIG_DFL) BAD("flags: RESETHAND");
    stack_t st = {.ss_sp = malloc(65536), .ss_size = 65536};
    sigaltstack(&st, 0);
    on(SIGUSR1, edge, SA_ONSTACK, 0);
    raise(SIGUSR1);
    if (other != SS_ONSTACK) BAD("flags: own stack %d", other);
    sigaltstack(0, &st);
    if (st.ss_flags) BAD("flags: after own stack %d", st.ss_flags);
    for (int k = 0; k < 2; k++) {
        int p[2];
        pipe(p);
        on(SIGALRM, count, k ? SA_RESTART : 0, 0);
        struct itimerval t = {{0, 5000}, {0, 5000}}, off = {};
        setitimer(ITIMER_REAL, &t, 0);
        pthread_t w;
        pthread_create(&w, 0, write_late, p + 1);
        char c;
        int r = read(p[0], &c, 1), e = errno;
        setitimer(ITIMER_REAL, &off, 0);
        errno = e;
        if (k ? r != 1 : r != -1 || errno != EINTR) BAD("flags: read %d with RESTART=%d", r, k);
        pthread_join(w, 0);
    }
    return 0;
}
// A signal to a thread that only computes and makes no system calls
static volatile int stop;
static void *spin(void *p) {
    uint64_t n = 0;
    while (!stop) n += burn(100) & 1;
    return (void *)(uintptr_t)n;
}
static int threads(void) {
    pthread_t t[4];
    on(SIGUSR1, count, 0, 0);
    for (int i = 0; i < 4; i++) pthread_create(t + i, 0, spin, 0);
    for (int i = 0; i < 4000; i++) {
        int was = other;
        pthread_kill(t[i & 3], SIGUSR1);
        for (long k = 0; other == was; k++) {
            if (k > 1000) usleep(1000);
            if (k > 4000) BAD("threads: signal %d did not arrive", i);
        }
    }
    stop = 1;
    for (int i = 0; i < 4; i++) pthread_join(t[i], 0);
    return 0;
}
static int child(void) { // SIGCHLD and blocking around fork, as in shells
    on(SIGCHLD, count, SA_RESTART, 0);
    sigset_t c, none;
    sigemptyset(&none);
    sigemptyset(&c);
    sigaddset(&c, SIGCHLD);
    int all = 0;
    for (int i = 0; i < 300; i++) {
        sigprocmask(SIG_BLOCK, &c, 0);
        int was = other;
        pid_t p = fork();
        if (!p) _exit(i & 63);
        while (other == was) sigsuspend(&none);
        int s;
        if (waitpid(p, &s, 0) != p || WEXITSTATUS(s) != (i & 63)) BAD("child: the exit code");
        sigprocmask(SIG_UNBLOCK, &c, 0);
        all += other - was;
    }
    if (all != 300) BAD("child: %d", all);
    return 0;
}
// A handler goes to another coroutine and returns later and out of order: homemade threads take turns this way
static ucontext_t fiber[5];
static char stacks[5][65536] __attribute__((aligned(16)));
static volatile int here, wrong, slept, rounds[5];
static uint64_t sums[5];
static void turn(int s, siginfo_t *i, void *p) {
    int was = here;
    here = (was + 1) % 5;
    hits++;
    swapcontext(fiber + was, fiber + here);
}
static void work(int k) {
    if (burn(3000 + k) != sums[k]) wrong++;
    rounds[k]++;
    if (k == 3) {
        struct timespec t = {0, 700000};
        if (!nanosleep(&t, 0)) slept |= 1;
        else if (errno == EINTR) slept |= 2;
        else wrong++;
    }
    if (k == 2 && getppid() <= 0) wrong++;
}
static void forever(int k) {
    sigset_t a;
    sigemptyset(&a);
    sigaddset(&a, SIGALRM);
    sigprocmask(SIG_UNBLOCK, &a, 0);
    for (;;) work(k);
}
static int fibers(void) {
    on(SIGALRM, turn, 0, 0);
    for (int k = 0; k < 5; k++) sums[k] = burn(3000 + k);
    for (int k = 1; k < 5; k++) {
        getcontext(fiber + k);
        fiber[k].uc_stack.ss_sp = stacks[k];
        fiber[k].uc_stack.ss_size = sizeof stacks[k];
        sigaddset(&fiber[k].uc_sigmask, SIGALRM);
        makecontext(fiber + k, (void (*)(void))forever, 1, k);
    } // or the signal would catch swapcontext halfway
    struct itimerval t = {{0, 200}, {0, 200}}, none = {};
    setitimer(ITIMER_REAL, &t, 0);
    for (time_t end = time(0) + 3; time(0) < end;) work(0);
    setitimer(ITIMER_REAL, &none, 0);
    if (wrong) BAD("fibers: errors %d", wrong);
    if (hits < 1000) BAD("fibers: switches %d", hits);
    if (!(slept & 2)) BAD("fibers: the sleep was not interrupted (%d)", slept);
    for (int k = 0; k < 5; k++)
        if (rounds[k] < 20) BAD("fibers: coroutine %d made %d rounds", k, rounds[k]);
    if (now()) BAD("fibers: the mask");
    return 0;
}
// A vfork child shares memory with its parent: from this posix_spawn in glibc learns that there is no such program, and
// busybox and gcc learn that it did not start
static NI int tell(int how) {
    volatile int said = 0;
    pid_t p = vfork();
    if (!p) {
        said = 7;
        if (how == 1) execl("/none", "x", (char *)0);
        if (how == 2) {
            closefrom(3);
            execl("/none", "x", (char *)0);
        }
        if (how == 3) execl("/proc/self/exe", "m", "quiet", (char *)0);
        if (how) said = errno;
        _exit(0);
    }
    int s;
    waitpid(p, &s, 0);
    return s ? -1 : said;
}
static int spawns(void) {
    extern char **environ;
    char *v[] = {"x", "quiet", 0};
    pid_t p;
    int e, s, f[2];
    posix_spawn_file_actions_t a;
    posix_spawn_file_actions_init(&a);
    posix_spawn_file_actions_addclosefrom_np(&a, 3);
    if ((e = posix_spawn(&p, "/none", 0, 0, v, environ)) != ENOENT) BAD("spawns: there is no program, the answer is %d", e);
    if ((e = posix_spawn(&p, "/", 0, 0, v, environ)) != EACCES) BAD("spawns: it is a folder, the answer is %d", e);
    if ((e = posix_spawn(&p, "/none", &a, 0, v, environ)) != ENOENT) BAD("spawns: with closing of files the answer is %d", e);
    if ((e = posix_spawnp(&p, "nosuch", 0, 0, v, environ)) != ENOENT) BAD("spawns: a search in PATH, the answer is %d", e);
    if (posix_spawn(&p, "/proc/self/exe", 0, 0, v, environ) || waitpid(p, &s, 0) != p || s)
        BAD("spawns: a good program did not start");
    int want[] = {7, ENOENT, ENOENT, 7};
    for (int i = 0; i < 4; i++)
        if ((e = tell(i)) != want[i]) BAD("spawns: vfork way %d: %d instead of %d", i, e, want[i]);
    // A grandchild does not hold the parent, and files of the child get their usual numbers
    pipe(f);
    int free_ = dup(0);
    close(free_);
    if (!(p = vfork())) {
        if (dup(0) != free_) _exit(1);
        if (!fork()) {
            char c;
            close(f[1]);
            read(f[0], &c, 1);
            _exit(0);
        }
        _exit(0);
    }
    close(f[0]);
    close(f[1]);
    waitpid(p, &s, 0);
    if (s) BAD("spawns: a file number in the child");
    // No file numbers are free, and the child is still created
    struct rlimit all, few;
    getrlimit(RLIMIT_NOFILE, &all);
    few = all;
    few.rlim_cur = free_ = dup(0);
    close(free_);
    setrlimit(RLIMIT_NOFILE, &few);
    e = posix_spawn(&p, "/none", 0, 0, v, environ);
    int told = tell(0);
    setrlimit(RLIMIT_NOFILE, &all);
    if (e != ENOENT || told != 7) BAD("spawns: without free numbers the answers are %d and %d", e, told);
    return 0;
}
// A child with a descriptor (pidfd), and a child that is born straight to its grandparent
static int births(void) {
    int fd = -1, s, f[2];
    char c;
    pipe(f);
    pid_t p = syscall(SYS_clone, CLONE_PIDFD | SIGCHLD, 0, &fd, 0, 0);
    if (!p) {
        read(f[0], &c, 1);
        _exit(7);
    }
    struct pollfd q = {fd, POLLIN};
    if (fd < 0) BAD("births: there is no descriptor");
    if (poll(&q, 1, 5) != 0) BAD("births: the descriptor was ready too early");
    write(f[1], "", 1);
    if (poll(&q, 1, 3000) != 1) BAD("births: the descriptor is silent");
    if (waitpid(p, &s, 0) != p || WEXITSTATUS(s) != 7) BAD("births: the exit code of the child");
    close(fd);
    if (!(p = fork())) {
        pid_t q = syscall(SYS_clone, CLONE_PARENT | SIGCHLD, 0, 0, 0, 0);
        if (!q) {
            usleep(30000);
            _exit(9);
        }
        write(f[1], &q, sizeof q);
        _exit(0);
    }
    pid_t grand = 0;
    read(f[0], &grand, sizeof grand);
    if (waitpid(p, &s, 0) != p || s) BAD("births: the child");
    if (waitpid(grand, &s, 0) != grand || WEXITSTATUS(s) != 9) BAD("births: the grandchild did not go to the grandparent");
    return 0;
}
// A process in a namespace of its own. Go creates it without copying memory (VM, VFORK). The parent's threads live on
static volatile long turns[3];
static void *beat(void *p) {
    for (;;) {
        ++*(volatile long *)p;
        usleep(200);
    }
}
static char names[2][65];
static int renamed(void *p) {
    if (sethostname("other", 5)) _exit(1);
    gethostname(names[1], 65);
    if (strcmp(names[1], "other")) _exit(2);
    if (p) execl("/proc/self/exe", "m", "quiet", (char *)0);
    _exit(p ? 3 : 5);
}
// The stack of the main thread grows up to the limit that is set now, and not a step further
static __attribute__((noinline)) long deep(long n, volatile char *up) {
    volatile char b[4096];
    b[0] = up[0];
    return n ? deep(n - 1, b) + b[0] : 0;
} // a piece of the stack is passed on, or the compiler would make a loop of the recursion
static void drown(int s) { _exit(s == SIGSEGV ? 7 : 8); }
static const char *me;
static int limits(void) {
    static const struct {
        long before, inside, use;
        int want;
    } all[] = {// the limit before the start and the one the program sets itself, how much to take (MB), how it ends
        {8, 0, 6, 0}, {8, 0, 12, 7}, {8, 64, 48, 0}, {8, 64, 70, 7}, {100, 0, 90, 0}, {100, 0, 110, 7}, {-1, 0, 100, 0},
        {1, 0, 0, 0}, {0, 0, 0, 0}, {1, 32, 24, 0}};
    for (int i = 0; i < 10; i++) {
        fflush(0);
        pid_t p = fork();
        int s;
        if (!p) {
            struct rlimit r;
            getrlimit(RLIMIT_STACK, &r);
            r.rlim_cur = all[i].before < 0 ? r.rlim_max : all[i].before ? all[i].before << 20 : 128 << 10;
            setrlimit(RLIMIT_STACK, &r);
            char a[3][24];
            sprintf(a[0], "%ld", all[i].inside);
            sprintf(a[1], "%ld", all[i].use);
            execl(me, me, "dive", a[0], a[1], (char *)0);
            _exit(9);
        }
        waitpid(p, &s, 0);
        if (s != all[i].want << 8)
            BAD("limits: limit %ld MB, then %ld, to take %ld: code %x instead of %x", all[i].before, all[i].inside, all[i].use, s,
                all[i].want << 8);
    }
    return 0;
}
static int dive(long inside, long use) {
    static char own[65536];
    stack_t st = {.ss_sp = own, .ss_size = sizeof own};
    struct sigaction a = {.sa_handler = drown, .sa_flags = SA_ONSTACK};
    sigaltstack(&st, 0);
    sigaction(SIGSEGV, &a, 0);
    if (inside) {
        struct rlimit r;
        getrlimit(RLIMIT_STACK, &r);
        r.rlim_cur = inside << 20;
        if (setrlimit(RLIMIT_STACK, &r)) return 3;
    }
    long n = (use << 20) / 4200;
    volatile char one = 1;
    return deep(n, &one) == n ? 0 : 4;
}
// Numbers of system calls that do not exist yet. New programs try them and do without
static int numbers(void) {
    static const long all[] = {490, 511, 512, 5000, 1 << 20, -1};
    for (int i = 0; i < 6; i++) {
        errno = 0;
        long r = syscall(all[i], 1, 2, 3, 4, 5, 6);
        if (r != -1 || errno != ENOSYS) BAD("numbers: number %ld, answer %ld, %m", all[i], r);
    }
    return 0;
}
// How a program with a fault ends. Such a signal can be neither blocked nor ignored: the instruction would fail forever
#if defined __x86_64__ || defined __i386__
#define ILLEGAL "ud2"
#define BREAK "int3"
#else
#define ILLEGAL ".inst 0"
#define BREAK "brk #0"
#endif
static volatile int zero_;
static char *volatile past; // a page past the end of the file
static void err(int s) {
    switch (s) {
    case SIGSEGV: *(volatile int *)8 = 1; break;
    case SIGILL: __asm__ volatile(ILLEGAL); break;
    case SIGTRAP: __asm__ volatile(BREAK); break;
    case SIGBUS: *past = 1; break;
    case SIGFPE: zero_ = 7 / zero_;
    }
}
static void repeat(int s, siginfo_t *i, void *p) {
    if (++hits == 3) _exit(5);
    err(s);
}
static int deaths(void) {
    static const int all[] = {SIGSEGV, SIGILL, SIGTRAP, SIGBUS, SIGFPE};
    int f = memfd_create("past", 0), n = 5;
    past = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, f, 0);
#if !defined __x86_64__ && !defined __i386__
    n = 4; // on arm64 division by zero is not an error
#endif
    for (int k = 0; k < n; k++)
        for (int way = 0; way < 7; way++) {
            const int s = all[k], want = way == 4 ? 5 << 8 : way == 5 ? 6 << 8 : s;
            fflush(0);
            pid_t p = fork();
            int st;
            if (!p) {
                alarm(10);
                if (way == 1 || way == 5) signal(s, SIG_IGN);
                if (way == 2 || way == 3) on(s, repeat, 0, 0);
                if (way == 4) on(s, repeat, SA_NODEFER, 0);
                if (way == 2 || way == 6) set(bit(s));
                if (way < 5) err(s);
                else kill(getpid(), s);
                if (way == 6) {
                    usleep(1000);
                    set(0);
                }
                _exit(way == 5 ? 6 : 7);
            }
            waitpid(p, &st, 0);
            st &= ~0x80;
            if (st != want)
                BAD("deaths: signal %d, %s: code %x instead of %x", s,
                    (const char *[]){"as it is", "ignored", "blocked", "a fault in the handler",
                        "a fault in the handler, a repeat is allowed", "ignored, sent", "blocked, sent, unblocked"}[way],
                    st, want);
        }
    return 0;
}
// A new program ignores and blocks the same signals as the one before, but has none of its handlers. nohup needs this
static int deaf(int s) { return s == SIGHUP || s == SIGINT || s == SIGPIPE || s == SIGCHLD || s == SIGUSR2; }
static int heir(void) {
    struct sigaction a;
    for (int s = 1; s < 32; s++) {
        if (s == SIGKILL || s == SIGSTOP) continue;
        sigaction(s, 0, &a);
        if (a.sa_handler != (deaf(s) ? SIG_IGN : SIG_DFL)) BAD("inherits: signal %d: %p", s, (void *)a.sa_handler);
    }
    if (now() != (bit(SIGUSR1) | bit(SIGTERM))) BAD("inherits: blocked %llx", (long long)now());
    sigset_t w;
    sigpending(&w);
    if (!sigismember(&w, SIGTERM) || sigismember(&w, SIGUSR1)) BAD("inherits: the pending signal is gone");
    if (signal(SIGHUP, SIG_DFL) != SIG_IGN) BAD("inherits: SIGHUP is not ignored");
    if (signal(SIGHUP, SIG_IGN) != SIG_DFL) BAD("inherits: the old setting did not come back");
    raise(SIGHUP);
    raise(SIGINT);
    on(SIGTERM, count, 0, 0);
    set(0);
    if (other != 1) BAD("inherits: the pending signal came %d times", other);
    on(SIGHUP, count, SA_RESETHAND, 0);
    raise(SIGHUP);
    if (other != 2 || signal(SIGHUP, SIG_DFL) != SIG_DFL) BAD("inherits: a one-time handler stayed");
    on(SIGHUP, count, SA_RESETHAND, 0);
    fflush(0);
    signal(SIGCHLD, SIG_DFL);
    pid_t p = fork();
    int st = 0;
    if (!p) {
        raise(SIGHUP);
        raise(SIGHUP);
        _exit(3);
    }
    waitpid(p, &st, 0);
    if (st != SIGHUP) BAD("inherits: after a one-time handler the code is %x", st);
    return 0;
}
static int inherits(void) {
    fflush(0);
    pid_t p = fork();
    int s;
    if (!p) {
        for (int i = 1; i < 32; i++) signal(i, deaf(i) ? SIG_IGN : SIG_DFL);
        on(SIGWINCH, count, 0, 0);
        on(SIGSEGV, count, SA_ONSTACK, 0);
        set(bit(SIGUSR1) | bit(SIGTERM));
        raise(SIGTERM);
        execl(me, me, "heir", (char *)0);
        _exit(9);
    }
    waitpid(p, &s, 0);
    return !!s;
}
// Programs ask the kernel whether such memory exists: they have it read a signal mask from there (abseil, gperftools)
static int probes(void) {
    char *p = mmap(0, 3 * 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    mprotect(p + 4096, 4096, PROT_NONE);
    munmap(p + 8192, 4096);
    void *bad[] = {p + 4096, p + 8192, p + 4092, (void *)8};
    memset(p, 0, 4096);
    uint64_t was = 0;
    if (syscall(SYS_rt_sigprocmask, -1, p, 0, 8) != -1 || errno != EINVAL) BAD("probes: the memory is there, the answer is %m");
    set(bit(SIGUSR2));
    for (int i = 0; i < 4; i++) {
        if (syscall(SYS_rt_sigprocmask, -1, bad[i], 0, 8) != -1 || errno != EFAULT) BAD("probes: mask %d: %m", i);
        if (syscall(SYS_rt_sigprocmask, SIG_BLOCK, 0, bad[i], 8) != -1 || errno != EFAULT)
            BAD("probes: old mask %d: %m", i);
        if (syscall(SYS_rt_sigaction, SIGUSR1, bad[i], 0, 8) != -1 || errno != EFAULT) BAD("probes: handler %d: %m", i);
        if (syscall(SYS_rt_sigaction, SIGUSR1, 0, bad[i], 8) != -1 || errno != EFAULT)
            BAD("probes: old handler %d: %m", i);
        if (i == 2) continue; /* an empty string is there, it can be read */
        if (open(bad[i], O_RDONLY) != -1 || errno != EFAULT) BAD("probes: open %d: %m", i);
        if (access(bad[i], F_OK) != -1 || errno != EFAULT) BAD("probes: access %d: %m", i);
        struct stat t;
        if (stat(bad[i], &t) != -1 || errno != EFAULT) BAD("probes: stat %d: %m", i);
        if (execve(bad[i], 0, 0) != -1 || errno != EFAULT) BAD("probes: execve %d: %m", i);
        if (syscall(SYS_pipe2, bad[i], 0) != -1 || errno != EFAULT) BAD("probes: pipe %d: %m", i);
    }
    if (syscall(SYS_rt_sigprocmask, SIG_BLOCK, 0, &was, 8) || was != bit(SIGUSR2))
        BAD("probes: the mask became %llx", (long long)was);
    if (syscall(SYS_rt_sigaction, 0, 0, 0, 8) != -1 || errno != EINVAL) BAD("probes: signal 0");
    if (syscall(SYS_rt_sigaction, -1, 0, 0, 8) != -1 || errno != EINVAL) BAD("probes: signal -1");
    // The new and the old in one place of memory
    struct {
        void *handler;
        unsigned long flags, restorer;
        uint64_t mask;
    } a = {(void *)SIG_IGN, 0, 0, 0};
    if (syscall(SYS_rt_sigaction, SIGUSR1, &a, &a, 8) || a.handler != (void *)SIG_DFL) BAD("probes: old %p", a.handler);
    a.handler = 0;
    if (syscall(SYS_rt_sigaction, SIGUSR1, 0, &a, 8) || a.handler != (void *)SIG_IGN) BAD("probes: new %p", a.handler);
    return 0;
}
// Lock all memory (vault and elasticsearch do so): the program lives on and does not take hundreds of megabytes
static void *quiet_(void *p) { return burn(1000) ? p : 0; }
static long resident(void) {
    long all = 0, own = 0;
    FILE *f = fopen("/proc/self/statm", "r");
    if (f) {
        if (fscanf(f, "%ld %ld", &all, &own) != 2) own = 0;
        fclose(f);
    }
    return own * (getpagesize() / 1024) / 1024;
}
static int locks(void) {
    struct rlimit r = {RLIM_INFINITY, RLIM_INFINITY};
    setrlimit(RLIMIT_MEMLOCK, &r);
    if (mlockall(8) != -1 || errno != EINVAL) BAD("locks: wrong flags were accepted");
    if (mlockall(MCL_CURRENT | MCL_FUTURE)) {
        if (errno == EPERM || errno == ENOMEM) return 0; /* a container may not */
        BAD("locks: %m");
    }
    for (int i = 0; i < 8; i++) {
        pthread_t t;
        if (pthread_create(&t, 0, quiet_, &t)) BAD("locks: thread %d: %m", i);
        pthread_join(t, 0);
    }
    char *p = mmap(0, 1 << 20, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (p == MAP_FAILED) BAD("locks: %m");
    memset(p, 1, 1 << 20);
    long m = resident();
    if (m > 200) BAD("locks: %ld MB taken", m);
    if (munlockall()) BAD("locks: munlockall %m");
    return 0;
}
static int spaces(void) {
    gethostname(names[0], 65);
    pthread_t t;
    for (int i = 0; i < 3; i++) pthread_create(&t, 0, beat, (void *)&turns[i]);
    static char stack[65536] __attribute__((aligned(16)));
    int s;
    for (int i = 0; i < 20; i++) {
        pid_t p = syscall(SYS_clone, CLONE_NEWUTS | SIGCHLD, 0, 0, 0, 0);
        if (!p) renamed(0);
        if (p < 0 && errno == EPERM) return 0; /* a container without rights may not */
        if (p < 0 || waitpid(p, &s, 0) != p || WEXITSTATUS(s) != 5) BAD("spaces: a copy of memory, %d, code %x %m", p, s);
        p = clone(renamed, stack + sizeof stack, CLONE_VM | CLONE_VFORK | CLONE_NEWUTS | SIGCHLD, (void *)1);
        if (p < 0 || waitpid(p, &s, 0) != p || s) BAD("spaces: shared memory, %d, code %x %m", p, s);
        long was[3];
        for (int k = 0; k < 3; k++) was[k] = turns[k];
        for (int k = 0; k < 3; k++) {
            for (int w = 0; turns[k] == was[k] && w < 300; w++) usleep(10000);
            if (turns[k] == was[k]) BAD("spaces: thread %d of the parent has stopped", k);
        }
    }
    char now_[65];
    gethostname(now_, 65);
    if (strcmp(now_, names[0])) BAD("spaces: the name of the machine has changed for the parent");
    return 0;
}
// Rounding: a handler starts with the usual mode (as in Linux on x86), and the mode it chooses stays in the handler
static volatile double one = 1, three = 3, third;
static volatile int begins = -1;
static void turned(int s, siginfo_t *i, void *p) {
    if (begins != FE_UPWARD) begins = fegetround();
    fesetround(FE_TOWARDZERO);
    hits++;
}
static int rounding(void) {
    third = one / three;
    double near = third;
    fesetround(FE_UPWARD);
    third = one / three;
    double up = third;
    if (up == near) BAD("rounding: does not round up");
    on(SIGALRM, turned, 0, 0);
    struct itimerval t = {{0, 200}, {0, 200}}, none = {};
    setitimer(ITIMER_REAL, &t, 0);
    long n = 0;
    while (hits < 500 && (third = one / three) == up) n++;
    setitimer(ITIMER_REAL, &none, 0);
    if (hits < 500) BAD("rounding: after handler %d it rounds in another way (%ld)", hits, n);
    if (fegetround() != FE_UPWARD) BAD("rounding: %x stayed", fegetround());
#if defined __x86_64__ || defined __i386__
    if (begins != FE_TONEAREST) BAD("rounding: the handler started with %x", begins);
#endif
    return 0;
}
// More threads than allowed (--pids-limit, ulimit -u): the extra one is not created, the program hears it and lives on
static void *parked(void *p) {
    sem_wait(p);
    return p;
}
static int crowd(void) {
    enum { MAX = 12 };
    struct rlimit r = {MAX, MAX};
    sem_t go;
    sem_init(&go, 0, 0);
    setrlimit(RLIMIT_NPROC, &r);
    if (setuid(50000 + getpid())) BAD("crowd: %m");
    for (int k = 0, late = 0; k < 3; k++) {
        pthread_t t[MAX * 2];
        int n = 0, e = 0;
        while (n < MAX * 2 && !(e = pthread_create(t + n, 0, parked, &go))) n++;
        int f = n == MAX - 1 ? fork() : -2, fe = errno;
        if (!f) _exit(0);
        for (int i = 0; i < n; i++) sem_post(&go);
        for (int i = 0; i < n; i++) pthread_join(t[i], 0);
        if (n < MAX - 1 && e == EAGAIN && k && late++ < 300) {
            k--;
            usleep(10000);
            continue;
        } // the threads before them are still leaving
        if (n != MAX - 1 || e != EAGAIN) BAD("crowd: round %d, threads %d, then error %d", k, n, e);
        if (f != -1 || fe != EAGAIN) BAD("crowd: an extra process: %d, error %d", f, fe);
    }
    return 0;
}
// The old call getdents, glibc before 2.28 reads folders with it (centos 7, debian 9, ubuntu
// 18.04). The entries are the same as those of getdents64, but the type is in the last byte.
static int folders(void) {
#ifdef SYS_getdents
    struct old {
        unsigned long ino, off;
        unsigned short len;
        char name[];
    };
    struct wide {
        uint64_t ino, off;
        unsigned short len;
        unsigned char type;
        char name[];
    };
    enum { MANY = 120 };
    static char all[32768], part[32768];
    char dir[] = "/tmp/foldersXXXXXX", path[400], name[300];
    const int sizes[] = {32768, 4096, 600, 320};
    if (!mkdtemp(dir)) BAD("folders: %m");
    for (int i = 0; i < MANY; i++) {
        memset(name, 'a' + i % 26, 300);
        sprintf(name + i, "%d", i);
        snprintf(path, sizeof path, "%s/%s", dir, name);
        if (i % 3 == 0 ? mkdir(path, 0700) : i % 3 == 1 ? symlink("x", path) : mknod(path, S_IFIFO | 0600, 0))
            BAD("folders: %s: %m", path);
    }
    int fd = open(dir, O_RDONLY | O_DIRECTORY), full = 0, bad = 0;
    long n;
    while ((n = syscall(SYS_getdents64, fd, all + full, sizeof all - full)) > 0) full += n;
    for (int k = 0; k < 4 && !bad; k++) {
        int at = 0, seen = 0;
        lseek(fd, 0, SEEK_SET);
        memset(part, 'z', sizeof part);
        while (!bad && (n = syscall(SYS_getdents, fd, part, sizes[k])) > 0)
            for (int i = 0; i < n && !bad; seen++) {
                struct old *o = (void *)(part + i);
                struct wide *w = (void *)(all + at);
                size_t have = strlen(w->name), len = (offsetof(struct old, name) + have + 2 + sizeof(long) - 1) & -sizeof(long);
                if (at >= full || o->len != len || strcmp(o->name, w->name) || o->ino != w->ino ||
                    part[i + o->len - 1] != w->type)
                    bad = printf("folders: buffer %d, entry %d: length %d instead of %zu, name %.20s instead of %.20s\n", sizes[k], seen,
                        o->len, len, o->name, w->name);
                i += o->len;
                at += w->len;
            }
        if (!bad && (n || at != full || seen != MANY + 2))
            bad = printf("folders: buffer %d, entries %d instead of %d, end %ld\n", sizes[k], seen, MANY + 2, n);
    }
    for (int at = 0; at < full;) {
        struct wide *w = (void *)(all + at);
        at += w->len;
        if (w->name[0] != '.') unlinkat(fd, w->name, w->type == 4 ? AT_REMOVEDIR : 0);
    }
    rmdir(dir);
    return !!bad;
#endif
    return 0;
}
int main(int c, char **v) {
    if (c > 3 && !strcmp(v[1], "dive")) return dive(atol(v[2]), atol(v[3]));
    if (c > 1 && !strcmp(v[1], "heir")) return heir();
    // A user has one queue of signals for all of Linux, takes and storm fill it. Then a program in another container
    // has no room: timer_create and pthread_cancel get EAGAIN, a cancelled thread never wakes. So we take a small part.
    setrlimit(RLIMIT_SIGPENDING, &(struct rlimit){1000, 1000});
    me = v[0];
    setvbuf(stdout, 0, _IOLBF, 0);
    int bad = 0;
    if (getenv("LOCKED")) mlockall(MCL_CURRENT | MCL_FUTURE); // the same, but all memory is locked
#define T(f)                                                                   \
    if (c < 2 || !strcmp(v[1], #f)) {                                          \
        fflush(0);                                                             \
        pid_t p = fork();                                                      \
        if (!p) {                                                              \
            hole = 0;                                                          \
            int r = f();                                                       \
            if (!r) printf("%s ok\n", #f);                                     \
            exit(r);                                                           \
        }                                                                      \
        int s;                                                                 \
        waitpid(p, &s, 0);                                                     \
        if (WIFSIGNALED(s)) printf("%s: killed by signal %d\n", #f, WTERMSIG(s)); \
        bad += !!s;                                                            \
    }
    T(masks)
    T(waits) T(takes) T(storm) T(jumps) T(flags) T(threads) T(child) T(fibers) T(spawns) T(births) T(spaces) T(rounding)
        T(numbers) T(limits) T(deaths) T(inherits) T(locks) T(probes) T(crowd) T(folders) return bad;
}
