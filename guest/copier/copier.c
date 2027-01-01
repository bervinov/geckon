// Copies a volume through stdin and stdout, see src/import.rs.
//
//   copier pack                 /from to stdout, at the end ok to stderr
//   copier unpack NEW PLACE     stdin into the folder NEW. When all of it is on the disk, writes staged and waits for
//                               the letter C, after which NEW takes the empty PLACE in a single action
//
// We need a program of our own because Docker's own archive (GET /containers/id/archive) silently
// skips files that it could not read, and loses holes, ACL, xattr and fractions of a second.
// No libc, so it works in a container made from any image. guest/modules/build.sh builds it.
//
// The stream: a letter, a name, the contents. D is a folder, then its files, U and the properties
// of the folder. F is a file: chunks of data, an empty chunk, the properties. L is a link: its
// target and properties. S is a device, a FIFO or a socket: its properties. H is another name of a
// file already sent: the path to it. Z is the end: counters and CRC-32C of everything before it.

#include <arm_acle.h>
#include <stddef.h>
#include <stdint.h>

typedef uint8_t u8;
typedef uint16_t u16;
typedef uint32_t u32;
typedef uint64_t u64;
typedef int64_t i64;

enum {
    FSETXATTR = 7, FGETXATTR = 10, FLISTXATTR = 13, MKNODAT = 33, MKDIRAT = 34, SYMLINKAT = 36, LINKAT = 37,
    RENAMEAT = 38, FTRUNCATE = 46, FCHMOD = 52, FCHMODAT = 53, FCHOWNAT = 54, FCHOWN = 55, OPENAT = 56,
    CLOSE = 57, GETDENTS = 61, LSEEK = 62, READ = 63, WRITE = 64, PREAD = 67, PWRITE = 68, READLINKAT = 78,
    UTIMENSAT = 88, EXIT = 94, MUNMAP = 215, MMAP = 222, PRLIMIT = 261, SYNCFS = 267, STATX = 291,
};
enum { O_WRONLY = 1, O_CREAT = 0100, O_EXCL = 0200, O_NONBLOCK = 04000, O_DIRECTORY = 040000, O_NOFOLLOW = 0100000 };
enum { AT_HERE = -100, AT_NOFOLLOW = 0x100, AT_EMPTY = 0x1000 };
enum { TYPE = 0170000, DIRECTORY = 0040000, REGULAR = 0100000, LINK = 0120000 };
enum { ENOENT = 2, ENXIO = 6, ENOTEMPTY = 39, ENODATA = 61, ENOTSUP = 95 };

static long sys(long n, long a, long b, long c, long d, long e, long f) {
    register long x8 __asm__("x8") = n;
    register long x0 __asm__("x0") = a;
    register long x1 __asm__("x1") = b;
    register long x2 __asm__("x2") = c;
    register long x3 __asm__("x3") = d;
    register long x4 __asm__("x4") = e;
    register long x5 __asm__("x5") = f;
    __asm__ volatile("svc 0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2), "r"(x3), "r"(x4), "r"(x5) : "memory", "cc");
    return x0;
}
#define CALL(n, a, b, c, d, e, f, ...) sys(n, (long)(a), (long)(b), (long)(c), (long)(d), (long)(e), (long)(f))
#define call(...) CALL(__VA_ARGS__, 0, 0, 0, 0, 0, 0, 0)

struct stamp { i64 seconds; u32 nanoseconds, reserved; };
struct statx {
    u32 mask, block; u64 attributes;
    u32 links, uid, gid; u16 mode, spare;
    u64 inode, size, blocks, known;
    struct stamp atime, btime, ctime, mtime;
    u32 rdev_major, rdev_minor, dev_major, dev_minor;
    u64 rest[14];
};
_Static_assert(sizeof(struct statx) == 256, "struct statx");
struct entry { u64 inode; i64 next; u16 size; u8 type; char name[]; };

// What is sent about every file besides its name and contents. xattr come after it.
struct properties { i64 atime, mtime; u64 size; u32 atime_ns, mtime_ns, mode, uid, gid, device; };
struct piece { u64 at; u32 size; } __attribute__((packed));

static u8 buffer[1 << 20] __attribute__((aligned(8)));
static u32 begin, end;     // the part of buffer not read yet, and for pack the part not sent yet
static char path[1 << 20]; // the path to the current file from the root of the volume
static u32 path_size;
static u64 files, bytes;   // how much has been sent, compared at the end together with sum
static u32 sum, summed;    // the checksum of the stream and the place in buffer up to which it has been computed

void *memcpy(void *to, const void *from, size_t size) {
    for (size_t i = 0; i < size; i++) ((u8 *)to)[i] = ((const u8 *)from)[i];
    return to;
}
void *memset(void *to, int value, size_t size) {
    for (size_t i = 0; i < size; i++) ((u8 *)to)[i] = value;
    return to;
}
static u32 length(const char *text) {
    u32 size = 0;
    while (text[size]) size++;
    return size;
}
static int starts(const char *text, const char *with) {
    while (*with) if (*text++ != *with++) return 0;
    return 1;
}
static u64 least(u64 a, u64 b) { return a < b ? a : b; }

static void say(int fd, const char *text) { call(WRITE, fd, text, length(text)); }
static void say_number(int fd, u64 value) {
    char text[24], *at = text + sizeof text;
    *--at = 0;
    do *--at = '0' + value % 10; while (value /= 10);
    say(fd, at);
}

static void add_to_sum(u32 until) {
    u32 at = summed;
    for (; at + 8 <= until; at += 8) {
        u64 word;
        __builtin_memcpy(&word, buffer + at, 8);
        sum = __crc32cd(sum, word);
    }
    for (; at < until; at++) sum = __crc32cb(sum, buffer[at]);
    summed = until;
}

// The Linux error code, the action and the file: src/import.rs turns them into a clear message.
static _Noreturn void fail(long error, const char *action) {
    say_number(2, error < 0 ? -error : error);
    say(2, " ");
    say(2, action);
    say(2, " ");
    say(2, path_size ? path + 1 : ".");
    say(2, "\n");
    for (;;) call(EXIT, 1);
}
static long must(long result, const char *action) {
    if (result < 0) fail(result, action);
    return result;
}

// Adds a name to path, returns the previous length.
static u32 enter(const char *name) {
    u32 before = path_size, size = length(name);
    if (before + size + 2 > sizeof path) fail(36, "path");
    path[path_size] = '/';
    memcpy(path + path_size + 1, name, size + 1);
    path_size += size + 1;
    return before;
}
static void leave(u32 before) {
    path_size = before;
    path[before] = 0;
}

// ---- pack ----

static void flush(void) {
    add_to_sum(end);
    while (begin < end) begin += must(call(WRITE, 1, buffer + begin, end - begin), "stdout");
    begin = end = summed = 0;
}
static void put(const void *data, u32 size) {
    while (size) {
        if (end == sizeof buffer) flush();
        u32 part = least(size, sizeof buffer - end);
        memcpy(buffer + end, data, part);
        end += part, size -= part, data = (const u8 *)data + part;
    }
}
static void put_text(const char *text) {
    u16 size = length(text);
    put(&size, sizeof size);
    put(text, size);
}
static void put_kind(char kind, const char *name) {
    put(&kind, 1);
    put_text(name);
}

// fd < 0: we do not carry over xattr of links, devices and sockets.
static void put_properties(const struct statx *file, int fd) {
    static char keys[1 << 16], value[1 << 16];
    u32 major = file->rdev_major, minor = file->rdev_minor;
    struct properties about = {
        file->atime.seconds, file->mtime.seconds, file->size, file->atime.nanoseconds, file->mtime.nanoseconds,
        file->mode, file->uid, file->gid, (minor & 0xff) | major << 8 | (minor & ~0xffu) << 12,
    };
    put(&about, sizeof about);
    long all = fd < 0 ? 0 : call(FLISTXATTR, fd, keys, sizeof keys);
    if (all < 0 && all != -ENOTSUP) fail(all, "listxattr");
    for (char *key = keys; key < keys + all; key += length(key) + 1) {
        // The rest belongs to the system where the volume lies: SELinux, internal marks of btrfs and overlay.
        if (!starts(key, "user.") && !starts(key, "system.posix_acl_") && !starts(key, "security.capability")) continue;
        long got = call(FGETXATTR, fd, key, value, sizeof value);
        if (got == -ENODATA) continue; // deleted just now
        u32 count = must(got, "getxattr");
        put_text(key);
        put(&count, sizeof count);
        put(value, count);
    }
    put_text("");
}

// Skips holes.
static void put_contents(int fd, const struct statx *file) {
    struct piece piece;
    u64 at = 0, size = file->size, solid = file->blocks * 512 < size ? 0 : size; // there are no holes before solid
    while (at < size) {
        if (at >= solid) {
            long data = call(LSEEK, fd, at, 3 /* SEEK_DATA */);
            if (data == -ENXIO || (data >= 0 && (u64)data >= size)) break; // the rest is one hole
            at = must(data, "seek");
            solid = least(size, must(call(LSEEK, fd, at, 4 /* SEEK_HOLE */), "seek"));
            if (solid <= at) fail(0, "changed");
        }
        // We read straight into the sending buffer and leave room for the chunk header before the data.
        if (sizeof buffer - end < sizeof piece + least(solid - at, 1 << 16)) flush();
        u32 room = sizeof buffer - end - sizeof piece;
        long got = must(call(PREAD, fd, buffer + end + sizeof piece, least(solid - at, room), at), "read");
        if (!got) fail(0, "changed"); // the file has become shorter
        piece.at = at, piece.size = got;
        put(&piece, sizeof piece);
        end += got, at += got, bytes += got;
    }
    piece.at = piece.size = 0;
    put(&piece, sizeof piece);
}

// Files with several names: inode number and the first path.
static struct link { u64 inode, name; } *links;
static char *names;
static u64 links_room, links_count, names_room, names_size;

static void *pages(u64 size) {
    return (void *)must(call(MMAP, 0, size, 3 /* read, write */, 0x22 /* our own memory */, -1, 0), "memory");
}
static struct link *find_link(u64 inode) {
    u64 at = inode * 0x9e3779b97f4a7c15u >> 20;
    while (links[at %= links_room].inode && links[at].inode != inode) at++;
    return links + at;
}
// The path under which this file has already been sent, or 0.
static const char *seen(u64 inode) {
    if (links_count * 2 >= links_room) {
        struct link *old = links;
        u64 room = links_room;
        links_room = room ? room * 4 : 1024;
        links = pages(links_room * sizeof *links);
        for (u64 i = 0; i < room; i++) if (old[i].inode) *find_link(old[i].inode) = old[i];
        if (room) call(MUNMAP, old, room * sizeof *old);
    }
    struct link *link = find_link(inode);
    if (link->inode) return names + link->name;
    if (path_size > 4095) return 0; // linkat does not accept such a path, so the file is sent as a separate copy
    if (names_size + path_size > names_room) {
        char *old = names;
        u64 room = names_room;
        names_room = room ? room * 4 : 1 << 20;
        names = pages(names_room);
        memcpy(names, old, names_size);
        if (room) call(MUNMAP, old, room);
    }
    *link = (struct link){ inode, names_size };
    memcpy(names + names_size, path + 1, path_size); // without the first slash but with a zero at the end
    names_size += path_size;
    links_count++;
    return 0;
}

static void put_children(int folder);

static void put_file(int folder, const char *name) {
    struct statx file;
    must(call(STATX, folder, name, AT_NOFOLLOW, 0x7ff, &file), "stat");
    u32 type = file.mode & TYPE;
    const char *twin = type != DIRECTORY && file.links > 1 ? seen(file.inode) : 0;
    if (twin) {
        files++;
        put_kind('H', name);
        put_text(twin);
    } else if (type == DIRECTORY || type == REGULAR) {
        long fd = must(call(OPENAT, folder, name, O_NOFOLLOW | O_NONBLOCK | (type == DIRECTORY ? O_DIRECTORY : 0)), "open");
        files++;
        put_kind(type == DIRECTORY ? 'D' : 'F', name);
        if (type == DIRECTORY) {
            put_children(fd);
            put("U", 1);
        }
        if (type == REGULAR) put_contents(fd, &file);
        put_properties(&file, fd);
        call(CLOSE, fd);
    } else {
        char target[4097];
        long size = type == LINK ? call(READLINKAT, folder, name, target, sizeof target - 1) : 0;
        target[must(size, "readlink")] = 0;
        files++;
        put_kind(type == LINK ? 'L' : 'S', name);
        if (type == LINK) put_text(target);
        put_properties(&file, -1);
    }
}

static void put_children(int folder) {
    u8 list[8192] __attribute__((aligned(8)));
    for (long size; (size = must(call(GETDENTS, folder, list, sizeof list), "readdir"));) {
        for (long at = 0; at < size;) {
            struct entry *entry = (struct entry *)(list + at);
            at += entry->size;
            const char *name = entry->name;
            if (name[0] == '.' && (!name[1] || (name[1] == '.' && !name[2]))) continue;
            u32 before = enter(name);
            put_file(folder, name);
            leave(before);
        }
    }
}

static void pack(void) {
    int root = must(call(OPENAT, AT_HERE, "/from", O_DIRECTORY), "open");
    struct statx file;
    must(call(STATX, root, "", AT_EMPTY, 0x7ff, &file), "stat");
    put_children(root);
    put("U", 1);
    put_properties(&file, root);
    put("Z", 1);
    put(&files, sizeof files);
    put(&bytes, sizeof bytes);
    add_to_sum(end);
    u32 total = sum;
    put(&total, sizeof total);
    flush();
    say(2, "ok\n"); // without this word the end of the stream means that reading was interrupted
}

// ---- unpack ----

static u64 lost; // how many xattr the disk refused

static void refill(void) {
    add_to_sum(end);
    end = must(call(READ, 0, buffer, sizeof buffer), "stdin");
    begin = summed = 0;
    if (!end) fail(0, "eof");
}
static void take(void *data, u32 size) {
    while (size) {
        if (begin == end) refill();
        u32 part = least(size, end - begin);
        memcpy(data, buffer + begin, part);
        begin += part, size -= part, data = (u8 *)data + part;
    }
}
static void take_text(char *text, u32 room) {
    u16 size;
    take(&size, sizeof size);
    if (size >= room) fail(0, "format");
    take(text, size);
    text[size] = 0;
}

// Properties of an open file (fd) or of the file `name` in the folder `folder`.
// The order matters: a change of owner removes setuid and security.capability, and a write changes the time.
static void take_properties(int fd, int folder, const char *name, const struct properties *known) {
    static char key[256], value[1 << 16];
    struct properties about;
    if (known) about = *known;
    else take(&about, sizeof about);
    i64 times[4] = { about.atime, about.atime_ns, about.mtime, about.mtime_ns };
    if (fd >= 0) {
        if ((about.mode & TYPE) == REGULAR) must(call(FTRUNCATE, fd, about.size), "write");
        must(call(FCHOWN, fd, about.uid, about.gid), "chown");
        must(call(FCHMOD, fd, about.mode & 07777), "chmod");
    } else {
        must(call(FCHOWNAT, folder, name, about.uid, about.gid, AT_NOFOLLOW), "chown");
        if ((about.mode & TYPE) != LINK) must(call(FCHMODAT, folder, name, about.mode & 07777), "chmod");
    }
    while (take_text(key, sizeof key), key[0]) {
        u32 size;
        take(&size, sizeof size);
        if (size > sizeof value) fail(0, "format");
        take(value, size);
        if (call(FSETXATTR, fd, key, value, size, 0) < 0) lost++;
    }
    must(call(UTIMENSAT, fd >= 0 ? fd : folder, fd >= 0 ? 0 : name, times, fd >= 0 ? 0 : AT_NOFOLLOW), "utimens");
}

static void take_contents(int fd) {
    struct piece piece;
    while (take(&piece, sizeof piece), piece.size) {
        bytes += piece.size;
        while (piece.size) {
            if (begin == end) refill();
            long part = least(piece.size, end - begin);
            part = must(call(PWRITE, fd, buffer + begin, part, piece.at), "write");
            begin += part, piece.at += part, piece.size -= part;
        }
    }
}

// Files of an open folder, up to the entry U.
static void take_children(int root, int folder) {
    char name[256], kind;
    static char target[4097];
    while (take(&kind, 1), kind != 'U') {
        take_text(name, sizeof name);
        u32 before = enter(name);
        int fd = -1;
        files++;
        if (kind == 'D') {
            must(call(MKDIRAT, folder, name, 0700), "mkdir");
            fd = must(call(OPENAT, folder, name, O_DIRECTORY | O_NOFOLLOW), "open");
            take_children(root, fd);
            take_properties(fd, 0, 0, 0);
        } else if (kind == 'F') {
            fd = must(call(OPENAT, folder, name, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW, 0600), "create");
            take_contents(fd);
            take_properties(fd, 0, 0, 0);
        } else if (kind == 'L') {
            take_text(target, sizeof target);
            must(call(SYMLINKAT, target, folder, name), "symlink");
            take_properties(-1, folder, name, 0);
        } else if (kind == 'H') {
            take_text(target, sizeof target);
            must(call(LINKAT, root, target, folder, name, 0), "link");
        } else if (kind == 'S') {
            struct properties about;
            take(&about, sizeof about);
            must(call(MKNODAT, folder, name, (about.mode & TYPE) | 0600, about.device), "mknod");
            take_properties(-1, folder, name, &about);
        } else {
            fail(0, "format");
        }
        if (fd >= 0) call(CLOSE, fd);
        leave(before);
    }
}

// It is better to notice before copying that the place is taken. rename has the last word anyway.
static void check_place(const char *place) {
    u8 list[1024] __attribute__((aligned(8)));
    long folder = call(OPENAT, AT_HERE, place, O_DIRECTORY);
    if (folder == -ENOENT) return;
    long size = must(call(GETDENTS, must(folder, "open"), list, sizeof list), "readdir");
    if (size > 48) fail(ENOTEMPTY, "rename"); // the entries . and .. take 24 bytes each
    call(CLOSE, folder);
}

static void unpack(const char *new, const char *place) {
    check_place(place);
    int root = must(call(OPENAT, AT_HERE, new, O_DIRECTORY), "open");
    u64 sent[2];
    u32 total, received;
    char kind;
    take_children(root, root);
    take_properties(root, 0, 0, 0);
    take(&kind, 1);
    take(sent, sizeof sent);
    add_to_sum(begin);
    received = sum;
    take(&total, sizeof total);
    if (kind != 'Z' || sent[0] != files || sent[1] != bytes || total != received) fail(0, "format");
    must(call(SYNCFS, root), "sync");
    say(1, "staged\n");
    // The source could have changed meanwhile, src/import.rs decides. Without permission the copy is not needed.
    take(&kind, 1);
    if (kind != 'C') fail(0, "format");
    // A rename does not replace a folder that is not empty: other data in this volume stays intact in any case.
    must(call(RENAMEAT, AT_HERE, new, AT_HERE, place), "rename");
    must(call(MKDIRAT, AT_HERE, new, 0700), "mkdir"); // so that Docker removes the temporary volume as usual
    must(call(SYNCFS, root), "sync");
    say(1, "ok ");
    say_number(1, files);
    say(1, " ");
    say_number(1, lost);
    say(1, "\n");
}

_Noreturn void start(long *stack) {
    char **arguments = (char **)(stack + 1);
    // Deep trees: an open folder for every level, and recursion.
    for (int limit = 3 /* stack */; limit <= 7 /* open files */; limit += 4) {
        u64 value[2];
        if (call(PRLIMIT, 0, limit, 0, value)) continue;
        value[0] = value[1];
        call(PRLIMIT, 0, limit, value, 0);
    }
    if (stack[0] > 3) unpack(arguments[2], arguments[3]);
    else pack();
    for (;;) call(EXIT, 0);
}
__asm__(".globl _start\n_start: mov x0, sp\n b start\n");
