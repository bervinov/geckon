// SPDX-License-Identifier: Apache-2.0
/*
 * Does what somebody on the Mac is waiting for right now. A script could do the same, but starting a process takes
 * its time, seconds on a busy machine, while this program is already there and the Mac keeps its connections open.
 * Each connection has a process of its own. A request is a line, and so is the answer:
 *
 *	wake ID ID...	thaws containers and waits until their programs have come round. Answers ok, or no if some of
 *			them could not be thawed.
 *	changed		files changed on the Mac: lines for the driver of the folders, a mark (see geckon_changed_set) and
 *			a path, then an empty line. Answers ok when the driver has got them all.
 *	flush		Docker is about to unmount the files of a container, see write_out(). Answers at once.
 *	fill ID		brings the memory of a container back from the swap, see geckon-ctl. Answers ok when it is there.
 *	logs ID		a whole log of a container. If it is big, the connection goes to geckon-logs, which answers itself.
 *	debug ID	a shell in a container. The connection goes to geckon-debug, which answers itself.
 *	list		what the answer to docker ps depends on, see list(). After ok come lines of text and an empty one.
 *	config ID	two lines with what dockerd keeps on the disk about a container, see config(). An empty one ends them too.
 *	stop ID PID SIGNAL REST ADDRESS/BITS...
 *			Docker is about to send this signal to the first program of a container. Answers ok and watches what
 *			becomes of it until the Mac hangs up, see stop().
 *	leave ID...	Docker is about to ask these containers to stop, see others(). Answers when that is written down.
 *
 * geckon-helper PORT, or geckon-helper leave "ID..." and geckon-helper stop "ID PID SIGNAL REST ADDRESS/BITS..."
 */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/perf_event.h>
#include <linux/vm_sockets.h>
#include <poll.h>
#include <sched.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/mount.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

/* A file of the container's cgroup. Docker's ids have 64 characters. */
static FILE *group(const char *id, const char *name, const char *mode)
{
	char path[128];

	snprintf(path, sizeof(path), "/sys/fs/cgroup/docker/%.64s/%s", id, name);
	return fopen(path, mode);
}

static long milliseconds(clockid_t clock)
{
	struct timespec now;

	clock_gettime(clock, &now);
	return now.tv_sec * 1000 + now.tv_nsec / 1000000;
}

/* A process that had something to do right after the thaw. */
struct process {
	int id;
	int calm;	/* how many times in a row we have seen all its threads asleep */
	long worked;	/* how long it had worked by the thaw, in ms */
	long waited;	/* how long it has only waited for files since then, in ms */
};

/* A small file about a thread, empty if the thread is gone. */
static char *about(int process, const char *thread, const char *name)
{
	static char text[4096];
	ssize_t size;
	char path[64];
	int file;

	snprintf(path, sizeof(path), "/proc/%d%s%s/%s", process, thread ? "/task/" : "", thread ? thread : "", name);
	file = open(path, O_RDONLY | O_CLOEXEC);
	size = file < 0 ? 0 : read(file, text, sizeof(text) - 1);
	text[size > 0 ? size : 0] = 0;
	if (file >= 0)
		close(file);
	return text;
}

/* What follows the name of the program, which can be anything: first the state. */
static char *state(int process, const char *thread)
{
	char *end = strrchr(about(process, thread, "stat"), ')');

	return end && end[1] ? end + 2 : "X";
}

/*
 * Whether it has to come round yet: some thread runs or is about to (R), or waits for the disk (D). A process that has
 * worked and waited for files for 0.3 s is just busy. Its own memory does not count: what went to the disk has to come
 * back first, however slow the disk is. A thread that waits for its memory is not in a system call.
 */
static int busy(struct process *process, long passed, long thaw)
{
	long user = 0, system = 0, start = 0;
	int works = 0, files = 0;
	struct dirent *thread;
	char path[32], now;
	DIR *threads;

	snprintf(path, sizeof(path), "/proc/%d/task", process->id);
	threads = opendir(path);
	while (!works && threads && (thread = readdir(threads))) {
		now = thread->d_name[0] == '.' ? 'S' : *state(process->id, thread->d_name);
		if (now == 'D' && strchr("0123456789", *about(process->id, thread->d_name, "syscall")))
			files = 1;
		else if (now == 'R' || now == 'D')
			works = 1;
	}
	if (threads)
		closedir(threads);
	if (!works && !files)
		return 0;
	sscanf(state(process->id, NULL), "%*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %ld %ld %*s %*s %*s %*s %*s %*s %ld", &user,
		&system, &start);
	if (start >= thaw)
		return 0; /* it is new and has not slept */
	if (process->worked < 0)
		process->worked = (user + system) * 10;
	if (!works)
		process->waited += passed;
	return (user + system) * 10 - process->worked + process->waited < 300;
}

/*
 * A program that wakes up finds that much of what it was waiting for is overdue. It has to deal with that first and then
 * see its new clients: otherwise it would think that they have been silent all this time. It has come round when all its
 * threads are asleep again. All at once, because one that sleeps may be waiting for another that is still at work, and
 * twice in a row, because we do not see them all in the same moment. The Mac waits for our answer for 3.5 s.
 */
static int wake(const char *ids)
{
	long thaw = milliseconds(CLOCK_BOOTTIME) / 10; /* in the units of /proc */
	long before = milliseconds(CLOCK_MONOTONIC), end = before + 3000, now;
	struct process *list = NULL, process;
	int count = 0, room = 0, fine = 1, left, i;
	const char *id;
	FILE *file;

	/* Those that geckon-stop has frozen again wait for their memory. It wakes them one after another. */
	if (!access("/run/stopping", F_OK))
		return 0;
	for (id = ids; strlen(id) >= 64; id += 65) {
		file = group(id, "cgroup.freeze", "we");
		if (!file || fputs("0", file) < 0)
			fine = 0;
		if (file && fclose(file)) /* only now it is written */
			fine = 0;
	}
	for (id = ids; strlen(id) >= 64; id += 65) {
		file = group(id, "cgroup.procs", "re");
		while (file && fscanf(file, "%d", &process.id) == 1) {
			process.calm = 0;
			process.worked = -1;
			process.waited = 0;
			if (!busy(&process, 0, thaw))
				continue;
			if (count == room) {
				room = room * 2 + 256;
				list = realloc(list, room * sizeof(*list));
				if (!list)
					exit(1);
			}
			list[count++] = process;
		}
		if (file)
			fclose(file);
	}
	for (; count && before < end; before = now) {
		usleep(300);
		now = milliseconds(CLOCK_MONOTONIC);
		for (left = i = 0; i < count; i++) {
			list[i].calm = busy(&list[i], now - before, thaw) ? 0 : list[i].calm + 1;
			if (list[i].calm < 2)
				list[left++] = list[i];
		}
		count = left;
	}
	free(list);
	return fine;
}

/* The driver refuses files that nobody in Linux has looked at yet. That is fine: they have nothing to forget. */
static void changed(FILE *input)
{
	static int driver = -1;
	char *line = NULL;
	size_t size = 0;
	ssize_t length;

	if (driver < 0)
		driver = open("/sys/module/fuse/parameters/changed", O_WRONLY | O_CLOEXEC);
	while ((length = getline(&line, &size, input)) > 1)
		if (write(driver, line, length) < 0)
			continue;
	free(line);
	if (length < 1)
		exit(0); /* the connection broke, the Mac will send it all again */
}

/*
 * When a container has ended, Docker unmounts its files, and the kernel does not return from that before everything that
 * Linux has not written yet is on the disk, whoever has written it. Let this begin now, while the program is still leaving.
 */
static void write_out(void)
{
	const struct sched_param ordinary = { 0 };
	int disk;

	if (fork())
		return;
	syscall(SYS_close_range, 3, ~0U, 0); /* the Mac must not wait for this process */
	sched_setscheduler(0, SCHED_OTHER, &ordinary);
	disk = open("/var/lib/docker", O_RDONLY | O_CLOEXEC);
	if (!flock(disk, LOCK_EX | LOCK_NB)) /* somebody else has just begun */
		syncfs(disk);
	_exit(0);
}

/* Most containers have next to nothing in the swap, and then a script to read it back would be a waste of time. */
static int fill(const char *id)
{
	const struct sched_param ordinary = { 0 }, first = { .sched_priority = 1 };
	FILE *file = group(id, "memory.swap.current", "re");
	long long size = 0;
	char text[128];

	if (!file || fscanf(file, "%lld", &size) != 1)
		size = 0;
	if (file)
		fclose(file);
	if (size > 16 << 20) {
		snprintf(text, sizeof(text), "echo fill %.64s | /etc/geckon-ctl", id);
		sched_setscheduler(0, SCHED_OTHER, &ordinary); /* this one does not hurry */
		system(text);
		sched_setscheduler(0, SCHED_FIFO, &first);
	}
	return 1;
}

/* Of a small one dockerd is just as quick. */
static int logs(const char *id, int mac)
{
	const struct sched_param ordinary = { 0 };
	char path[192];
	struct stat file;

	snprintf(path, sizeof(path), "/var/lib/docker/containers/%.64s/%.64s-json.log", id, id);
	if (stat(path, &file) || file.st_size < 1 << 20)
		return 0;
	sched_setscheduler(0, SCHED_OTHER, &ordinary); /* this one does not hurry */
	dup2(mac, 1);
	snprintf(path, sizeof(path), "%.64s", id);
	execl("/etc/geckon-logs", "geckon-logs", path, NULL);
	return 0;
}

static int debug(const char *id, int mac)
{
	const struct sched_param ordinary = { 0 };
	char name[65];

	sched_setscheduler(0, SCHED_OTHER, &ordinary);
	dup2(mac, 0);
	snprintf(name, sizeof(name), "%.64s", id);
	execl("/etc/geckon-debug", "geckon-debug", name, NULL);
	return 0;
}

/* A program of the engine: its number and when it was started, so that nobody else can be taken for it. */
static int engine(FILE *text, const char *name)
{
	char path[32], now = 'X';
	long long start;
	int pid = 0;
	FILE *file;

	snprintf(path, sizeof(path), "/run/engine/%s", name);
	file = fopen(path, "re");
	if (file && fscanf(file, "%d", &pid) != 1)
		pid = 0;
	if (file)
		fclose(file);
	if (!pid || sscanf(state(pid, NULL), "%c %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %lld", &now,
			&start) != 2 || now == 'Z')
		return 0;
	return fprintf(text, "%s %d %lld\n", name, pid, start) > 0;
}

/*
 * The clock, and then what stays the same as long as the answer to docker ps does, see src/list.rs for the proof. dockerd takes
 * it from copies in its memory, and changes such a copy only after it has put a new file of the container in place of the old
 * one. The new file can get the number of an earlier one, and even its time, but not its generation, which is random. The time
 * of the folder tells that a new file is being written. containerd, which knows the images, numbers the changes of its database.
 */
static int list(const char *nothing, FILE *text)
{
	struct { /* the header of a page and what bbolt keeps in the first two of them, in turn */
		unsigned long long page[2];
		unsigned int magic, version, size, flags;
		unsigned long long root[2], unused, pages, transaction, sum;
	} meta = { .size = 0 };
	union {
		struct file_handle file;
		char room[sizeof(struct file_handle) + MAX_HANDLE_SZ];
	} handle;
	struct stat file, folder;
	struct dirent *entry;
	struct timespec now;
	int database, fine, mount;
	char path[96];
	DIR *all;

	(void)nothing;
	clock_gettime(CLOCK_REALTIME, &now); /* before everything else: it all was so at that moment, see src/list.rs */
	fprintf(text, "%lld%09ld\n", (long long)now.tv_sec, now.tv_nsec);
	all = opendir("/var/lib/docker/containers");
	fine = !!all;
	while (fine && (entry = readdir(all))) {
		if (strlen(entry->d_name) != 64)
			continue;
		snprintf(path, sizeof(path), "%.64s/config.v2.json", entry->d_name);
		handle.file.handle_bytes = MAX_HANDLE_SZ;
		if (name_to_handle_at(dirfd(all), path, &handle.file, &mount, 0) || fstatat(dirfd(all), path, &file, 0) ||
				fstatat(dirfd(all), entry->d_name, &folder, 0)) {
			fine = errno == ENOENT; /* dockerd is only creating it, or has removed it */
			continue;
		}
		fprintf(text, "%s ", entry->d_name);
		for (unsigned int i = 0; i < handle.file.handle_bytes; i++)
			fprintf(text, "%02x", handle.file.f_handle[i]);
		fprintf(text, " %llu %lld %lld.%09ld %lld.%09ld\n", (unsigned long long)file.st_ino, (long long)file.st_size,
			(long long)file.st_ctim.tv_sec, file.st_ctim.tv_nsec, (long long)folder.st_ctim.tv_sec, folder.st_ctim.tv_nsec);
	}
	if (all)
		closedir(all);
	database = open("/var/lib/docker/containerd/daemon/io.containerd.metadata.v1.bolt/meta.db", O_RDONLY | O_CLOEXEC);
	for (int page = 0; fine && page < 2; page++) {
		fine = pread(database, &meta, sizeof(meta), page * (off_t)meta.size) == sizeof(meta) && meta.magic == 0xED0CDAED && meta.version == 2;
		fprintf(text, "images %llu %llx\n", meta.transaction, meta.sum);
	}
	if (database >= 0)
		close(database);
	return fine && engine(text, "containerd") && engine(text, "dockerd");
}

/* What dockerd keeps about a container: two files, and each of them is one line of JSON. */
static int config(const char *id, FILE *text)
{
	static const char *const names[] = { "config.v2.json", "hostconfig.json" };
	char path[128], *line = NULL;
	size_t size = 0;
	int fine = 1;

	for (int i = 0; fine && i < 2; i++) {
		ssize_t length = 0;
		FILE *file;

		snprintf(path, sizeof(path), "/var/lib/docker/containers/%.64s/%s", id, names[i]);
		file = fopen(path, "re");
		if (file)
			length = getline(&line, &size, file);
		fine = length > 1 && line[length - 1] == '\n' && getc(file) == EOF && fwrite(line, length, 1, text) == 1;
		if (file)
			fclose(file);
	}
	free(line);
	return fine;
}

/* Answers with ok, lines of text and an empty one. */
static int tell(int mac, int (*what)(const char *, FILE *), const char *about)
{
	char *answer = NULL;
	size_t size = 0;
	FILE *text = open_memstream(&answer, &size);
	int fine;

	if (!text)
		return 0;
	fputs("ok\n", text);
	fine = what(about, text) && fputc('\n', text) != EOF && !ferror(text);
	fine = !fclose(text) && fine;
	if (fine && write(mac, answer, size) != (ssize_t)size)
		exit(1);
	free(answer);
	return fine;
}

/* Counts events of the kernel that meet a condition, in a thread or on a processor, and rings with SIGIO at each of them. */
static int counter(const char *point, const char *condition, int thread, int processor)
{
	struct perf_event_attr about = { .type = PERF_TYPE_TRACEPOINT, .size = sizeof(about), .sample_period = 1, .disabled = 1 };
	char path[80];
	int event = -1;
	FILE *file;

	snprintf(path, sizeof(path), "/sys/kernel/tracing/events/signal/%s/id", point);
	file = fopen(path, "re");
	if (file && fscanf(file, "%llu", &about.config) == 1)
		event = syscall(SYS_perf_event_open, &about, thread, processor, -1, PERF_FLAG_FD_CLOEXEC);
	if (file)
		fclose(file);
	if (event >= 0 && (ioctl(event, PERF_EVENT_IOC_SET_FILTER, condition) || fcntl(event, F_SETOWN, getpid()) ||
			fcntl(event, F_SETFL, O_ASYNC) || ioctl(event, PERF_EVENT_IOC_ENABLE, 0)))
		exit(1); /* the Mac will do without us */
	return event;
}

static long long happened(const int *events, int count)
{
	long long sum = 0, one;

	while (count--)
		if (events[count] >= 0 && read(events[count], &one, sizeof(one)) == sizeof(one))
			sum += one;
	return sum;
}

static void ring(int signal)
{
	(void)signal;
}

/* The program has ended, or the Mac has hung up, before so many ms have passed. */
static int over(struct pollfd *ends, long wait)
{
	long until = milliseconds(CLOCK_MONOTONIC) + wait;

	while (wait > 0 && poll(ends, 2, wait) < 0)
		wait = until - milliseconds(CLOCK_MONOTONIC);
	return ends[0].revents || ends[1].revents;
}

/* How long a container has worked, in us, and how much it has written to the disk. */
static void spent(const char *id, long long *worked, long long *wrote)
{
	FILE *file = group(id, "cpu.stat", "re");
	long long bytes;
	char word[64];

	if (!file || fscanf(file, "usage_usec %lld", worked) != 1)
		exit(1);
	fclose(file);
	file = group(id, "io.stat", "re");
	for (*wrote = 0; file && fscanf(file, "%63s", word) == 1;)
		*wrote += sscanf(word, "wbytes=%lld", &bytes) == 1 ? bytes : 0;
	if (!file)
		exit(1);
	fclose(file);
}

/* Whether a container works more than 5% of the time or writes to the disk, during so many ms from now. */
static int working(const char *id, struct pollfd *ends, long wait)
{
	long long worked, wrote, worked_then, wrote_then;

	spent(id, &worked_then, &wrote_then);
	if (over(ends, wait))
		exit(0);
	spent(id, &worked, &wrote);
	return worked - worked_then > wait * 50 || wrote != wrote_then;
}

/* It runs a script, so what it does may be seen in other programs only. */
static int waits(int pid)
{
	long call = strtol(about(pid, NULL, "syscall"), NULL, 10);

	return call == SYS_wait4 || call == SYS_waitid || call == SYS_rt_sigsuspend;
}

/* Whether a program is connected to anything outside of Linux. Work may come from there, and nobody here would see it. */
/*
 * Into the file go the neighbours it has connected to, or its networks, if those are wanted who may send it something. 0
 * stands for anybody: the outside and the router may lead to any neighbour, and a port takes datagrams from all of them.
 */
static int connected(int pid, FILE *peers, int senders)
{
	static const char *const lists[] = { "tcp", "tcp6", "udp", "udp6" };
	static char listens[0x10000];
	unsigned int net[32], mask[32], gateway, remote, status, port;
	char path[64], address[33];
	int own = 0, yes = 0, served, i;
	FILE *file;

	snprintf(path, sizeof(path), "/proc/%d/net/route", pid);
	file = fopen(path, "re");
	if (!file || fscanf(file, "%*[^\n]") < 0)
		return 1;
	while (own < 32 && fscanf(file, "%*s %x %x %*s %*s %*s %*s %x%*[^\n]", &net[own], &gateway, &mask[own]) == 3)
		if (!gateway && mask[own]) {
			if (senders)
				fprintf(peers, "%X ", net[own]);
			own++;
		}
	fclose(file);
	memset(listens, 0, sizeof(listens));
	for (int list = 0; list < 4; list++) {
		snprintf(path, sizeof(path), "/proc/%d/net/%s", pid, lists[list]);
		file = fopen(path, "re");
		if (!file)
			continue;
		if (fscanf(file, "%*[^\n]") < 0)
			yes = 1;
		while (fscanf(file, " %*[^:]: %*[^:]:%x %32[0-9A-F]:%*s %x%*[^\n]", &port, address, &status) == 3) {
			/* 10 waits for connections, and these come first. 7 takes datagrams. From 32768 on are the ports of clients. */
			served = port < 0x8000 || listens[port];
			if (status == 10)
				listens[port] = 1;
			if (status == 7 && served && senders)
				fputs("0 ", peers);
			/* 1 is an open connection, 8 can only send. Containers have no IPv6, what is left there is IPv4 in its clothes. */
			if ((status != 1 && status != 8) || (address[8] && strncmp(address, "0000000000000000FFFF0000", 24)))
				continue;
			remote = strtoul(address + strlen(address) - 8, NULL, 16);
			if ((remote & 0xFF) == 127)
				continue;
			for (i = 0; i < own && (remote & mask[i]) != net[i]; i++)
				;
			yes |= status == 1 && i == own;
			if (peers && (senders ? remote >> 24 == 1 : !served))
				fprintf(peers, "%X ", i == own || remote >> 24 == 1 ? 0 : remote); /* the router has .1 */
		}
		fclose(file);
	}
	return yes;
}

/* The same about the connections that are over by now: whether there was none in the last 10 s. */
static int apart(const char *addresses)
{
	char text[256];
	FILE *file;

	snprintf(text, sizeof(text), "echo apart %s | /etc/geckon-ctl", addresses);
	file = popen(text, "re");
	return file && fgets(text, sizeof(text), file) && !strcmp(text, "yes\n");
}

/*
 * Those that hear a request to stop finish their work, and for that they may need one that does not hear: a worker hands
 * over its last result. Docker would let that one live for 10 s. So it waits until the others have ended, and when they have
 * left it something to do, it gets all its time.
 *
 * /run/leaving/PID: the container with this first program has been asked to stop, or has ended less than 10 s ago. Inside is
 * where it was connected to, and then what every container had got over the network by that moment. If nobody has to wait for
 * it, the file is read-only.
 */
#define LEAVING "/run/leaving/%d"
#define TASKS "/run/docker/containerd/daemon/io.containerd.runtime.v2.task/moby/"

static int first(const char *id)
{
	char path[200];
	int pid = 0;
	FILE *file;

	snprintf(path, sizeof(path), TASKS "%.64s/init.pid", id);
	file = fopen(path, "re");
	if (file && fscanf(file, "%d", &pid) != 1)
		pid = 0;
	if (file)
		fclose(file);
	return pid;
}

/*
 * The connections it has accepted, and the bytes. A packet that only confirms or closes a connection has 52 of them, and
 * these do not count: when somebody ends, all its connections are closed, and nobody has anything to do about that.
 */
static void traffic(int pid, long long *accepted, long long *bytes)
{
	long long packets = 0;
	char path[64], line[4096];
	FILE *file;

	*accepted = *bytes = -1;
	for (int i = 0; i < 2; i++) {
		snprintf(path, sizeof(path), "/proc/%d/net/%s", pid, i ? "netstat" : "snmp");
		file = fopen(path, "re");
		while (file && fgets(line, sizeof(line), file)) {
			sscanf(line, "Ip: %*d %*d %lld", &packets);
			sscanf(line, "Tcp: %*d %*d %*d %*d %*d %lld", accepted);
			sscanf(line, "IpExt: %*d %*d %*d %*d %*d %*d %lld", bytes);
		}
		if (file)
			fclose(file);
	}
	*bytes -= 52 * packets;
}

/* Whether it lives in the network of Linux itself. That one has the traffic of all, and leads to all. */
static int everywhere(int pid)
{
	struct stat ours, its;
	char path[48];

	snprintf(path, sizeof(path), "/proc/%d/ns/net", pid);
	return stat(path, &its) || stat("/proc/self/ns/net", &ours) || its.st_ino == ours.st_ino;
}

static int leave(char *ids)
{
	struct pollfd end = { .events = POLLIN };
	char path[48], fresh[48], *all = NULL;
	long long accepted, bytes;
	struct dirent *entry;
	int pid, fine = 1;
	size_t size;
	FILE *file = open_memstream(&all, &size);
	DIR *folder = opendir(TASKS);

	mkdir("/run/leaving", 0700);
	while (folder && (entry = readdir(folder))) {
		pid = first(entry->d_name);
		if (!pid || everywhere(pid))
			continue;
		traffic(pid, &accepted, &bytes);
		fprintf(file, "%s %lld %lld\n", entry->d_name, accepted, bytes);
	}
	if (folder)
		closedir(folder);
	fclose(file);
	for (char *id = strtok(ids, " \n"); id; id = strtok(NULL, " \n")) {
		pid = first(id);
		snprintf(path, sizeof(path), LEAVING, pid);
		snprintf(fresh, sizeof(fresh), LEAVING ".new", pid);
		file = pid ? fopen(fresh, "we") : NULL;
		if (file) {
			fputs(" ", file);
			if (connected(pid, file, 0) || everywhere(pid))
				fputs("0 ", file);
			fprintf(file, "\n%s", all);
		}
		if (!file || fclose(file) || rename(fresh, path)) {
			fine = 0;
			continue;
		}
		if (fork())
			continue;
		syscall(SYS_close_range, 0, ~0U, 0); /* nobody must wait for this process */
		end.fd = syscall(SYS_pidfd_open, pid, 0);
		poll(&end, 1, end.fd < 0 ? 0 : -1);
		sleep(10);
		unlink(path);
		_exit(0);
	}
	free(all);
	return fine;
}

/* Whether one of these addresses is its own or its network's. */
static int reached(int pid, const char *addresses)
{
	int yes = strstr(addresses, " 0 ") != NULL;
	char path[64], line[128], own[16];
	unsigned int part[4];
	FILE *file;

	snprintf(path, sizeof(path), "/proc/%d/net/fib_trie", pid);
	file = fopen(path, "re");
	if (!file)
		return 1;
	while (!yes && fgets(line, sizeof(line), file)) {
		if (sscanf(line, " |-- %u.%u.%u.%u", &part[0], &part[1], &part[2], &part[3]) != 4)
			continue;
		snprintf(own, sizeof(own), " %X ", part[0] | part[1] << 8 | part[2] << 16 | part[3] << 24);
		yes = strstr(addresses, own) != NULL;
	}
	fclose(file);
	return yes;
}

/*
 * Whether a neighbour that stays may have handed over what the others have left there, as a queue does: it is in the same
 * network and has got something itself.
 */
static int fed(int pid)
{
	long long accepted, bytes, accepted_then, bytes_then;
	char path[48], name[65], *networks = NULL;
	int other, yes;
	size_t size;
	FILE *file = open_memstream(&networks, &size);

	fputs(" ", file);
	yes = connected(pid, file, 1);
	fclose(file);
	snprintf(path, sizeof(path), LEAVING, pid);
	file = fopen(path, "re");
	yes |= !file || fscanf(file, "%*[^\n]") < 0 || strstr(networks, " 0 "); /* 0 may be somebody who has ended by now */
	while (!yes && fscanf(file, "%64s %lld %lld", name, &accepted_then, &bytes_then) == 3) {
		other = first(name);
		traffic(other, &accepted, &bytes);
		snprintf(path, sizeof(path), LEAVING, other);
		yes = other && access(path, F_OK) && (accepted != accepted_then || bytes != bytes_then) && reached(other, networks);
	}
	if (file)
		fclose(file);
	free(networks);
	return yes;
}

/* 0: there are none. Above 0: so many are still finishing. -1: they have ended. -2: this one may have work from them. */
static int others(const char *id, int pid)
{
	long long accepted, bytes, accepted_then, bytes_then;
	int other, known, moved = 0, ended = 0, alive = 0;
	char path[48], name[65], *end, *addresses = NULL;
	DIR *folder = opendir("/run/leaving");
	struct dirent *entry;
	struct stat about;
	size_t size = 0;
	FILE *file;

	traffic(pid, &accepted, &bytes);
	while (folder && alive >= 0 && (entry = readdir(folder))) {
		other = strtol(entry->d_name, &end, 10);
		snprintf(path, sizeof(path), LEAVING, other);
		file = *end || other == pid ? NULL : fopen(path, "re");
		if (!file)
			continue;
		if (fstat(fileno(file), &about) || about.st_mode & 0200) {
			known = 0;
			if (getline(&addresses, &size, file) > 0)
				while (!known && fscanf(file, "%64s %lld %lld", name, &accepted_then, &bytes_then) == 3)
					known = !strcmp(name, id);
			if (!known || accepted < 0 || accepted_then != accepted || (bytes_then != bytes && reached(pid, addresses)))
				alive = -2;
			else if (!kill(other, 0))
				alive++;
			else
				ended = 1;
			moved |= known && bytes_then != bytes;
		}
		fclose(file);
	}
	if (folder)
		closedir(folder);
	free(addresses);
	/* What the others have sent over connections that it has opened itself, are answers and the farewell of a database. */
	return alive || !ended ? alive : moved && fed(pid) ? -2 : -1;
}

/* A short look may take the delays of an overloaded Mac for work, so the second one is long. */
static int occupied(const char *id, struct pollfd *ends)
{
	return working(id, ends, 100) && working(id, ends, 1000);
}

/* Waits until the others have ended. Tells whether this one may still have something to do. */
static int needed(const char *id, int pid, struct pollfd *ends)
{
	int found, calm = 0;

	while ((found = others(id, pid)) > 0 || (found == -1 && !calm)) {
		calm = found < 0;
		if (calm ? occupied(id, ends) : over(ends, found < 10 ? found * 20 : 200)) /* each look at many takes longer */
			return 1;
	}
	return found < -1;
}

/* Whether the others have to wait for it. */
static void mark(int pid, int wait)
{
	char path[48];

	snprintf(path, sizeof(path), LEAVING, pid);
	chmod(path, wait ? 0600 : 0400);
}

/*
 * The kernel throws a signal away if the first program of a container has no handler for it (sig_ignored). That is what
 * becomes of a request to stop in Python or sh. Node does have a handler, but it works only once (SA_RESETHAND), and all it
 * does is to send the signal to itself again, to die of it. This one comes when the handler is gone, and the kernel does
 * not let it act on the first program. Either way nobody inside knows about the request, and in 10 s Docker kills the
 * container. We ask the kernel what it has done with the signal and kill at once. That is the same as if Docker had been
 * asked earlier, provided that the container has already lived for these 10 s, nothing has come into it from the outside
 * since then (REST is what is left of them, in ms), and it is not busy or in touch with the outside. A script that waits
 * for another program gets a minute: it may be filling a new database, and half of it would be worse than nothing.
 *
 * Whoever has done anything else is left alone, even if the signal is lost in the end. uvicorn finishes its work, restores
 * the default action, sends the signal to itself, and when that fails it still exits by itself, with all that Python does
 * then. A supervisor may have told its children to stop.
 */
static int stop(const char *line, int mac)
{
	struct pollfd ends[2] = { { .fd = mac, .events = POLLIN }, { .events = POLLIN } };
	int pid, number, count, lost[64], heard[64], once, refused, told, script;
	char id[65], *ignored, thrown[64], taken[64], text[96], addresses[200] = "";
	long long answered;
	long rest, start = 0;

	if (sscanf(line, "%64s %d %d %ld %199[0-9./ ]", id, &pid, &number, &rest, addresses) < 4 ||
			!strstr(about(pid, NULL, "cgroup"), id))
		return 0;
	signal(SIGIO, ring);
	mount("tracefs", "/sys/kernel/tracing", "tracefs", 0, NULL); /* unless it is there already */
	ends[1].fd = syscall(SYS_pidfd_open, pid, 0);
	snprintf(thrown, sizeof(thrown), "sig==%d && pid==%d && result==1", number, pid);
	snprintf(taken, sizeof(taken), "sig==%d && pid==%d && result!=1", number, pid);
	snprintf(text, sizeof(text), "sig==%d && sa_handler!=0 && sa_flags&0x80000000", number);
	once = counter("signal_deliver", text, pid, -1);
	snprintf(text, sizeof(text), "sig==%d && sa_handler==0", number);
	refused = counter("signal_deliver", text, pid, -1);
	snprintf(text, sizeof(text), "pid!=%d", pid);
	told = counter("signal_generate", text, pid, -1);
	for (count = 0; count < 64; count++) {
		lost[count] = counter("signal_generate", thrown, -1, count);
		heard[count] = counter("signal_generate", taken, -1, count);
		if (lost[count] < 0 || heard[count] < 0)
			break;
	}
	if (ends[1].fd < 0 || once < 0 || refused < 0 || told < 0 || !count || write(mac, "ok\n", 3) != 3)
		exit(1);
	if (mac == STDOUT_FILENO) { /* geckon-stop goes on when nobody holds its pipe any more */
		close(mac);
		ends[0].fd = -1;
	}
	rest += milliseconds(CLOCK_MONOTONIC);
	script = waits(pid);
	/* The order matters: a signal that comes after the one it has heard may get lost, and it is still stopping. */
	while (!(happened(&once, 1) && happened(&refused, 1)) && !(happened(lost, count) && !happened(heard, count)))
		if (poll(ends, 2, 100) > 0)
			exit(0);
	answered = happened(heard, count);
	sscanf(state(pid, NULL), "%*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %*s %ld", &start);
	start = start * 10 + (waits(pid) || script ? 60000 : 10000) - milliseconds(CLOCK_BOOTTIME);
	rest -= milliseconds(CLOCK_MONOTONIC);
	if (over(ends, (rest > start ? rest : start) - 100))
		exit(0);
	if (occupied(id, ends))
		exit(0);
	/*
	 * One that ignores the signal on purpose (SigIgn), or is stopped, may have its reasons. And one that was only starting
	 * may have set its handler since then, and heard the same request again. All this once more after the others.
	 */
	for (int alone = 0;; alone = 1) {
		ignored = strstr(about(pid, NULL, "status"), "SigIgn:");
		if (!ignored || strtoull(ignored + 7, NULL, 16) >> (number - 1) & 1 || strchr("Tt", *state(pid, NULL)) ||
				happened(&told, 1) || happened(heard, count) != answered || connected(pid, NULL, 0) || !apart(addresses))
			break;
		if (alone) {
			syscall(SYS_pidfd_send_signal, ends[1].fd, SIGKILL, NULL, 0);
			exit(0);
		}
		mark(pid, 0);
		if (needed(id, pid, ends))
			break;
	}
	mark(pid, 1);
	exit(0);
}

static void serve(int mac)
{
	const struct sched_param first = { .sched_priority = 1 };
	FILE *input = fdopen(mac, "r");
	char *line = NULL;
	size_t size = 0;

	/* Ahead of whatever the containers are busy with, and never itself on the disk. */
	sched_setscheduler(0, SCHED_FIFO, &first);
	mlockall(MCL_CURRENT | MCL_FUTURE);
	while (input && getline(&line, &size, input) > 0) {
		int fine = 1;

		if ((!strcmp(line, "list\n") && tell(mac, list, NULL)) || (!strncmp(line, "config ", 7) && tell(mac, config, line + 7)))
			continue;
		if (!strncmp(line, "wake ", 5))
			fine = wake(line + 5);
		else if (!strcmp(line, "changed\n"))
			changed(input);
		else if (!strcmp(line, "flush\n"))
			write_out();
		else if (!strncmp(line, "fill ", 5))
			fine = fill(line + 5);
		else if (!strncmp(line, "logs ", 5))
			fine = logs(line + 5, mac);
		else if (!strncmp(line, "debug ", 6))
			fine = debug(line + 6, mac);
		else if (!strncmp(line, "leave ", 6))
			fine = leave(line + 6);
		else if (!strncmp(line, "stop ", 5))
			fine = stop(line + 5, mac);
		else
			fine = 0;
		if (write(mac, fine ? "ok\n" : "no\n", 3) != 3)
			break;
	}
	exit(0);
}

int main(int count, char **list)
{
	struct sockaddr_vm address = { .svm_family = AF_VSOCK, .svm_cid = VMADDR_CID_ANY };
	int listener = socket(AF_VSOCK, SOCK_STREAM | SOCK_CLOEXEC, 0), mac;

	if (count == 3) /* all of Linux is stopping, see geckon-stop */
		return *list[1] == 'l' ? !leave(list[2]) : !stop(list[2], STDOUT_FILENO);
	if (count != 2)
		return 2;
	address.svm_port = atoi(list[1]);
	signal(SIGCHLD, SIG_IGN); /* nobody asks how they ended */
	if (bind(listener, (void *)&address, sizeof(address)) || listen(listener, 128))
		return 1;
	for (;;) {
		mac = accept4(listener, NULL, NULL, SOCK_CLOEXEC);
		if (mac < 0) {
			usleep(10000);
			continue;
		}
		if (!fork()) {
			close(listener);
			serve(mac);
		}
		close(mac);
	}
}
