// Opens a unix socket and turns into another program, which gets the socket as number 3:
//
//   geckon-listen /run/docker.sock /bin/sh /etc/geckon-engine
//
// So the Docker socket belongs not to dockerd itself but to the script that looks after it, as systemd (docker.socket)
// holds it in an ordinary Linux. When dockerd crashes, the socket stays the same: containers that mounted it
// (Portainer, Traefik, testcontainers) do not lose Docker, and commands wait for its return. Neither busybox nor socat
// can do it. No libc, guest/modules/build.sh builds it.

enum { DUP3 = 24, UNLINKAT = 35, FCHMODAT = 53, WRITE = 64, EXIT = 93, SOCKET = 198, BIND = 200, LISTEN = 201, EXECVE = 221 };
enum { HERE = -100, AF_UNIX = 1, SOCK_STREAM = 1, FD = 3, QUEUE = 4096 };

static long call(long n, long a, long b, long c) {
    register long x8 __asm__("x8") = n;
    register long x0 __asm__("x0") = a;
    register long x1 __asm__("x1") = b;
    register long x2 __asm__("x2") = c;
    __asm__ volatile("svc 0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2) : "memory", "cc");
    return x0;
}

static void stop(const char *what) {
    long size = 0;
    while (what[size]) size++;
    call(WRITE, 2, (long)what, size);
    call(EXIT, 1, 0, 0);
}

// The kernel puts the number of arguments on the stack, then the arguments, a zero and the environment variables.
__asm__(".globl _start\n_start: mov x0, sp\n b start\n");
__attribute__((noreturn, used)) void start(long *stack) {
    long count = stack[0];
    char **arguments = (char **)(stack + 1), **environment = arguments + count + 1;
    static struct { unsigned short family; char path[108]; } address = { AF_UNIX, "" };
    if (count < 3) stop("geckon-listen SOCKET PROGRAM ARGUMENTS\n");
    long size = 0;
    while ((address.path[size] = arguments[1][size]))
        if (++size == sizeof address.path) stop("geckon-listen: the path of the socket is too long\n");

    call(UNLINKAT, HERE, (long)address.path, 0);
    long fd = call(SOCKET, AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0 || call(BIND, fd, (long)&address, sizeof address.family + size + 1) < 0 || call(LISTEN, fd, QUEUE, 0) < 0)
        stop("geckon-listen: could not open the socket\n");
    call(FCHMODAT, HERE, (long)address.path, 0660); // root and the group docker, as dockerd itself does
    if (fd != FD) call(DUP3, fd, FD, 0);
    call(EXECVE, (long)arguments[2], (long)(arguments + 2), (long)environment);
    stop("geckon-listen: could not start the program\n");
    __builtin_unreachable();
}
