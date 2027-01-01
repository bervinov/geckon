// SPDX-License-Identifier: Apache-2.0
/*
 * geckon debug: a shell with tools inside a container that need not have any. The shell sees the processes, the network and the
 * files of the container, but its limits do not apply to it. The tools are a small Alpine in TOOLS, one for all containers (see
 * guest/initrd/init). It is mounted where nobody but this shell can see it, so nothing changes in the container and nothing is
 * left there afterwards. The place has to be a folder that every container has, and that nobody misses: HERE.
 *
 * The container may be hostile, and people run its programs from the shell. Those must not get more power over Linux than they
 * have had: see lower(), keep_devices(), and in variables() whose ls comes first.
 *
 *	geckon-debug ID		a session. geckon-helper starts it with the connection with the Mac as its input, see src/debug.rs
 *	curl, vim, add...	the same program inside the container, under the names of tools that are not here yet, see ask()
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <ctype.h>
#include <elf.h>
#include <errno.h>
#include <fcntl.h>
#include <ftw.h>
#include <limits.h>
#include <linux/bpf.h>
#include <linux/capability.h>
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <sys/mount.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>

#define TOOLS "/var/lib/geckon-debug"
#define HERE "/proc/tty"
#define LOADER "/lib/ld-musl-aarch64.so.1"
#define SHORT HERE "/lib/ld.so" /* the same loader. This name fits in the place of the other one */
#define GROUP "/sys/fs/cgroup/geckon-debug-%d"

/* Tools that come when they are first called, and their packages. For anything else there is add. */
static const char *const tools[][2] = {
	{ "add", "" }, { "apk", "" }, { "bash", "bash" }, { "curl", "curl" }, { "dig", "bind-tools" }, { "file", "file" }, { "gdb", "gdb" },
	{ "htop", "htop" }, { "iperf3", "iperf3" }, { "jq", "jq" }, { "nano", "nano" }, { "nmap", "nmap" }, { "openssl", "openssl" },
	{ "python3", "python3" }, { "rg", "ripgrep" }, { "socat", "socat" }, { "ss", "iproute2-ss" },
	{ "strace", "strace" }, { "tcpdump", "tcpdump" }, { "tmux", "tmux" }, { "vim", "vim" },
};
#define COUNT (sizeof(tools) / sizeof(*tools))

/* What goes over the connection, both ways: a kind and a size as in the output of docker attach, then data. */
struct frame {
	unsigned char kind, unused[3];
	unsigned int size;
};
enum { INPUT, OUTPUT, ERRORS, RESULT, WINDOW, END };

static char buffer[64 << 10];

static void send_frame(int kind, const void *data, size_t size)
{
	struct frame frame = { .kind = kind, .size = htonl(size) };
	struct iovec parts[] = { { &frame, sizeof(frame) }, { (void *)data, size } };
	struct msghdr message = { .msg_iov = parts, .msg_iovlen = 2 };
	ssize_t sent;

	while (message.msg_iovlen) {
		sent = sendmsg(0, &message, MSG_NOSIGNAL);
		if (sent < 0 && errno != EINTR)
			return; /* the Mac has hung up, the session finds out for itself */
		for (; sent > 0 && message.msg_iovlen; message.msg_iov++, message.msg_iovlen--) {
			size_t part = (size_t)sent < message.msg_iov->iov_len ? (size_t)sent : message.msg_iov->iov_len;

			message.msg_iov->iov_base = (char *)message.msg_iov->iov_base + part;
			message.msg_iov->iov_len -= part;
			sent -= part;
			if (message.msg_iov->iov_len)
				break;
		}
	}
}

static __attribute__((noreturn)) void give_up(const char *what)
{
	unsigned char code = 125;
	int size = snprintf(buffer, sizeof(buffer), "geckon: %s: %s\n", what, strerror(errno));

	send_frame(ERRORS, buffer, size);
	send_frame(RESULT, &code, 1);
	exit(1);
}

static int must(int result, const char *what)
{
	if (result < 0)
		give_up(what);
	return result;
}

/* Not with MSG_WAITALL: vsock refuses to wait for more than its buffer holds, 256 KB. */
static int receive(void *data, size_t size)
{
	ssize_t got;

	for (; size; data = (char *)data + got, size -= got) {
		got = recv(0, data, size, 0);
		if (got <= 0)
			return 0;
	}
	return 1;
}

/* The next of the strings in a row. */
static char *word(char **rest)
{
	char *text = *rest;

	*rest += strlen(text) + 1;
	return text;
}

/* A number and so many strings. */
static char **words(char **rest)
{
	int count = atoi(word(rest));
	char **list = calloc(count + 16, sizeof(*list)); /* there is room for a few more, see variables() */

	for (int i = 0; i < count; i++)
		list[i] = word(rest);
	return list;
}

static int copy(const char *from, const char *to, int mode)
{
	int input = open(from, O_RDONLY | O_CLOEXEC), output = open(to, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, mode);
	struct stat about;
	ssize_t size = -1;

	while (input >= 0 && output >= 0 && (size = read(input, buffer, sizeof(buffer))) > 0)
		if (write(output, buffer, size) != size)
			break;
	if (!size && !fstat(input, &about))
		futimens(output, (struct timespec[]){ about.st_atim, about.st_mtim });
	if (input >= 0)
		close(input);
	if (output >= 0)
		close(output);
	return size ? -1 : 0;
}

/*
 * The tools think that they live in the root: programs name their loader, scripts their shell, links point to busybox. In a
 * container all this is under HERE, so every such path gets it in front. In TOOLS itself HERE leads back to the root, so that
 * apk can run them there as well.
 */
static int fit(const char *path, const struct stat *about, int type, struct FTW *place)
{
	char head[4096], other[PATH_MAX];
	const Elf64_Ehdr *program = (void *)head;
	const Elf64_Phdr *part;
	ssize_t size;
	char *start;
	int file;

	(void)place;
	snprintf(other, sizeof(other), "%s.new", path);
	if (type == FTW_SL) {
		size = readlink(path, head, sizeof(head) - 1);
		head[size > 0 ? size : 0] = 0;
		if (*head != '/' || !strncmp(head, HERE, strlen(HERE)) || !strcmp(path, TOOLS HERE))
			return 0;
		snprintf(buffer, sizeof(buffer), HERE "%s", head);
		return symlink(buffer, other) || rename(other, path);
	}
	if (type != FTW_F || !(about->st_mode & 0111))
		return 0;
	file = open(path, O_RDONLY | O_CLOEXEC);
	size = read(file, head, sizeof(head) - 1);
	head[size > 0 ? size : 0] = 0;
	close(file);
	if (!strncmp(head, "#!", 2)) {
		start = head + 2 + strspn(head + 2, " ");
		if (*start != '/' || !strncmp(start, HERE, strlen(HERE)) || about->st_size > (off_t)sizeof(buffer))
			return 0;
		file = open(path, O_RDONLY | O_CLOEXEC);
		size = read(file, buffer, sizeof(buffer));
		close(file);
		file = open(other, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, about->st_mode);
		start = buffer + (start - head);
		size = dprintf(file, "#!" HERE "%.*s", (int)(buffer + size - start), start) < 0;
		return close(file) || size || rename(other, path);
	}
	if (size < (ssize_t)sizeof(*program) || memcmp(head, ELFMAG, SELFMAG) || program->e_phoff + program->e_phnum * sizeof(*part) > (size_t)size)
		return 0;
	part = (void *)(head + program->e_phoff);
	for (int i = 0; i < program->e_phnum; i++, part++) {
		static const char name[sizeof(LOADER)] = SHORT;

		if (part->p_type != PT_INTERP || part->p_filesz != sizeof(LOADER) || part->p_offset + sizeof(LOADER) > (size_t)size ||
				memcmp(head + part->p_offset, LOADER, sizeof(LOADER)))
			continue;
		file = open(path, O_WRONLY | O_CLOEXEC);
		size = pwrite(file, name, sizeof(name), part->p_offset) != sizeof(name);
		return close(file) || size;
	}
	return 0;
}

/* Makes the tools ready for containers. They stay on the disk, so there is something to do only after an update of geckon. */
static void prepare(void)
{
	static const char own[] = "/etc/geckon-debug", copied[] = TOOLS "/geckon/geckon-debug";
	struct stat ours, theirs;
	int folder, file;

	must(stat(own, &ours), own);
	if (!stat(copied, &theirs) && theirs.st_size == ours.st_size && theirs.st_mtime == ours.st_mtime)
		return;
	folder = must(open(TOOLS, O_RDONLY | O_DIRECTORY | O_CLOEXEC), TOOLS);
	flock(folder, LOCK_EX); /* somebody may be installing something */
	mkdir(TOOLS HERE, 0755);
	rmdir(TOOLS HERE); /* it is a link if this is not the first time */
	symlink("/", TOOLS HERE);
	symlink("ld-musl-aarch64.so.1", TOOLS "/lib/ld.so");
	file = open(TOOLS "/etc/ld-musl-aarch64.path", O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0644);
	if (dprintf(file, HERE "/lib\n" HERE "/usr/local/lib\n" HERE "/usr/lib\n") < 0 || close(file))
		give_up(TOOLS);
	mkdir(TOOLS "/base", 0755);
	if (!fork()) {
		if (!chroot(TOOLS) && !chdir("/"))
			execl("/bin/busybox", "/bin/busybox", "--install", "-s", "/base", NULL);
		_exit(1);
	}
	wait(NULL);
	mkdir(TOOLS "/geckon", 0755);
	for (unsigned int i = 0; i < COUNT; i++) {
		snprintf(buffer, sizeof(buffer), TOOLS "/geckon/%s", tools[i][0]);
		symlink("geckon-debug", buffer);
	}
	if (nftw(TOOLS, fit, 64, FTW_PHYS))
		give_up(TOOLS);
	must(copy(own, copied, 0755), copied); /* the last: now all is ready */
	close(folder);
}

/*
 * What a tool in the container has asked apk for. Whatever apk says goes back there, and the last byte is its answer.
 * apk has all rights in Linux, so it gets nothing but names of packages: with an option it would install anything from anywhere.
 */
static void install(int client)
{
	static const char *const allowed[] = { "add", "del", "search", "info", "list", "update", "upgrade" };
	char *list[64] = { "apk" }, request[4096] = "", *rest = request;
	int folder, status = 1, count = 1;
	size_t size = 0;
	ssize_t more;

	while (size < sizeof(request) - 1 && (more = read(client, request + size, sizeof(request) - 1 - size)) > 0)
		size += more;
	while (rest < request + size && count < 63) {
		list[count] = word(&rest);
		for (int i = 0; count == 1 && status && i < 7; i++)
			status = !!strcmp(list[1], allowed[i]);
		if (status || (count > 1 && (!isalnum((unsigned char)*list[count]) || strpbrk(list[count], "/@")))) {
			dprintf(client, "apk %s: only names of packages\n", list[count]);
			write(client, "\1", 1);
			exit(0);
		}
		count++;
	}
	folder = open(TOOLS, O_RDONLY | O_DIRECTORY | O_CLOEXEC);
	flock(folder, LOCK_EX);
	copy("/etc/resolv.conf", TOOLS "/etc/resolv.conf", 0644);
	if (!fork()) {
		dup2(client, 1);
		dup2(client, 2);
		if (!chroot(TOOLS) && !chdir("/"))
			execv("/sbin/apk", list);
		perror("apk");
		_exit(127);
	}
	wait(&status);
	if (nftw(TOOLS, fit, 64, FTW_PHYS))
		status = 1;
	write(client, status ? "\1" : "\0", 1);
	exit(0);
}

static void run(const char *name, char **list)
{
	static const char *const folders[] = { "usr/local/bin", "usr/bin", "usr/sbin", "bin", "sbin" };
	char path[PATH_MAX];

	/* Where vim has its files. And neither of them leaves anything in the home folder. */
	setenv("VIM", HERE "/usr/share/vim", 0);
	setenv("VIMINIT", "source $VIMRUNTIME/defaults.vim | set viminfo=", 0);
	setenv("HTOPRC", HERE "/tmp/htop", 0);
	for (int i = 0; i < 5; i++) {
		snprintf(path, sizeof(path), HERE "/%s/%s", folders[i], name);
		execv(path, list);
	}
}

/* Runs in the container instead of a tool that is not here yet. Has it installed and lets it take over. */
static int ask(const char *name, char **list)
{
	struct sockaddr_un address = { .sun_family = AF_UNIX };
	const char *package = "", *place = getenv("GECKON_DEBUG");
	int guest = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0), more = 0;
	char last = 1;
	ssize_t size;

	for (unsigned int i = 0; i < COUNT; i++)
		if (!strcmp(name, tools[i][0]))
			package = tools[i][1];
	if (*package)
		run(name, list);
	if (!*package && !list[1]) {
		dprintf(2, "usage: %s PACKAGE..., packages are at pkgs.alpinelinux.org\n", strcmp(name, "add") ? "apk add" : "add");
		return 2;
	}
	snprintf(address.sun_path, sizeof(address.sun_path), "%s", place ? place : "");
	if (connect(guest, (void *)&address, sizeof(address))) {
		perror("geckon debug");
		return 127;
	}
	if (*package)
		dprintf(2, "geckon: %s is not here yet, getting it from dl-cdn.alpinelinux.org...\n", name);
	if (*package || !strcmp(name, "add"))
		write(guest, "add", 4);
	if (*package)
		write(guest, package, strlen(package) + 1);
	while (!*package && *++list)
		write(guest, *list, strlen(*list) + 1);
	shutdown(guest, SHUT_WR);
	while ((size = read(guest, buffer + 1, sizeof(buffer) - 1)) > 0) {
		*buffer = last; /* it was not the answer yet */
		write(2, buffer + !more, size - 1 + more);
		last = buffer[size];
		more = 1;
	}
	if (last && !*package)
		return 1; /* apk has said why */
	if (last) {
		dprintf(2, "geckon: could not get %s, is there internet? What is always here: busybox --list\n", name);
		return 127;
	}
	if (*package) {
		run(name, list);
		perror(name);
		return 126;
	}
	return 0;
}

/* The variables of the container and what the tools need. */
static char **variables(char **list, const char *name, const char *socket)
{
	/* ls and ps are ours, so that a hostile container cannot answer for them. Then come its own programs, python is meant to be
	 * that of the container, and last what it does not have. */
	static const char folders[] = HERE "/geckon:" HERE "/usr/local/bin:" HERE "/usr/bin:" HERE "/usr/sbin:" HERE "/bin:" HERE "/sbin";
	const char *path = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
	int count = 0, home = 0, certificates = 0;

	for (int i = 0; list[i]; i++) {
		/* The libraries of the container are not for the tools: they have another libc and would not even start. */
		if (!strncmp(list[i], "LD_PRELOAD=", 11) || !strncmp(list[i], "LD_LIBRARY_PATH=", 16))
			continue;
		if (!strncmp(list[i], "ENV=", 4) || !strncmp(list[i], "BASH_ENV=", 9)) /* a shell would run what is in this file */
			continue;
		if (!strncmp(list[i], "PATH=", 5)) {
			path = list[i] + 5;
			continue;
		}
		home |= !strncmp(list[i], "HOME=", 5);
		certificates |= !strncmp(list[i], "SSL_CERT_FILE=", 14);
		list[count++] = list[i];
	}
	asprintf(&list[count++], "PATH=" HERE "/base:%s:%s", path, folders);
	asprintf(&list[count++], "PS1=%s:\\w\\$ ", name);
	asprintf(&list[count++], "GECKON_DEBUG=" HERE "/run/%s", socket);
	if (!home)
		list[count++] = "HOME=/root";
	if (!certificates && access("/etc/ssl/certs/ca-certificates.crt", F_OK) && access("/etc/ssl/cert.pem", F_OK))
		list[count++] = "SSL_CERT_FILE=" HERE "/etc/ssl/certs/ca-certificates.crt";
	list[count++] = "TERMINFO_DIRS=:" HERE "/etc/terminfo:" HERE "/usr/share/terminfo";
	list[count++] = "HISTFILE=" HERE "/tmp/history"; /* in memory, not in the home folder */
	list[count++] = "LESSHISTFILE=" HERE "/tmp/less";
	list[count] = NULL;
	return list;
}

/* In the keeper of a session: ends everything that was started in it. */
static void end(int signal)
{
	(void)signal;
	if (write(3, "1", 1) < 0) /* cgroup.kill */
		_exit(1);
}

/*
 * Rights that Docker gives to every container, without mknod, and the right to look into processes. This is for good. With
 * --pid=host the container sees all processes of Linux, and that right would give it all of Linux, so there it does without.
 */
static void lower(int whole)
{
	const unsigned int rights = 1 << CAP_CHOWN | 1 << CAP_DAC_OVERRIDE | 1 << CAP_FOWNER | 1 << CAP_FSETID | 1 << CAP_KILL | 1 << CAP_SETGID |
		1 << CAP_SETUID | 1 << CAP_SETPCAP | 1 << CAP_NET_BIND_SERVICE | 1 << CAP_NET_RAW | 1 << CAP_SYS_CHROOT | !whole << CAP_SYS_PTRACE |
		1 << CAP_AUDIT_WRITE | 1U << CAP_SETFCAP;
	struct __user_cap_header_struct head = { .version = _LINUX_CAPABILITY_VERSION_3 };
	struct __user_cap_data_struct data[2] = { { .effective = rights, .permitted = rights } };

	for (int i = 0; i < 64; i++)
		if (i > 31 || !(rights >> i & 1))
			prctl(PR_CAPBSET_DROP, i);
	if (syscall(SYS_capset, &head, data))
		give_up("rights");
}

/*
 * The disk of Linux must not be there for the taking: a container may make a file of any device, only opening it is forbidden,
 * and that by its group, which the shell is not in. So its own group allows null, zero, full, random, urandom and terminals.
 */
static void keep_devices(int group)
{
	const struct bpf_insn program[] = {
		{ BPF_LDX | BPF_MEM | BPF_W, 2, 1, 0, 0 },	/* r2: the type */
		{ BPF_ALU64 | BPF_AND | BPF_K, 2, 0, 0, 0xffff },
		{ BPF_JMP | BPF_JNE | BPF_K, 2, 0, 12, BPF_DEVCG_DEV_CHAR },
		{ BPF_LDX | BPF_MEM | BPF_W, 3, 1, 4, 0 },	/* r3: the major number */
		{ BPF_LDX | BPF_MEM | BPF_W, 4, 1, 8, 0 },	/* r4: the minor number */
		{ BPF_JMP | BPF_JEQ | BPF_K, 3, 0, 11, 5 },	/* tty, console, ptmx */
		{ BPF_ALU64 | BPF_MOV | BPF_X, 5, 3, 0, 0 },
		{ BPF_ALU64 | BPF_AND | BPF_K, 5, 0, 0, -8 },
		{ BPF_JMP | BPF_JEQ | BPF_K, 5, 0, 8, 136 },	/* pts */
		{ BPF_JMP | BPF_JNE | BPF_K, 3, 0, 5, 1 },
		{ BPF_JMP | BPF_JGT | BPF_K, 4, 0, 4, 9 },
		{ BPF_ALU64 | BPF_MOV | BPF_K, 0, 0, 0, 1 << 3 | 1 << 5 | 1 << 7 | 1 << 8 | 1 << 9 },
		{ BPF_ALU64 | BPF_RSH | BPF_X, 0, 4, 0, 0 },
		{ BPF_ALU64 | BPF_AND | BPF_K, 0, 0, 0, 1 },
		{ BPF_JMP | BPF_EXIT, 0, 0, 0, 0 },
		{ BPF_ALU64 | BPF_MOV | BPF_K, 0, 0, 0, 0 },	/* no */
		{ BPF_JMP | BPF_EXIT, 0, 0, 0, 0 },
		{ BPF_ALU64 | BPF_MOV | BPF_K, 0, 0, 0, 1 },	/* yes */
		{ BPF_JMP | BPF_EXIT, 0, 0, 0, 0 },
	};
	union bpf_attr load = { .prog_type = BPF_PROG_TYPE_CGROUP_DEVICE, .insns = (unsigned long)program,
		.insn_cnt = sizeof(program) / sizeof(*program), .license = (unsigned long)"" };
	union bpf_attr attach = { .target_fd = group, .attach_type = BPF_CGROUP_DEVICE };

	attach.attach_bpf_fd = must(syscall(SYS_bpf, BPF_PROG_LOAD, &load, sizeof(load)), "devices");
	must(syscall(SYS_bpf, BPF_PROG_ATTACH, &attach, sizeof(attach)), "devices");
	close(attach.attach_bpf_fd);
	close(group);
}

struct order {
	int container, tools, members, killer; /* descriptors */
	int input, output, errors, terminal, whole; /* the last: it sees the processes of all Linux */
	char *id, *name, *folder, *socket, **variables, **command;
};

/*
 * Lives among the processes of the container while the session lasts. All that the shell leaves behind comes to it and not to
 * the first program of the container, which may not expect strangers: they would stay there as zombies.
 */
static __attribute__((noreturn)) void keep(const struct order *order)
{
	char **command = order->command;
	int status, shell, done;

	memset(order->id, 0, strlen(order->id)); /* it would only be in the way in ps */
	signal(SIGHUP, end);
	prctl(PR_SET_PDEATHSIG, SIGHUP);
	if (setns(order->container, CLONE_NEWNS | CLONE_NEWNET | CLONE_NEWIPC | CLONE_NEWUTS | CLONE_NEWCGROUP) || chdir("/") || unshare(CLONE_NEWNS) ||
			mount(NULL, "/", NULL, MS_REC | MS_SLAVE, NULL))
		give_up("could not enter the container");
	if (syscall(SYS_move_mount, order->tools, "", AT_FDCWD, HERE, 4 /* MOVE_MOUNT_F_EMPTY_PATH */) ||
			mount("tmpfs", HERE "/tmp", "tmpfs", MS_NOSUID | MS_NODEV, "mode=1777"))
		give_up("could not mount the tools");
	if (chdir(order->folder) && chdir("/"))
		give_up(order->folder);
	prctl(PR_SET_CHILD_SUBREAPER, 1);
	lower(order->whole);
	dup2(order->input, 0);
	dup2(order->output, 1);
	dup2(order->errors, 2);
	/* They may stand in the way of each other, so first they move aside. */
	done = fcntl(order->members, F_DUPFD, 10);
	dup2(fcntl(order->killer, F_DUPFD, 10), 3);
	dup2(done, 4);
	syscall(SYS_close_range, 5, ~0U, 0);
	shell = fork();
	if (!shell) {
		if (write(4, "0", 1) != 1) /* cgroup.procs: now it can be ended with all that it starts */
			_exit(125);
		syscall(SYS_close_range, 3, ~0U, 0);
		setsid();
		if (order->terminal)
			ioctl(0, TIOCSCTTY, 0);
		/* geckon-start runs the helper with &, and to such programs sh gives SIGINT and SIGQUIT ignored: Ctrl+C would do nothing. */
		for (done = 1; done < 32; done++)
			signal(done, SIG_DFL);
		umask(022);
		environ = variables(order->variables, order->name, order->socket);
		if (!*command)
			execl(HERE "/bin/sh", "sh", NULL);
		else
			execvp(*command, command);
		status = errno == ENOENT ? 127 : 126;
		if (status == 127)
			dprintf(2, "geckon: there is no %s here. Any package of Alpine: add NAME\n", *command);
		else
			dprintf(2, "geckon: %s: %s\n", *command, strerror(errno));
		_exit(status);
	}
	syscall(SYS_close_range, 0, 2, 0); /* the end of the output is when they have closed it */
	while ((done = waitpid(-1, &status, 0)) != shell && (done > 0 || errno == EINTR))
		;
	end(0);
	while (waitpid(-1, NULL, 0) > 0 || errno == EINTR)
		;
	_exit(WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status));
}

/* The first program of the container, so that nobody else can be taken for it: its number may have passed to another one. */
static int enter(const char *id, int *number)
{
	char path[160], text[4096] = "";
	int container = -1, file;
	FILE *pid;

	snprintf(path, sizeof(path), "/run/docker/containerd/daemon/io.containerd.runtime.v2.task/moby/%s/init.pid", id);
	pid = fopen(path, "re");
	if (pid && fscanf(pid, "%d", number) == 1)
		container = syscall(SYS_pidfd_open, *number, 0);
	snprintf(path, sizeof(path), "/proc/%d/cgroup", *number);
	file = open(path, O_RDONLY | O_CLOEXEC);
	if (read(file, text, sizeof(text) - 1) < 0 || !strstr(text, id) || container < 0) {
		errno = ESRCH;
		give_up("the container");
	}
	close(file);
	fclose(pid);
	return container;
}

static int session(char *id)
{
	enum { MAC, IN, OUT, ERR, ASK, FIRST, KEEPER, ALL };
	struct sockaddr_un address = { .sun_family = AF_UNIX };
	struct order order = { .id = id };
	struct pollfd ends[ALL];
	struct winsize window = { 0 };
	struct stat ours, theirs;
	struct frame frame;
	int first, own, keeper, status = 0, pipes[3][2], gone = 0, stopped = 0;
	size_t size = 0, begin = 0; /* what the program has not taken yet */
	char path[128], *rest, socket_name[16];
	unsigned char answer[2];
	ssize_t got;

	signal(SIGCHLD, SIG_DFL);
	signal(SIGPIPE, SIG_IGN);
	send(0, "ok\n", 3, MSG_NOSIGNAL);
	if (!receive(&frame, sizeof(frame)) || !(rest = calloc(1, ntohl(frame.size) + 1)) || !receive(rest, ntohl(frame.size)))
		return 1;
	order.terminal = atoi(word(&rest));
	window.ws_row = atoi(word(&rest));
	window.ws_col = atoi(word(&rest));
	order.name = word(&rest);
	order.folder = word(&rest);
	order.variables = words(&rest);
	order.command = words(&rest);

	order.container = enter(id, &first);
	prepare();
	order.tools = must(syscall(SYS_open_tree, AT_FDCWD, TOOLS, 1 /* OPEN_TREE_CLONE */ | O_CLOEXEC), TOOLS);
	must(syscall(SYS_mount_setattr, order.tools, "", AT_EMPTY_PATH, (unsigned long long[4]){ 1 /* MOUNT_ATTR_RDONLY */ }, 32), TOOLS);

	/* Tools that are not here yet are asked for through this socket. */
	snprintf(socket_name, sizeof(socket_name), "%d", getpid());
	snprintf(address.sun_path, sizeof(address.sun_path), TOOLS "/run/%s", socket_name);
	order.socket = socket_name;
	unlink(address.sun_path);
	ends[ASK].fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
	if (bind(ends[ASK].fd, (void *)&address, sizeof(address)) || listen(ends[ASK].fd, 8))
		give_up(address.sun_path);

	/* All that the session starts is kept together, whatever it does. */
	snprintf(path, sizeof(path), GROUP, getpid());
	mkdir(path, 0755);
	keep_devices(must(open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC), path));
	snprintf(path, sizeof(path), GROUP "/cgroup.procs", getpid());
	order.members = must(open(path, O_WRONLY | O_CLOEXEC), path);
	snprintf(path, sizeof(path), GROUP "/cgroup.kill", getpid());
	order.killer = must(open(path, O_WRONLY | O_CLOEXEC), path);

	if (order.terminal) {
		/* It belongs to the container, as that of docker exec does: the programs find it in /dev/pts by its name. */
		snprintf(path, sizeof(path), "/proc/%d/root/dev/pts/ptmx", first);
		ends[IN].fd = open(path, O_RDWR | O_NOCTTY | O_CLOEXEC);
		if (ends[IN].fd < 0)
			ends[IN].fd = open("/dev/pts/ptmx", O_RDWR | O_NOCTTY | O_CLOEXEC);
		ioctl(ends[IN].fd, TIOCSPTLCK, &(int){ 0 });
		order.input = order.output = order.errors = must(ioctl(ends[IN].fd, TIOCGPTPEER, O_RDWR | O_NOCTTY | O_CLOEXEC), "terminal");
		ioctl(ends[IN].fd, TIOCSWINSZ, &window);
		ends[OUT].fd = dup(ends[IN].fd);
		ends[ERR].fd = -1;
	} else {
		for (int i = 0; i < 3; i++)
			must(pipe2(pipes[i], O_CLOEXEC), "pipe");
		order.input = pipes[0][0], ends[IN].fd = pipes[0][1];
		order.output = pipes[1][1], ends[OUT].fd = pipes[1][0];
		order.errors = pipes[2][1], ends[ERR].fd = pipes[2][0];
	}
	fcntl(ends[IN].fd, F_SETFL, O_NONBLOCK); /* it reads its input when it likes */

	own = must(open("/proc/self/ns/pid", O_RDONLY | O_CLOEXEC), "namespace");
	must(setns(order.container, CLONE_NEWPID), "namespace"); /* only for those that are started now */
	must(fstat(own, &ours) | stat("/proc/self/ns/pid_for_children", &theirs), "namespace");
	order.whole = ours.st_ino == theirs.st_ino;
	keeper = must(fork(), "fork");
	if (!keeper) {
		for (int i = IN; i <= ASK; i++) /* they are ours, their other ends are its */
			if (ends[i].fd >= 0)
				close(ends[i].fd);
		keep(&order);
	}
	must(setns(own, CLONE_NEWPID), "namespace");
	close(order.input);
	if (!order.terminal) {
		close(order.output);
		close(order.errors);
	}
	ends[KEEPER].fd = must(syscall(SYS_pidfd_open, keeper, 0), "pidfd");
	ends[FIRST].fd = order.container;
	ends[MAC].fd = 0;
	for (;;) {
		for (int i = 0; i < ALL; i++)
			ends[i].events = POLLIN;
		ends[MAC].events = size ? POLLRDHUP : POLLIN | POLLRDHUP;
		ends[IN].events = size ? POLLOUT : 0;
		if (poll(ends, ALL, -1) < 0)
			continue;
		if (ends[MAC].revents) {
			gone = size || !receive(&frame, sizeof(frame)) || ntohl(frame.size) > sizeof(buffer) / 2 || !receive(buffer, ntohl(frame.size));
			if (gone)
				break;
			if (frame.kind == INPUT) {
				begin = 0;
				size = ntohl(frame.size);
			} else if (frame.kind == WINDOW && ntohl(frame.size) == 4) {
				window.ws_row = buffer[0] << 8 | (unsigned char)buffer[1];
				window.ws_col = buffer[2] << 8 | (unsigned char)buffer[3];
				ioctl(ends[IN].fd, TIOCSWINSZ, &window);
			} else if (frame.kind == END && !order.terminal && ends[IN].fd >= 0) {
				close(ends[IN].fd);
				ends[IN].fd = -1;
			}
		}
		if (size) {
			got = write(ends[IN].fd, buffer + begin, size);
			if (got < 0 && errno != EAGAIN)
				got = size; /* it does not read any more */
			if (got > 0) {
				begin += got;
				size -= got;
			}
		}
		for (int i = OUT; i <= ERR; i++) {
			if (!ends[i].revents)
				continue;
			got = read(ends[i].fd, buffer + sizeof(buffer) / 2, sizeof(buffer) / 2);
			if (got > 0) {
				send_frame(i - OUT + OUTPUT, buffer + sizeof(buffer) / 2, got);
			} else if (!got || errno != EAGAIN) {
				close(ends[i].fd);
				ends[i].fd = -1;
			}
		}
		if (ends[ASK].revents && (got = accept4(ends[ASK].fd, NULL, NULL, SOCK_CLOEXEC)) >= 0) {
			if (!fork())
				install(got);
			close(got);
		}
		if (ends[FIRST].revents) { /* with the processes of all Linux in sight the shell would live on without the container */
			ends[FIRST].fd = -1;
			stopped = 1;
			kill(keeper, SIGHUP);
		}
		if (ends[KEEPER].revents)
			break;
	}
	if (gone) { /* the terminal hangs up, the others see the end of their input. Who does not care has a second */
		for (int i = IN; i <= ERR; i++)
			if (ends[i].fd >= 0)
				close(ends[i].fd);
		if (!poll(&ends[KEEPER], 1, 1000))
			kill(keeper, SIGHUP);
	}
	while (!gone && (ends[OUT].fd >= 0 || ends[ERR].fd >= 0) && poll(&ends[OUT], 2, 100) > 0) /* nobody writes there any more */
		for (int i = OUT; i <= ERR; i++) {
			if (!ends[i].revents)
				continue;
			got = read(ends[i].fd, buffer, sizeof(buffer));
			if (got > 0)
				send_frame(i - OUT + OUTPUT, buffer, got);
			else
				ends[i].fd = -1;
		}
	waitpid(keeper, &status, 0);
	unlink(address.sun_path);
	snprintf(path, sizeof(path), GROUP, getpid());
	for (int i = 0; i < 100 && rmdir(path) && errno == EBUSY; i++)
		usleep(10000);
	answer[0] = WIFEXITED(status) ? WEXITSTATUS(status) : 137;
	answer[1] = stopped || WIFSIGNALED(status); /* the kernel kills it only together with the container */
	send_frame(RESULT, answer, 2);
	return 0;
}

int main(int count, char **list)
{
	const char *name = strrchr(list[0], '/');

	name = name ? name + 1 : list[0];
	if (strcmp(name, "geckon-debug"))
		return ask(name, list);
	return count == 2 ? session(list[1]) : 2;
}
