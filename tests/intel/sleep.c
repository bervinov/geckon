// sleep.c: no signal gets lost while a program sleeps in the kernel, creates threads,
// forks and starts another program in its place. One program for amd64, i386 and arm64
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/file.h>
#include <sys/ipc.h>
#include <sys/mman.h>
#include <sys/msg.h>
#include <sys/select.h>
#include <sys/sem.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/time.h>
#include <sys/uio.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#include <linux/futex.h>
#define BAD(...) return printf(__VA_ARGS__), puts(""), 1
static volatile int ticks, got;
static int *shared;
static pid_t boss;
static void stray(void) {
    if (boss && syscall(SYS_getpid) != boss) shared[3]++;
} // the handler was called in another process
static void tick(int s) {
    ticks++;
    if (shared) shared[1]++;
    stray();
}
static void on(int s, void (*f)(int), int flags) {
    struct sigaction a = {.sa_handler = f, .sa_flags = flags};
    sigemptyset(&a.sa_mask);
    sigaction(s, &a, 0);
}
static void every(int us) {
    struct itimerval t = {{0, us}, {0, us}};
    setitimer(ITIMER_REAL, &t, 0);
}
// A timer of 1-4 µs and a pause of 0 to 5 µs: signals also hit the gap of tens of nanoseconds right before the call
static void aim(int i) {
    struct itimerval t = {{0, 0}, {0, i % 4 + 1}};
    struct timespec a, b;
    clock_gettime(CLOCK_MONOTONIC, &a);
    setitimer(ITIMER_REAL, &t, 0);
    do clock_gettime(CLOCK_MONOTONIC, &b);
    while ((b.tv_sec - a.tv_sec) * 1000000000l + b.tv_nsec - a.tv_nsec < i * 37 % 5000);
}
static double since(struct timespec *a) {
    struct timespec b;
    clock_gettime(CLOCK_MONOTONIC, &b);
    return (b.tv_sec - a->tv_sec) * 1e3 + (b.tv_nsec - a->tv_nsec) / 1e6;
}

// All system calls that sleep. Without SA_RESTART each has to end with
// EINTR, and with it some start over and others do not: man 7 signal
enum {
    READ,
    READV,
    WRITE,
    POLL,
    PPOLL,
    SELECT,
    PSELECT,
    EPOLL,
    EPOLLP,
    NANO,
    CLOCK,
    FUTEX,
    FUTEXT,
    WAIT4,
    WAITID,
    ACCEPT,
    RECV,
    RECVMSG,
    RECVMMSG,
    SEND,
    MSGRCV,
    MSGSND,
    SEMOP,
    SEMTOP,
    FLOCK,
    SETLKW,
    OPEN,
    SIGWAIT,
    PAUSE,
    SUSPEND,
    IPCRCV,
    IPCSEM,
    SCALL,
    KINDS
};
static const struct {
    const char *name;
    int again;
} kind[KINDS] = {{"read", 1}, {"readv", 1}, {"write", 1}, {"poll", 0}, {"ppoll", 0}, {"select", 0}, {"pselect6", 0},
    {"epoll_wait", 0}, {"epoll_pwait", 0}, {"nanosleep", 0}, {"clock_nanosleep", 0}, {"futex", 1}, {"futex with a timeout", 0},
    {"wait4", 1}, {"waitid", 1}, {"accept4", 1}, {"recvfrom", 1}, {"recvmsg", 1}, {"recvmmsg", 1}, {"sendto", 1}, {"msgrcv", 0},
    {"msgsnd", 0}, {"semop", 0}, {"semtimedop", 0}, {"flock", 1}, {"fcntl SETLKW", 1}, {"open", 1}, {"rt_sigtimedwait", 0},
    {"pause", 0}, {"rt_sigsuspend", 0}, {"ipc msgrcv", 0}, {"ipc semop", 0}, {"socketcall recv", 1}};
static int in[2], full[2], sp[2], sf[2], lis, ep, mq, mf, sem, lk, lk2;
static char big[65536];
static struct sockaddr_un addr = {AF_UNIX};
static char fifo[64], lock[64];
static long call(int k) {
    char c[16];
    struct iovec v = {c, 1};
    struct msghdr h = {.msg_iov = &v, .msg_iovlen = 1};
    struct mmsghdr mm = {.msg_hdr = h};
    struct pollfd p = {in[0], POLLIN};
    fd_set r;
    FD_ZERO(&r);
    FD_SET(in[0], &r);
    struct epoll_event e;
    siginfo_t si;
    int st;
    struct {
        long t;
        char m[64];
    } m = {1};
    struct sembuf sb = {0, -1, 0};
    struct flock fl = {.l_type = F_WRLCK};
    uint64_t none = 0, usr = 1ull << (SIGUSR2 - 1);
    struct timeval tv = {9, 0};
#ifdef SYS_nanosleep
    struct {
        long s, n;
    } t = {9, 0};
#endif
    switch (k) {
    case READ: return syscall(SYS_read, in[0], c, 1);
    case READV: return syscall(SYS_readv, in[0], &v, 1);
    case WRITE: return syscall(SYS_write, full[1], big, 4096);
    case POLL: return poll(&p, 1, 9000);
    case PPOLL: return syscall(SYS_ppoll, &p, 1, &t, 0, 8);
#ifdef SYS__newselect
    case SELECT: return syscall(SYS__newselect, in[0] + 1, &r, 0, 0, &tv);
#elif defined SYS_select
    case SELECT: return syscall(SYS_select, in[0] + 1, &r, 0, 0, &tv);
#else
    case SELECT: return select(in[0] + 1, &r, 0, 0, &tv);
#endif
    case PSELECT: return syscall(SYS_pselect6, in[0] + 1, &r, 0, 0, &t, 0);
    case EPOLL: return epoll_wait(ep, &e, 1, 9000);
    case EPOLLP: return syscall(SYS_epoll_pwait, ep, &e, 1, 9000, &none, 8);
    case NANO: return syscall(SYS_nanosleep, &t, &t);
    case CLOCK: return syscall(SYS_clock_nanosleep, CLOCK_MONOTONIC, 0, &t, 0);
    case FUTEX: st = syscall(SYS_futex, shared, FUTEX_WAIT, 0, 0, 0, 0); return st && errno == EAGAIN ? 0 : st;
    case FUTEXT: return syscall(SYS_futex, shared, FUTEX_WAIT, 0, &t, 0, 0);
    case WAIT4: return syscall(SYS_wait4, *shared, &st, 0, 0);
    case WAITID: return syscall(SYS_waitid, P_PID, *shared, &si, WEXITED, 0);
    case ACCEPT:
        st = syscall(SYS_accept4, lis, 0, 0, 0);
        if (st >= 0) close(st);
        return st;
    case RECV: return syscall(SYS_recvfrom, sp[0], c, 1, 0, 0, 0);
    case RECVMSG: return syscall(SYS_recvmsg, sp[0], &h, 0);
    case RECVMMSG: return syscall(SYS_recvmmsg, sp[0], &mm, 1, 0, 0);
    case SEND: return syscall(SYS_sendto, sf[1], big, 4096, 0, 0, 0);
    case MSGRCV: return msgrcv(mq, &m, 8, 5, 0);
    case MSGSND: return msgsnd(mf, &m, 64, 0);
    case SEMOP: return semop(sem, &sb, 1);
    case SEMTOP: {
        struct timespec w = {9, 0};
        return semtimedop(sem, &sb, 1, &w);
    }
    case FLOCK: return syscall(SYS_flock, lk, LOCK_EX);
    case SETLKW: return fcntl(lk2, F_SETLKW, &fl);
    case OPEN:
        st = open(fifo, O_RDONLY);
        if (st >= 0) close(st);
        return st;
    case SIGWAIT: return syscall(SYS_rt_sigtimedwait, &usr, &si, &t, 8);
    case PAUSE: return pause();
    case SUSPEND: return syscall(SYS_rt_sigsuspend, &none, 8);
#ifdef SYS_ipc
    case IPCRCV: {
        struct {
            void *p;
            long t;
        } two = {&m, 5};
        return syscall(SYS_ipc, 12, mq, 8, 0, &two, 0);
    }
    case IPCSEM: return syscall(SYS_ipc, 1, sem, 1, 0, &sb, 0);
#endif
#ifdef SYS_socketcall
    case SCALL: {
        long a[4] = {sp[0], (long)c, 1, 0};
        return syscall(SYS_socketcall, 10, a);
    }
#endif
    }
    errno = ENOSYS;
    return -1;
}
static void wake(int k) { // The helper lets the call finish after the handler has run
    struct flock fl = {.l_type = F_UNLCK};
    int s;
    switch (k) {
    case READ:
    case READV: write(in[1], "x", 1); break;
    case WRITE:
        for (int i = 0; i < 2; i++) read(full[0], big, 4096);
        break;
    case FUTEX:
        *shared = 1;
        syscall(SYS_futex, shared, FUTEX_WAKE, 9, 0, 0, 0);
        break;
    case ACCEPT:
        s = socket(AF_UNIX, SOCK_STREAM, 0);
        connect(s, (void *)&addr, sizeof addr);
        close(s);
        break;
    case RECV:
    case RECVMSG:
    case RECVMMSG:
    case SCALL: write(sp[1], "x", 1); break;
    case SEND:
        for (int i = 0; i < 40; i++) recv(sf[0], big, sizeof big, MSG_DONTWAIT);
        break;
    case FLOCK: flock(lk, LOCK_UN); break;
    case SETLKW: fcntl(lk2, F_SETLK, &fl); break;
    case OPEN:
        s = open(fifo, O_WRONLY);
        close(s);
        break;
    }
}
static int kinds(void) {
    snprintf(fifo, sizeof fifo, "/tmp/u%d.f", getpid());
    snprintf(lock, sizeof lock, "/tmp/u%d.l", getpid());
    snprintf(addr.sun_path + 1, 90, "u%d", getpid());
    pipe(in);
    pipe2(full, O_NONBLOCK);
    while (write(full[1], big, 4096) > 0);
    fcntl(full[1], F_SETFL, 0);
    socketpair(AF_UNIX, SOCK_STREAM, 0, sp);
    socketpair(AF_UNIX, SOCK_STREAM, 0, sf);
    while (send(sf[1], big, 4096, MSG_DONTWAIT) > 0);
    lis = socket(AF_UNIX, SOCK_STREAM, 0);
    if (bind(lis, (void *)&addr, sizeof addr) || listen(lis, 9)) BAD("kinds: %m");
    ep = epoll_create1(0);
    mkfifo(fifo, 0600);
    mq = msgget(IPC_PRIVATE, 0600);
    mf = msgget(IPC_PRIVATE, 0600);
    struct {
        long t;
        char m[64];
    } m = {1};
    while (!msgsnd(mf, &m, 64, IPC_NOWAIT));
    sem = semget(IPC_PRIVATE, 1, 0600);
    on(SIGALRM, tick, 0);
    int bad = 0;
    for (int again = 0; again < 2; again++)
        for (int k = 0; k < KINDS && !bad; k++) {
            on(SIGALRM, tick, again ? SA_RESTART : 0);
            int begins = again && kind[k].again;
            for (int i = 0; i < 25 && !bad; i++) {
                int go[2], ready[2];
                pipe(go);
                pipe(ready);
                *shared = 0;
                char c;
                pid_t p = 0;
                int waits = k == WAIT4 || k == WAITID, locks = k == FLOCK || k == SETLKW;
                if (begins || waits || locks) {
                    p = fork();
                    if (!p) {
                        on(SIGALRM, SIG_DFL, 0);
                        if (locks) {
                            lk = open(lock, O_RDWR | O_CREAT, 0600);
                            lk2 = lk;
                            struct flock fl = {.l_type = F_WRLCK};
                            k == FLOCK ? flock(lk, LOCK_EX) : fcntl(lk2, F_SETLKW, &fl);
                        }
                        int before = shared[1];
                        write(ready[1], "r", 1);
                        close(go[1]);
                        if (begins) {
                            read(go[0], &c, 1);
                            for (int n = 0; n < 2000 && shared[1] == before; n++) usleep(500);
                            usleep(1500);
                            wake(k);
                            if (locks) usleep(3000);
                            _exit(0);
                        }
                        read(go[0], &c, 1);
                        _exit(0);
                    }
                    read(ready[0], &c, 1);
                }
                if (locks) {
                    lk = open(lock, O_RDWR | O_CREAT, 0600);
                    lk2 = lk;
                }
                if (waits) *shared = p;
                int was = ticks;
                if (p && begins) write(go[1], "g", 1);
                every(300 + i * 7);
                long r = call(k);
                int e = errno;
                every(0);
                if (r < 0 && e == ENOSYS) i = 99;
                else if (begins ? r < 0 : r != -1 || e != EINTR) {
                    printf("kinds: %s, SA_RESTART %d, time %d: answer %ld, error %d (%s)\n", kind[k].name, again, i, r,
                        r < 0 ? e : 0, r < 0 ? strerror(e) : "-");
                    bad = 1;
                } else if (ticks == was) {
                    printf("kinds: %s: the handler was not called\n", kind[k].name);
                    bad = 1;
                }
                close(go[0]);
                close(go[1]);
                close(ready[0]);
                close(ready[1]);
                if (locks) close(lk);
                if (p) {
                    if (!waits || !begins)
                        while (waitpid(p, 0, 0) < 0 && errno == EINTR);
                }
                if (k == WRITE && begins) {
                    fcntl(full[1], F_SETFL, O_NONBLOCK);
                    while (write(full[1], big, 4096) > 0);
                    fcntl(full[1], F_SETFL, 0);
                }
                if (k == SEND && begins)
                    while (send(sf[1], big, 4096, MSG_DONTWAIT) > 0);
            }
        }
    unlink(fifo);
    unlink(lock);
    msgctl(mq, IPC_RMID, 0);
    msgctl(mf, IPC_RMID, 0);
    semctl(sem, 0, IPC_RMID);
    return bad;
}
// A call that the kernel has already done is not made again: each byte arrives once, although signals hit both sides
static int pipes(void) {
    int p[2], n = 3000000;
    pipe(p);
    unsigned seed = 7;
    static unsigned char b[70000];
    pid_t c = fork();
    if (!c) {
        on(SIGALRM, tick, SA_RESTART);
        every(170);
        for (int at = 0; at < n;) {
            int k = rand_r(&seed) % 3 ? rand_r(&seed) % 300 + 1 : rand_r(&seed) % 60000 + 1;
            if (k > n - at) k = n - at;
            for (int i = 0; i < k; i++) b[i] = (at + i) * 2654435761u >> 24;
            for (int d = 0; d < k;) {
                int w = write(p[1], b + d, k - d);
                if (w < 0) {
                    if (errno == EINTR) continue;
                    _exit(1);
                }
                d += w;
            }
            at += k;
        }
        _exit(ticks ? 0 : 2);
    }
    close(p[1]);
    on(SIGALRM, tick, 0);
    every(130);
    int at = 0;
    for (;;) {
        int r = read(p[0], b, rand_r(&seed) % 9000 + 1);
        if (r < 0 && errno == EINTR) continue;
        if (r <= 0) break;
        for (int i = 0; i < r; i++, at++)
            if (b[i] != (unsigned char)(at * 2654435761u >> 24)) BAD("pipes: a wrong byte at %d", at);
    }
    every(0);
    int s;
    while (waitpid(c, &s, 0) < 0 && errno == EINTR);
    if (at != n || s) BAD("pipes: %d of %d came, the writer %x", at, n, s);
    if (!ticks) BAD("pipes: there were no signals");
    return 0;
}
// A signal right before falling asleep: the handler writes to the pipe that the call waits for,
// so there is no reason to sleep until the timeout. node, bash and tmux wake themselves this way
static int self[2];
static void poke(int s) {
    ticks++;
    *shared = 1;
    write(self[1], "x", 1);
}
static int wakes(void) {
    pipe2(self, O_NONBLOCK);
    int late[2];
    pipe(late);
    on(SIGALRM, poke, 0);
    struct timespec limit = {2, 0};
    char c[16];
    int slept = 0, early = 0;
    for (int i = 0; i < 30000; i++) {
        *shared = 0;
        int was = ticks, r;
        struct itimerval t = {{0, 0}, {0, i * 7 % 61 + 1}};
        struct pollfd p = {self[0], POLLIN};
        struct timespec a;
        clock_gettime(CLOCK_MONOTONIC, &a);
        if (i & 2) aim(i);
        else setitimer(ITIMER_REAL, &t, 0);
        if (i & 1) r = poll(&p, 1, 2000);
        else r = syscall(SYS_futex, shared, FUTEX_WAIT, 0, &limit, 0, 0) && errno == ETIMEDOUT ? 0 : 1;
        if (!r || since(&a) > 1500)
            BAD("wakes: %s, time %d: slept through the signal, the handler was called %d times", i & 1 ? "poll" : "futex", i, ticks - was);
        if (ticks == was) BAD("wakes: %s, time %d: woke up without a signal: %d", i & 1 ? "poll" : "futex", i, r);
        r < 0 ? slept++ : early++;
        while (read(self[0], c, sizeof c) > 0);
    }
    if (slept < 100 || early < 100) BAD("wakes: the call was interrupted %d times, the signal came earlier %d", slept, early);
    return 0;
}
// The parts of a sleep add up to no less than the whole, and not to much more
static int naps(void) {
    on(SIGALRM, tick, SA_RESTART);
    struct timespec a, t = {0, 200000000};
    clock_gettime(CLOCK_MONOTONIC, &a);
    every(400);
    int cut = 0;
    while (nanosleep(&t, &t)) {
        if (errno != EINTR) BAD("naps: %m");
        cut++;
    }
    every(0);
    double ms = since(&a);
    if (cut < 20) BAD("naps: interrupted %d times", cut);
    if (ms < 200 || ms > 420) BAD("naps: %.0f ms instead of 200, parts %d", ms, cut);
    return 0;
}
// Signals to a process while its threads are born and die: each comes once
#define N 6000
static unsigned char seen[N];
static void keep(int s, siginfo_t *i, void *p) {
    __atomic_fetch_add(seen + i->si_value.sival_int, 1, __ATOMIC_RELAXED);
    __atomic_fetch_add(&got, 1, __ATOMIC_RELAXED);
    stray();
}
static void *nothing(void *p) { return p; }
static pid_t sender(int rt) {
    pid_t me = getpid(), c = fork();
    if (!c) {
        for (int i = 0; i < N; i++) {
            while (sigqueue(me, rt, (union sigval){.sival_int = i})) {
                if (errno != EAGAIN) _exit(1);
                usleep(50);
            }
            if (i % 8 == 0) usleep(60);
        }
        _exit(0);
    }
    return c;
}
static int all(const char *who, pid_t c) {
    int s;
    while (waitpid(c, &s, 0) < 0 && errno == EINTR);
    if (s) BAD("%s: the sender %x", who, s);
    for (int i = 0; i < 2000 && got < N; i++) usleep(1000);
    if (got != N) BAD("%s: %d of %d came", who, got, N);
    for (int i = 0; i < N; i++)
        if (seen[i] != 1) BAD("%s: signal %d came %d times", who, i, seen[i]);
    return 0;
}
static int busy(pid_t c) {
    siginfo_t i = {0};
    return !waitid(P_PID, c, &i, WEXITED | WNOHANG | WNOWAIT) && !i.si_pid;
}
static int births(void) {
    int rt = SIGRTMIN + 5;
    struct sigaction a = {.sa_sigaction = keep, .sa_flags = SA_SIGINFO | SA_RESTART};
    sigemptyset(&a.sa_mask);
    sigaction(rt, &a, 0);
    pid_t c = sender(rt);
    int made = 0;
    while (busy(c) || made < 200) {
        pthread_t t[4];
        for (int i = 0; i < 4; i++)
            if (pthread_create(t + i, 0, nothing, 0)) BAD("births: thread %d", made);
        for (int i = 0; i < 4; i++) pthread_join(t[i], 0);
        made += 4;
        if (made > 100000) break;
    }
    return all("births", c);
}
// A child gets no signals of others, and the parent loses none Straight to the kernel:
// fork in libc itself blocks signals for that time, and there would be nothing to catch
static pid_t split(void) { return syscall(SYS_clone, SIGCHLD, 0, 0, 0, 0); }
static int forks(void) {
    int rt = SIGRTMIN + 6, s, made = 0;
    struct sigaction a = {.sa_sigaction = keep, .sa_flags = SA_SIGINFO | SA_RESTART};
    sigemptyset(&a.sa_mask);
    sigaction(rt, &a, 0);
    pid_t c = sender(rt);
    boss = getpid();
    while (made < 60 || got < N * 9 / 10) {
        pid_t p = made % 4 ? split() : fork();
        if (!p) {
            for (volatile int i = 0; i < 20000; i++);
            getppid();
            _exit(0);
        }
        if (p < 0) BAD("forks: %m");
        while (waitpid(p, &s, 0) < 0 && errno == EINTR);
        if (s || shared[3]) BAD("forks: child %d got a signal of another (%x)", made, s);
        if (++made > 20000) break;
    }
    if (all("forks", c)) return 1;
    on(SIGALRM, tick, SA_RESTART);
    // A signal right before fork: there is one, and the parent gets it
    for (int i = 0; i < 3000; i++) {
        int was = ticks;
        aim(i);
        pid_t p = split();
        if (!p) {
            for (volatile int i = 0; i < 300; i++);
            getppid();
            _exit(0);
        }
        if (p < 0) BAD("forks: %m");
        while (waitpid(p, &s, 0) < 0 && errno == EINTR);
        for (int w = 0; ticks == was && w < 2000; w++) usleep(1000);
        if (s || shared[3] || ticks != was + 1)
            BAD("forks: a signal right before fork, time %d: to the parent %d, to children %d (%x)", i, ticks - was, shared[3], s);
    }
    return 0;
}
// Another program in place of this one: the mask and the pending signals pass on to it
static const char *me;
static int execs(void) {
    sigset_t s;
    sigemptyset(&s);
    sigaddset(&s, SIGUSR2);
    sigprocmask(SIG_BLOCK, &s, 0);
    raise(SIGUSR2);
    on(SIGALRM, tick, SA_RESTART);
    for (int i = 0; i < 30; i++) {
        pid_t c = fork();
        if (!c) {
            raise(SIGUSR2);
            execl(me, me, "after", (char *)0);
            _exit(9);
        }
        int st;
        waitpid(c, &st, 0);
        if (st) BAD("execs: the new program answered %x", st);
    }
    sigpending(&s);
    return sigismember(&s, SIGUSR2) ? 0 : (puts("execs: the pending one is gone"), 1);
}
static int after(void) {
    sigset_t p, m;
    sigpending(&p);
    sigprocmask(SIG_BLOCK, 0, &m);
    return !sigismember(&p, SIGUSR2) * 1 + !sigismember(&m, SIGUSR2) * 2 + sigismember(&m, SIGALRM) * 4;
}
int main(int c, char **v) {
    me = v[0];
    if (c > 1 && !strcmp(v[1], "after")) return after();
    setvbuf(stdout, 0, _IOLBF, 0);
    if (getenv("LOCKED")) mlockall(MCL_CURRENT | MCL_FUTURE);
    shared = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    int bad = 0;
#define T(f, sec)                                                                            \
    if (c < 2 || !strcmp(v[1], #f)) {                                                        \
        fflush(0);                                                                           \
        pid_t p = fork();                                                                    \
        if (!p) {                                                                            \
            setpgid(0, 0);                                                                   \
            int r = f();                                                                     \
            if (!r) printf("%s ok\n", #f);                                                   \
            exit(r);                                                                         \
        }                                                                                    \
        int s = 0, w = 0;                                                                    \
        for (int i = 0; i < sec * 100 && !(w = waitpid(p, &s, WNOHANG)); i++) usleep(10000); \
        if (!w) {                                                                            \
            kill(-p, SIGKILL);                                                               \
            waitpid(p, &s, 0);                                                               \
            printf("%s: hangs\n", #f);                                                       \
        } else if (WIFSIGNALED(s)) printf("%s: killed by signal %d\n", #f, WTERMSIG(s));        \
        bad += !!s;                                                                          \
    }
    T(kinds, 30) T(pipes, 20) T(wakes, 30) T(naps, 9) T(births, 30) T(forks, 40) T(execs, 20) return bad;
}
