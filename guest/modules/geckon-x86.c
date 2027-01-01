// SPDX-License-Identifier: Apache-2.0
/*
 * Makes ready code for programs for Intel, so that thousands of short commands of a build do not translate the same libc
 * over and over. The translator (FEX) tells the kernel which places of a program it had to translate (see geckon_x86.c).
 * This service translates them once more, from the file itself, and from then on every process of every container uses
 * the result, as if it were a library.
 *
 * geckon-x86 FEX FOLDER
 *
 * A file of ready code is named after the code that it was made of: the same libc in ten images is translated once. The
 * name is a SHA-256 which we count ourselves. A program can be broken on purpose, so nothing here depends on it, and the
 * translator that reads it runs alone: no rights, no files, no network, nothing of the kernel but what it needs. The worst
 * that a program can do is to spoil ready code for itself, and to ask for more places of a common library than anybody needs.
 */
#define _GNU_SOURCE
#include <arm_neon.h>
#include <dirent.h>
#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <linux/audit.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#include "geckon_x86.h"

#define LESSON_MOST (1 << 12) /* places in one lesson, as in the kernel */
#define PLACES_MOST (1 << 16) /* so many of one program can wait for the translator */
#define TEXT_MOST (512u << 20)
#define FOLDER_MOST (1ull << 30)
#define MEMORY_MOST (32u << 20) /* for all that we know about programs */
#define CODE_LEAST 4096
#define ALONE 861 /* a user and a group that nobody else has */
#define NO_USE 1 /* the translator will never make it. Any other failure, like a full disk, may pass */

typedef char name_t[sizeof(((struct x86_lesson *)0)->ready)];

/* Code of one program. The same contents can be in several files. */
struct code {
	struct code *next;
	name_t name;
	struct text {
		uint64_t base, offset, start, size;
		uint32_t fixed, wide; /* works only at one address, for 64 bits */
	} text;
	struct x86_contents *files;
	size_t file_count;
	uint32_t *places; /* to translate, in the order of use */
	size_t count;
	uint32_t *told; /* what the translator has already heard about, sorted. Some blocks can't be made ready, no use to repeat them */
	size_t told_count;
	int program; /* one of the files */
	double due, latest, rest; /* when to translate, no later than when, and until when not to */
	int lessons, bad;
};

static struct code *codes; /* the latest are the first */
static size_t memory;
static int door, fex, folder;
static const char *folder_name;

static double now(void)
{
	struct timespec t;

	clock_gettime(CLOCK_MONOTONIC, &t);
	return t.tv_sec + t.tv_nsec / 1e9;
}

static void *more(void *old, size_t size)
{
	void *new = realloc(old, size);

	if (!new) {
		perror("geckon-x86");
		exit(1);
	}
	return new;
}

/* SHA-256 with instructions of the processor, every Apple chip has them */
struct sha {
	uint32x4_t abcd, efgh;
	uint64_t length;
};

__attribute__((target("+crypto"))) static void sha_blocks(struct sha *s, const uint8_t *data, size_t blocks)
{
	static const uint32_t k[64] = {
		0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
		0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
		0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
		0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
		0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
		0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
		0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
		0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
	};

	for (; blocks--; data += 64) {
		uint32x4_t w[4], abcd = s->abcd, efgh = s->efgh, old, sum;

		for (int i = 0; i < 4; i++)
			w[i] = vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(data + 16 * i)));
		for (int i = 0; i < 16; i++) {
			sum = vaddq_u32(w[i % 4], vld1q_u32(k + 4 * i));
			old = abcd;
			abcd = vsha256hq_u32(abcd, efgh, sum);
			efgh = vsha256h2q_u32(efgh, old, sum);
			w[i % 4] = vsha256su1q_u32(vsha256su0q_u32(w[i % 4], w[(i + 1) % 4]), w[(i + 2) % 4], w[(i + 3) % 4]);
		}
		s->abcd = vaddq_u32(s->abcd, abcd);
		s->efgh = vaddq_u32(s->efgh, efgh);
	}
}

static void sha_start(struct sha *s)
{
	static const uint32_t h[8] = {
		0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
	};

	*s = (struct sha) { vld1q_u32(h), vld1q_u32(h + 4), 0 };
}

/* Only whole blocks may come before the last part. */
static void sha_add(struct sha *s, const void *data, size_t size)
{
	s->length += size;
	sha_blocks(s, data, size / 64);
	if (size % 64) {
		uint8_t end[64] = { 0 };

		memcpy(end, (const uint8_t *)data + size / 64 * 64, size % 64);
		sha_blocks(s, end, 1);
	}
}

static void sha_end(struct sha *s, char *hex)
{
	uint8_t end[64] = { 0 };
	uint32_t h[8];

	/* Data never ends in the middle of a block without zeros here, so the length alone finishes it. */
	end[0] = 0x80;
	for (int i = 0; i < 8; i++)
		end[63 - i] = s->length * 8 >> 8 * i;
	sha_blocks(s, end, 1);
	vst1q_u32(h, s->abcd);
	vst1q_u32(h + 4, s->efgh);
	for (int i = 0; i < 8; i++)
		sprintf(hex + 8 * i, "%08x", h[i]);
}

/* Where the code is: the largest segment that can be run but not written, node has a small one before it. Trusts nothing. */
#define READ_TEXT(BITS)                                                                                                       \
	static int read_text##BITS(int file, struct text *t)                                                                  \
	{                                                                                                                     \
		Elf##BITS##_Ehdr h;                                                                                           \
		Elf##BITS##_Phdr p[64];                                                                                       \
		uint64_t first = -1, page = 4095;                                                                             \
		ssize_t size;                                                                                                 \
		int found = -1;                                                                                               \
                                                                                                                              \
		if (pread(file, &h, sizeof(h), 0) != sizeof(h) || (h.e_type != ET_EXEC && h.e_type != ET_DYN) ||              \
		    h.e_phentsize != sizeof(*p) || h.e_phnum > 64)                                                            \
			return -1;                                                                                            \
		size = h.e_phnum * sizeof(*p);                                                                                \
		if (pread(file, p, size, h.e_phoff) != size)                                                                  \
			return -1;                                                                                            \
		for (int i = 0; i < h.e_phnum; i++) {                                                                         \
			if (p[i].p_type != PT_LOAD)                                                                           \
				continue;                                                                                     \
			if ((p[i].p_vaddr & ~page) < first)                                                                   \
				first = p[i].p_vaddr & ~page;                                                                 \
			if ((p[i].p_flags & (PF_X | PF_W)) == PF_X && p[i].p_filesz &&                                        \
			    (found < 0 || p[i].p_filesz > p[found].p_filesz))                                                 \
				found = i;                                                                                    \
		}                                                                                                             \
		if (found < 0 || ((p[found].p_vaddr ^ p[found].p_offset) & page) || p[found].p_filesz > TEXT_MOST)            \
			return -1;                                                                                            \
		*t = (struct text) {                                                                                          \
			.base = h.e_type == ET_EXEC ? first : 0,                                                              \
			.offset = p[found].p_offset & ~page,                                                                  \
			.start = (p[found].p_vaddr & ~page) - first,                                                          \
			.size = (p[found].p_filesz + (p[found].p_offset & page) + page) & ~page,                              \
			.fixed = h.e_type == ET_EXEC,                                                                         \
			.wide = BITS == 64,                                                                                   \
		};                                                                                                            \
		return t->start + t->size > UINT32_MAX ? -1 : 0;                                                              \
	}
READ_TEXT(32)
READ_TEXT(64)

static int read_text(int file, struct text *t)
{
	unsigned char id[EI_NIDENT];

	if (pread(file, id, sizeof(id), 0) != sizeof(id) || memcmp(id, ELFMAG, SELFMAG))
		return -1;
	return id[EI_CLASS] == ELFCLASS64 ? read_text64(file, t) : read_text32(file, t);
}

/* The name is everything that ready code is made of: the place of the code and the code. The copy, if any, gets what was counted. */
static int name_code(int file, int copy, struct text *t, char *name)
{
	static uint8_t data[1 << 20];
	struct sha s;

	if (read_text(file, t))
		return -1;
	sha_start(&s);
	memset(data, 0, 64);
	memcpy(data, t, sizeof(*t));
	sha_add(&s, data, 64);
	for (uint64_t done = 0; done < t->size;) {
		size_t size = t->size - done < sizeof(data) ? t->size - done : sizeof(data);
		ssize_t got = pread(file, data, size, t->offset + done);

		if (got < 0)
			return -1;
		/* The last page goes on with zeros when the file ends. */
		if ((size_t)got < size)
			memset(data + got, 0, size - got);
		if (copy >= 0 && pwrite(copy, data, size, t->offset + done) != (ssize_t)size)
			return -1;
		sha_add(&s, data, size);
		done += size;
	}
	sha_end(&s, name);
	return 0;
}

static struct code *find_code(const char *name)
{
	struct code **at = &codes, *c;

	while ((c = *at) && strcmp(c->name, name))
		at = &c->next;
	if (c) {
		*at = c->next;
	} else {
		c = more(NULL, sizeof(*c));
		*c = (struct code) { .program = -1 };
		strcpy(c->name, name);
		memory += CODE_LEAST;
	}
	c->next = codes;
	codes = c;
	return c;
}

/* Forgets the oldest, but not those that wait for the translator. */
static void forget_old(void)
{
	struct code **at = &codes, *c;

	memory = 0;
	while ((c = *at)) {
		const size_t size = CODE_LEAST + (c->count + c->told_count) * sizeof(*c->places) + c->file_count * sizeof(*c->files);

		if (memory + size > MEMORY_MOST / 2 && c->program < 0) {
			*at = c->next;
			free(c->files);
			free(c->places);
			free(c->told);
			free(c);
		} else {
			memory += size;
			at = &c->next;
		}
	}
}

/* The name for these contents has already been worked out. That is a lot of reading for a big program. */
static struct code *known_code(const struct x86_contents *contents)
{
	for (struct code *c = codes; c; c = c->next)
		for (size_t i = 0; i < c->file_count; i++)
			if (!memcmp(&c->files[i], contents, sizeof(*contents)))
				return find_code(c->name);
	return NULL;
}

static void know(const struct x86_contents *contents, const char *name)
{
	struct x86_lesson l = { .contents = *contents };

	strcpy(l.ready, name);
	ioctl(door, X86_KNOW, &l);
}

static int same(int program, const struct x86_contents *contents)
{
	return !ioctl(door, X86_SAME, &(struct x86_lesson) { .program = program, .contents = *contents });
}

static int by_place(const void *a, const void *b)
{
	const uint32_t x = *(const uint32_t *)a, y = *(const uint32_t *)b;

	return (x > y) - (x < y);
}

/* What came with an image was made long ago. */
static int is_new(int program)
{
	struct stat s;

	return fstat(program, &s) || time(NULL) - s.st_mtime < 3600;
}

static void take(void)
{
	static uint32_t places[LESSON_MOST];
	struct x86_lesson l = { .places = (uintptr_t)places, .count = LESSON_MOST };
	struct text text;
	struct code *c;
	name_t name;
	size_t was;
	int ready;

	if (ioctl(door, X86_NEXT, &l))
		return;
	if (memory > MEMORY_MOST)
		forget_old();
	if (memory > MEMORY_MOST) /* too many wait already. Whoever needs this program will tell about it again */
		goto close;
	c = known_code(&l.contents);
	if (!c) {
		/* Before: nobody writes there any more. After: nobody has begun to. */
		if (!same(l.program, &l.contents) || name_code(l.program, -1, &text, name) || !same(l.program, &l.contents))
			goto close;
		c = find_code(name);
		c->text = text;
		c->files = more(c->files, (c->file_count + 1) * sizeof(*c->files));
		c->files[c->file_count++] = l.contents;
		memory += sizeof(*c->files);
	}
	ready = !faccessat(folder, c->name, F_OK, 0);
	if (ready)
		know(&l.contents, c->name);
	/* After a start of Linux the first one could not know about ready code, and tells about all that is there already. */
	if (ready && l.count && !c->told_count && !c->lessons++)
		goto close;
	was = c->count;
	c->places = more(c->places, (c->count + l.count + 1) * sizeof(*places));
	/* While a program rests, a container could fill all our memory with its places, and nobody else would be heard. */
	for (uint32_t i = 0; i < l.count && !c->bad && c->count < PLACES_MOST; i++)
		if (!c->told_count || !bsearch(places + i, c->told, c->told_count, sizeof(*places), by_place))
			c->places[c->count++] = places[i];
	memory += (c->count - was) * sizeof(*places);
	if (c->count == was && (!c->count || c->program >= 0))
		goto close;
	/* Builds make many small programs and start them once. The second lesson shows that somebody needs a new program. */
	if (++c->lessons == 1 && is_new(l.program))
		goto close;
	/* A long lesson comes from the middle of a big start, a short one from its end. Better once for all of it. */
	if (c->program < 0)
		c->latest = now() + 5;
	c->due = now() + (l.count < LESSON_MOST / 2 ? .2 : 2);
	if (c->due > c->latest)
		c->due = c->latest;
	if (c->program >= 0)
		close(c->program);
	c->program = l.program;
	return;
close:
	close(l.program);
}

/* When the folder is full, what nobody has read for longest goes. The driver notes the time of reading, see note_reading() there. */
static void make_room(void)
{
	for (;;) {
		DIR *d = fdopendir(openat(folder, ".", O_RDONLY | O_DIRECTORY | O_CLOEXEC));
		struct dirent *e;
		struct stat s;
		char oldest[256] = "";
		uint64_t total = 0;
		time_t when = 0;

		while (d && (e = readdir(d))) {
			if (strlen(e->d_name) < 64 || fstatat(folder, e->d_name, &s, AT_SYMLINK_NOFOLLOW))
				continue;
			total += s.st_blocks * 512ull;
			if (!*oldest || s.st_atime < when) {
				strcpy(oldest, e->d_name);
				when = s.st_atime;
			}
		}
		if (d)
			closedir(d);
		if (total <= FOLDER_MOST || !*oldest || unlinkat(folder, oldest, 0))
			return;
		/* If it is needed again, everything has to be told and translated anew. */
		for (struct code *c = codes; c; c = c->next)
			if (!strcmp(c->name, oldest))
				c->told_count = 0;
	}
}

/*
 * A world of its own is not all: some roads do not end at its borders (vsock leads to the Mac), and whoever has taken the
 * translator over would look for holes in rarely used parts of the kernel. The translator reads, writes and asks for
 * memory, the rest is refused. It writes the number of such a call to our log and goes on (see Translate.cpp in
 * guest/x86/fex.patch), and Linux writes it to dmesg.
 */
static int allow_little(void)
{
	static const unsigned short calls[] = {
		SYS_brk, SYS_mmap, SYS_munmap, SYS_mprotect, SYS_madvise, SYS_mremap,
		SYS_read, SYS_pread64, SYS_write, SYS_lseek, SYS_fstat, SYS_close, SYS_openat, SYS_faccessat, SYS_readlinkat,
		SYS_execveat, SYS_exit, SYS_exit_group, SYS_getpid, SYS_gettid, SYS_uname, SYS_getrandom, SYS_clock_gettime,
		SYS_prctl, SYS_prlimit64, SYS_sched_getaffinity, SYS_sched_yield, SYS_futex, SYS_set_tid_address,
		SYS_set_robust_list, SYS_rseq, SYS_rt_sigaction, SYS_rt_sigprocmask, SYS_rt_sigreturn, SYS_tgkill,
	};
	enum { COUNT = sizeof(calls) / sizeof(*calls) };
	struct sock_filter f[COUNT + 6] = {
		BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, arch)),
		BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, AUDIT_ARCH_AARCH64, 1, 0),
		BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_KILL_PROCESS),
		BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
		[COUNT + 4] = BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_TRAP),
		BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
	};

	for (int i = 0; i < COUNT; i++)
		f[4 + i] = (struct sock_filter)BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, calls[i], COUNT - i, 0);
	return syscall(SYS_seccomp, SECCOMP_SET_MODE_FILTER, SECCOMP_FILTER_FLAG_LOG, &(struct sock_fprog) { COUNT + 6, f });
}

static _Noreturn void run(const struct code *c, int program, int places, int old, int new)
{
	char numbers[6][24];
	char *words[] = { "FEX", "--geckon-translate", numbers[0], numbers[1], numbers[2], numbers[3], numbers[4], numbers[5], NULL };
	const uint64_t values[6] = { c->text.base, c->text.offset, c->text.start, c->text.size, c->text.fixed, c->text.wide };
	const struct { int what; rlim_t most; } limits[] = {
		{ RLIMIT_CPU, 300 }, { RLIMIT_FSIZE, 256 << 20 }, { RLIMIT_NOFILE, 16 }, { RLIMIT_CORE, 0 },
	};
	int from[] = { places, new, program, old };

	for (int i = 0; i < 6; i++)
		sprintf(numbers[i], "%#llx", (unsigned long long)values[i]);
	/* When memory runs out, better this than a program of the user: somebody will ask for the translation again */
	if (write(open("/proc/self/oom_score_adj", O_WRONLY | O_CLOEXEC), "1000", 4) < 0)
		perror("geckon-x86: oom_score_adj");
	/* 0 is places, 1 is the result, 2 is our log, 3 is the program, 4 is what we have made of it before */
	for (int i = 0; i < 4; i++)
		from[i] = from[i] < 0 ? -1 : fcntl(from[i], F_DUPFD_CLOEXEC, 16);
	for (int i = 0; i < 4; i++) {
		const int to[] = { 0, 1, 3, 4 };

		if (from[i] < 0 ? i < 3 || (close(4), 0) : dup2(from[i], to[i]) < 0)
			goto failed;
	}
	if (chroot("/run/geckon-x86") || chdir("/"))
		goto failed;
	for (size_t i = 0; i < sizeof(limits) / sizeof(*limits); i++)
		if (setrlimit(limits[i].what, &(struct rlimit) { limits[i].most, limits[i].most }))
			goto failed;
	if (setgroups(0, NULL) || setresgid(ALONE, ALONE, ALONE) || setresuid(ALONE, ALONE, ALONE) ||
	    prctl(PR_SET_PDEATHSIG, SIGKILL) || prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) || allow_little())
		goto failed;
	syscall(SYS_execveat, fex, "", words, (char *[]) { NULL }, AT_EMPTY_PATH);
failed:
	perror("geckon-x86: the translator");
	_exit(2);
}

/*
 * Returns 0 when the translator is content. It is the first process of a world of its own, and all of that world ends with it.
 * If a program manages to take it over, nothing stays behind to wait for the next one, which may work for another container.
 */
static int start(const struct code *c, int program, int places, int old, int new)
{
	const long alone = CLONE_NEWPID | CLONE_NEWNS | CLONE_NEWNET | CLONE_NEWIPC | CLONE_NEWUTS;
	int status = -1, alive;
	pid_t child = syscall(SYS_clone, alone | CLONE_PIDFD | SIGCHLD, NULL, &alive, NULL, NULL);

	if (!child)
		run(c, program, places, old, new);
	if (child < 0)
		return -1;
	/* The limit in run() is for work, this one is for sleep. */
	if (poll(&(struct pollfd) { alive, POLLIN, 0 }, 1, 600000) < 1)
		kill(child, SIGKILL);
	waitpid(child, &status, 0);
	close(alive);
	if (WIFSIGNALED(status) && WTERMSIG(status) == SIGSYS)
		puts("geckon-x86: the translator needs a call that is not allowed, see dmesg");
	return status;
}

/*
 * Ready code suits only the translator that made it and processors like ours. An empty program is enough to see what the
 * translator makes now. If that has changed, everything starts anew.
 */
static int check_folder(void)
{
	static const char *const names[] = { "32", "64" };
	int empty = open("/dev/null", O_RDONLY | O_CLOEXEC), changed = 0;
	char now[2][4096], before[4096];
	ssize_t size[2];
	struct dirent *e;
	DIR *d;

	for (int wide = 0; wide < 2; wide++) {
		int new = memfd_create("new", MFD_CLOEXEC), old = openat(folder, names[wide], O_RDONLY | O_CLOEXEC);

		if (start(&(struct code) { .text.wide = wide }, empty, empty, -1, new)) {
			errno = ENOEXEC;
			return -1;
		}
		size[wide] = pread(new, now[wide], sizeof(now[wide]), 0);
		changed |= read(old, before, sizeof(before)) != size[wide] || memcmp(before, now[wide], size[wide]);
		close(new);
		close(old);
	}
	close(empty);
	if (!changed)
		return 0;
	d = fdopendir(openat(folder, ".", O_RDONLY | O_DIRECTORY | O_CLOEXEC));
	while (d && (e = readdir(d)))
		unlinkat(folder, e->d_name, 0);
	if (d)
		closedir(d);
	for (int wide = 0; wide < 2; wide++) {
		int file = openat(folder, names[wide], O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);

		if (write(file, now[wide], size[wide]) != size[wide])
			return -1;
		close(file);
	}
	return 0;
}

/*
 * The translator gets a copy of the program, and the name is worked out again from what went into the copy. Whoever can write
 * into the program could otherwise show us the libc of all the others first and something else a moment later.
 */
static int translate(struct code *c)
{
	char part[sizeof(c->name) + 4];
	int places = memfd_create("places", MFD_CLOEXEC), old = openat(folder, c->name, O_RDONLY | O_CLOEXEC), status = -1;
	int copy = openat(folder, ".", O_RDWR | O_TMPFILE | O_CLOEXEC, 0600), new;
	size_t size = c->count * sizeof(*c->places);
	struct text text;
	name_t name;

	sprintf(part, "%s.new", c->name);
	unlinkat(folder, part, 0);
	new = openat(folder, part, O_RDWR | O_CREAT | O_EXCL | O_CLOEXEC, 0644);
	if (copy >= 0 && new >= 0 && places >= 0 && write(places, c->places, size) == (ssize_t)size && !lseek(places, 0, SEEK_SET) &&
	    !name_code(c->program, copy, &text, name) && !strcmp(name, c->name))
		status = start(c, copy, places, old, new);
	/* A sudden end of Linux must not leave half of it */
	if (!status && (fdatasync(new) || renameat(folder, part, folder, c->name)))
		status = -1;
	if (status)
		unlinkat(folder, part, 0);
	close(new);
	close(copy);
	close(old);
	close(places);
	return status;
}

static void work(struct code *c)
{
	const double start = now();
	const int status = translate(c);

	close(c->program);
	c->program = -1;
	if (!status) {
		for (size_t i = 0; i < c->file_count; i++)
			know(&c->files[i], c->name);
		c->told = more(c->told, (c->told_count + c->count) * sizeof(*c->told));
		memcpy(c->told + c->told_count, c->places, c->count * sizeof(*c->told));
		c->told_count += c->count;
		qsort(c->told, c->told_count, sizeof(*c->told), by_place);
		make_room();
	} else {
		printf("geckon-x86: could not translate %s, %zu places: %#x\n", c->name, c->count, status);
		c->bad = WIFEXITED(status) && WEXITSTATUS(status) == NO_USE;
	}
	/*
	 * If the program was changed under our hands or memory ran out, the places wait for the next lesson. But if one of them
	 * has made the translator crash, it would do so every time, and the others would never be translated.
	 */
	if (!status || c->bad || (WIFSIGNALED(status) && WTERMSIG(status) != SIGKILL)) {
		free(c->places);
		c->places = NULL;
		c->count = 0;
	}
	/* A big program tells about new places again and again. All this work on it takes a tenth of one processor at most. */
	c->rest = now() + 10 * (now() - start);
}

int main(int argc, char **argv)
{
	setvbuf(stdout, NULL, _IOLBF, 0);
	umask(022); /* the kernel opens ready code with the rights of whoever needs it */
	if (argc != 3)
		return 2;
	folder_name = argv[2];
	door = open("/proc/geckon-x86", O_RDONLY | O_CLOEXEC);
	fex = fcntl(open(argv[1], O_RDONLY | O_CLOEXEC), F_DUPFD_CLOEXEC, 16); /* run() needs smaller numbers for itself */
	folder = open(folder_name, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
	if (door < 0 || fex < 0 || folder < 0 || fchmod(folder, 0755) || (mkdir("/run/geckon-x86", 0555) && errno != EEXIST) ||
	    check_folder()) {
		perror("geckon-x86");
		return 1;
	}
	setpriority(PRIO_PROCESS, 0, 5);
	for (;;) {
		struct code *c, *first = NULL;
		double when = 0, wait;

		for (c = codes; c; c = c->next) {
			double due = c->due > c->rest ? c->due : c->rest;

			if (c->program >= 0 && (!first || due < when)) {
				first = c;
				when = due;
			}
		}
		wait = first ? when - now() : 0;
		/* Lessons come first. But a container can send them without end, and then nobody would get a translation. */
		if (wait > -1 && poll(&(struct pollfd) { door, POLLIN, 0 }, 1, !first ? -1 : wait > 0 ? wait * 1000 + 1 : 0) > 0)
			take();
		else if (first && when <= now())
			work(first);
	}
}
