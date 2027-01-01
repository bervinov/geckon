// SPDX-License-Identifier: Apache-2.0
/*
 * Stands in front of runc, the program that containerd runs for everything it does to a container (see geckon-start).
 *
 * 1. Ordinary containers are made by crun. It does the same as runc, but it is a small program in C: docker exec takes 23 ms
 *    with it and 33 with runc, and every check of health is a docker exec. If crun cannot create a container, runc tries the
 *    same: nothing that runc can do is lost, and the reason comes in its words, which Docker and people know. Containers that
 *    see more of the machine than others stay with runc, see ordinary().
 * 2. A container belongs to the one that has created it. crun keeps a file named status about it, runc does not.
 * 3. A command that could not be started in a container of crun is not tried again, so we say the reason in the words of runc:
 *    Docker looks for them to tell the codes 126 and 127.
 * 4. geckon-helper thaws containers by itself, and Docker hears about it a moment later. The real runc would answer
 *    "container not paused", and Docker would take a running container for a paused one from then on.
 * 5. docker exec -i talks to its command without a carrier in between, see straight().
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define CRUN "/usr/bin/crun"
#define RUNC "/usr/bin/runc"
#define PIPE_ANONYMOUS _IO('W', 0x6d) /* kernel.patch, 22 */

static int file_of(const char *folder, const char *container, const char *file)
{
	char path[512];

	return snprintf(path, sizeof(path), "%s/%s/%s", folder, container, file) < (int)sizeof(path) && !access(path, F_OK);
}

/*
 * A container with processes, a network and memory of its own and without the right to do everything. For all others, a tenth of
 * a second faster is not worth a surprise. And crun 1.31 is known to give one: with a time namespace, which Docker 29 makes for
 * every container, it gives a container its own processes even if it was to see those of the machine (--pid host).
 */
static int ordinary(const char *folder)
{
	static char text[1 << 20];
	char path[512];
	int file, size = 0, got;

	snprintf(path, sizeof(path), "%s/config.json", folder);
	file = open(path, O_RDONLY | O_CLOEXEC);
	while (file >= 0 && size < (int)sizeof(text) - 1 && (got = read(file, text + size, sizeof(text) - 1 - size)) > 0)
		size += got;
	close(file);
	return size < (int)sizeof(text) - 1 && strstr(text, "{\"type\":\"pid\"}") && !strstr(text, "{\"type\":\"user\"") &&
	       !strstr(text, "\",\"path\":\"/") && !strstr(text, "\"CAP_SYS_ADMIN\"") && !strstr(text, "\"hooks\":{");
}

/* Runs crun with these arguments and waits for it. */
static int crun(char *const list[], int quiet)
{
	int status, null;
	pid_t child = fork();

	if (!child) {
		prctl(PR_SET_PDEATHSIG, SIGKILL); /* containerd that has lost patience ends only us */
		null = quiet ? open("/dev/null", O_RDWR) : -1;
		if (null >= 0) {
			dup2(null, 1);
			dup2(null, 2);
		}
		execv(CRUN, list);
		_exit(127);
	}
	return child > 0 && waitpid(child, &status, 0) == child && WIFEXITED(status) ? WEXITSTATUS(status) : 255;
}

/*
 * What crun has written about a command that it could not start, in the words of runc. Between the quotes there is a name and
 * after the last of them the reason. Everything is JSON already and stays JSON.
 */
static int in_words_of_runc(const char *said, char *line, int size)
{
	static const struct { const char *begin, *end, *runc; } reasons[] = {
		{ "executable file `", "` not found in $PATH", "exec: \\\"%.*s\\\": executable file not found in $PATH" },
		{ "executable file `", "` not found", "exec: \\\"%.*s\\\": stat %.*s: no such file or directory" },
		{ "the path `", "` is not a regular file", "exec: \\\"%.*s\\\": is a directory: permission denied" },
		{ "the path `", "` exists but it is not executable", "exec: \\\"%.*s\\\": permission denied" },
		{ "chdir to `", "`: No such file", "chdir to cwd (\\\"%.*s\\\") set in config.json failed: no such file or directory" },
		{ "chdir to `", "`: Not a directory", "chdir to cwd (\\\"%.*s\\\") set in config.json failed: not a directory" },
		{ "chdir to `", "`: Permission denied", "chdir to cwd (\\\"%.*s\\\") set in config.json failed: permission denied" },
	};
	const char *name, *end;
	int i, all;

	for (i = 0; i < (int)(sizeof(reasons) / sizeof(*reasons)); i++) {
		name = strstr(said, reasons[i].begin);
		end = name ? strstr(name += strlen(reasons[i].begin), reasons[i].end) : NULL;
		if (!end)
			continue;
		all = snprintf(line, size, "{\"level\":\"error\",\"msg\":\"exec failed: unable to start container process: ");
		all += snprintf(line + all, size - all, reasons[i].runc, (int)(end - name), name, (int)(end - name), name);
		if (all + 4 > size)
			break;
		return all + snprintf(line + all, size - all, "\"}\n");
	}
	return 0;
}

/* docker exec. All commands in one container share the log, and containerd reports its last line, so crun gets a log of its own. */
static int enter(char **list, char **log)
{
	char own[512], said[4096], line[8192], *shared = *log;
	int code, file, size, more;

	snprintf(own, sizeof(own), "%s.%d", shared, getpid());
	*log = own;
	code = crun(list, 0);
	file = open(own, O_RDONLY | O_CLOEXEC);
	size = file < 0 || !code ? 0 : read(file, said, sizeof(said) - 1);
	unlink(own);
	if (size <= 0)
		return code;
	said[size] = 0;
	more = in_words_of_runc(said, line, sizeof(line));
	file = open(shared, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
	if (file < 0 || write(file, said, size) != size || write(file, line, more) != more)
		perror(shared);
	return code;
}

/*
 * What dockerd says to the command. A command may open /dev/stdin when everything has been said and dockerd has left, and a pipe
 * with a name would keep it waiting for the next speaker. With this request to our kernel it behaves like one without a name.
 */
static int from_dockerd(const char *path)
{
	int try[2], fd, i;

	if (pipe2(try, O_CLOEXEC) || ioctl(try[0], PIPE_ANONYMOUS))
		return -1;
	fd = open(path, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
	if (fd < 0)
		return -1;
	/* Copies a byte, if there is one, and takes nothing. 0: nothing was said, and nobody is there. */
	if (tee(fd, try[1], 1, SPLICE_F_NONBLOCK) && !ioctl(fd, PIPE_ANONYMOUS) && !fcntl(fd, F_SETFL, 0))
		return fd;
	/*
	 * Nobody: with an empty stdin dockerd leaves before we come, and only the shim will know. Or dockerd is late. It has seen us by
	 * now and may speak at any moment, so somebody has to stay until the shim comes to listen.
	 */
	if (!fork()) {
		for (i = 0; i < 64; i++)
			if (i != fd)
				close(i);
		sleep(5);
		_exit(0);
	}
	return -1;
}

/*
 * Where dockerd listens. It opens its end before it tells anybody to begin, but if it has fallen since, an ordinary open() would wait
 * for it forever, and the container could not even be stopped. A pipe without a listener is left to the shim.
 */
static int to_dockerd(const char *path)
{
	int fd, i;

	for (i = 0; (fd = open(path, O_WRONLY | O_NONBLOCK | O_CLOEXEC)) < 0 && errno == ENXIO && i < 20; i++)
		usleep(1000);
	if (fd >= 0 && fcntl(fd, F_SETFL, 0)) {
		close(fd);
		return -1;
	}
	return fd;
}

/*
 * docker exec -i without a carrier. dockerd has made pipes with names, containerd-shim has made three more for the command, and it
 * carries every piece from one to another. It has to be woken up for each: a quarter of the way of a line to the command and back.
 * So the command gets the pipes of dockerd themselves. The shim opens them by name, but only after us, and finds /dev/null there:
 * nothing to carry, and it closes its ends at once. dockerd has its ends already, and in the end it removes whatever has the name.
 *
 * Not stderr: crun complains there about a command that it could not start, and Docker says that in its own words.
 * And only with stdin, that is while somebody is at the other end. If dockerd falls, these pipes break, and a command that was left
 * to work on its own (docker exec -d) would die at its first word.
 */
static void straight(char *const list[])
{
	const char *file = NULL, *end, *begin;
	char path[512], empty[sizeof(path) + 4];
	int i, fd, size, slashes = 0;
	struct stat about;

	for (; *list; list++) {
		if (!strcmp(*list, "--console-socket"))
			return;
		if (!strcmp(*list, "--pid-file"))
			file = list[1]; /* .../CONTAINER/COMMAND.pid, and the pipe is .../CONTAINER/COMMAND-stdin */
	}
	end = file ? strrchr(file, '.') : NULL;
	for (begin = end; begin && begin > file && (slashes += *begin == '/') < 2; begin--)
		;
	if (slashes < 2)
		return;
	for (i = 0; i < 2; i++) {
		size = snprintf(path, sizeof(path), "/run/docker/containerd%.*s-%s", (int)(end - begin), begin, i ? "stdout" : "stdin");
		if (size >= (int)sizeof(path) || lstat(path, &about) || !S_ISFIFO(about.st_mode))
			return;
		snprintf(empty, sizeof(empty), "%s.no", path);
		if (symlink("/dev/null", empty))
			return;
		fd = i ? to_dockerd(path) : from_dockerd(path);
		if (fd < 0 || rename(empty, path)) {
			unlink(empty);
			continue;
		}
		dup2(fd, i);
		close(fd);
	}
}

int main(int count, char **list)
{
	const char *root = "/run/runc", *command = "", *container = NULL;
	char **log = NULL, *forget[] = { list[0], "--root", NULL, "delete", "--force", NULL, NULL };
	int i, file;
	char path[128];

	for (i = 1; i < count && *command == 0; i++) {
		if (!strcmp(list[i], "--root") && i + 1 < count)
			root = list[++i];
		else if (!strcmp(list[i], "--log") && i + 1 < count)
			log = &list[++i];
		else if (!strcmp(list[i], "--log-format"))
			i++;
		else if (list[i][0] != '-')
			command = list[i];
	}
	if (!strcmp(command, "resume") && i < count) {
		snprintf(path, sizeof(path), "/sys/fs/cgroup/docker/%s/cgroup.freeze", list[count - 1]);
		file = open(path, O_WRONLY);
		if (file >= 0 && write(file, "0", 1) == 1)
			return 0;
	}
	if (!strcmp(command, "create")) {
		for (; i < count - 1 && strcmp(list[i], "--bundle"); i++)
			;
		/* The person has asked for runc, or crun has not been installed yet, see init. */
		if (!access("/run/engine/runc", F_OK) || access(CRUN, X_OK) || i >= count - 1 || !ordinary(list[i + 1]))
			goto runc;
		if (!crun(list, 0))
			return 0;
		forget[2] = (char *)root;
		forget[5] = list[count - 1];
		crun(forget, 1);
		goto runc;
	}
	if (!strcmp(command, "exec"))
		straight(list);
	for (; i < count && !container; i++)
		if (list[i][0] != '-' && file_of(root, list[i], "status"))
			container = list[i];
	if (container && log && !strcmp(command, "exec"))
		return enter(list, log);
	if (container)
		execv(CRUN, list);
runc:
	execv(RUNC, list);
	perror(RUNC);
	return 127;
}
