// SPDX-License-Identifier: Apache-2.0
/*
 * Passes connections from the Mac (vsock) on to dockerd, all of them in one process. With a socat
 * forked for each, a burst of connections was a burst of fork() and exit().
 *
 * After SIGTERM it takes no new connections and goes on with those it has: geckon-stop wants no more
 * commands from the Mac, but the answers to the earlier ones are still on their way.
 *
 * geckon-docker PORT SOCKET
 */
#define _GNU_SOURCE
#include <errno.h>
#include <linux/vm_sockets.h>
#include <signal.h>
#include <stdlib.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

struct side { /* pair[0] is the Mac, pair[1] is dockerd */
	struct side *other;
	int fd;
	int ended; /* nothing more will be passed on from here */
	unsigned int events; /* what epoll watches */
	char *rest, *unsent; /* has come from here, but the other side has no room for it yet */
	ssize_t length;
	int alarm; /* another descriptor of the Mac's socket, see join() */
};

static int listener, watcher;

static void end(struct side *from)
{
	from->ended = 1;
	free(from->rest);
	from->rest = NULL;
	shutdown(from->other->fd, SHUT_WR);
}

/*
 * What has come from here cannot be passed on. If nobody is left on the Mac, dockerd loses the connection, as it
 * would without us: otherwise a container whose output nobody reads reads no input either, and stays for good.
 * If it is dockerd that takes no more, its answer may still be on the way.
 */
static void fail(struct side *from)
{
	if (from > from->other)
		end(from->other);
	end(from);
}

/* Passes on what has come from this side: at most one buffer, so that the others get their turn. */
static void pass(struct side *from)
{
	static char buffer[64 * 1024];
	char *data = from->rest ? from->unsent : buffer;
	ssize_t length = from->rest ? from->length : read(from->fd, buffer, sizeof(buffer)), sent;

	if (length <= 0) {
		if (!length || (errno != EAGAIN && errno != EINTR))
			end(from);
		return;
	}
	sent = write(from->other->fd, data, length);
	if (sent < 0 && (errno == ENOBUFS || errno == ENOMEM))
		usleep(1000); /* This passes, while docker would take the end of the stream for the end of the output. */
	else if (sent < 0 && errno != EAGAIN && errno != EINTR)
		return fail(from);
	if (sent < 0)
		sent = 0;
	if (sent == length) {
		free(from->rest);
		from->rest = NULL;
		return;
	}
	if (!from->rest) {
		while (!(from->rest = malloc(length - sent)))
			usleep(1000);
		data = memcpy(from->rest, data + sent, length - sent);
		length -= sent;
		sent = 0;
	}
	from->unsent = data + sent;
	from->length = length - sent;
}

static void watch(struct side *side)
{
	unsigned int events = (side->ended || side->rest ? 0 : EPOLLIN) | (side->other->rest ? EPOLLOUT : 0);
	struct epoll_event event = { .events = events, .data.ptr = side };

	/* A side without events is taken off: otherwise epoll would keep reporting that it hung up. */
	if (events != side->events)
		epoll_ctl(watcher, !events ? EPOLL_CTL_DEL : side->events ? EPOLL_CTL_MOD : EPOLL_CTL_ADD, side->fd, &event);
	side->events = events;
}

static void join(const struct sockaddr_un *address)
{
	int mac = accept4(listener, NULL, NULL, SOCK_NONBLOCK | SOCK_CLOEXEC), docker;
	struct epoll_event event = { .events = EPOLLRDHUP | EPOLLET };
	struct side *pair;

	if (mac < 0) {
		/* No files or memory left: the connection stays in the queue, and epoll would report it at once. */
		if (errno != EAGAIN)
			usleep(10000);
		return;
	}
	/* Must not block: a dockerd that hangs would stop everybody else as well. */
	docker = socket(AF_UNIX, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
	pair = calloc(2, sizeof(*pair));
	if (docker < 0 || !pair || connect(docker, (void *)address, sizeof(*address)) < 0) {
		close(mac);
		close(docker);
		free(pair);
		return;
	}
	pair[0] = (struct side){ .other = &pair[1], .fd = mac };
	pair[1] = (struct side){ .other = &pair[0], .fd = docker };
	watch(&pair[0]);
	watch(&pair[1]);
	/*
	 * When the Mac resets the connection while input from it is still unread, epoll never says that there is room
	 * for output, so the write that would fail is not tried. EPOLLRDHUP does come, but it also stays on after the
	 * usual end of the input. Hence a second descriptor with EPOLLET: it tells of each change once.
	 */
	event.data.ptr = &pair[1];
	pair->alarm = dup(mac);
	epoll_ctl(watcher, EPOLL_CTL_ADD, pair->alarm, &event);
}

static void leave(int signal)
{
	(void)signal;
	if (listener >= 0)
		close(listener); /* epoll forgets it as well */
	listener = -1;
}

int main(int argc, char **argv)
{
	struct sockaddr_vm from = { .svm_family = AF_VSOCK, .svm_cid = VMADDR_CID_ANY };
	struct sockaddr_un to = { .sun_family = AF_UNIX };
	struct epoll_event event = { .events = EPOLLIN };
	struct rlimit files = { 1 << 20, 1 << 20 };
	/* What the Mac may send before we have read it. 256 KB, the usual, are gone before it learns that we have. */
	unsigned long long window = 2 << 20;

	if (argc != 3)
		return 2;
	from.svm_port = atoi(argv[1]);
	strncpy(to.sun_path, argv[2], sizeof(to.sun_path) - 1);
	signal(SIGPIPE, SIG_IGN);
	setrlimit(RLIMIT_NOFILE, &files);
	watcher = epoll_create1(EPOLL_CLOEXEC);
	listener = socket(AF_VSOCK, SOCK_STREAM | SOCK_NONBLOCK | SOCK_CLOEXEC, 0);
	setsockopt(listener, AF_VSOCK, SO_VM_SOCKETS_BUFFER_MAX_SIZE, &window, sizeof(window));
	setsockopt(listener, AF_VSOCK, SO_VM_SOCKETS_BUFFER_SIZE, &window, sizeof(window));
	if (bind(listener, (void *)&from, sizeof(from)) || listen(listener, 1024) || epoll_ctl(watcher, EPOLL_CTL_ADD, listener, &event))
		return 1;
	signal(SIGTERM, leave);
	for (;;) {
		struct side *side;

		if (epoll_wait(watcher, &event, 1, -1) < 1)
			continue;
		side = event.data.ptr;
		if (!side) {
			join(&to);
			continue;
		}
		if (event.events & EPOLLOUT)
			pass(side->other);
		if (event.events & ~EPOLLOUT && !side->ended && (!side->rest || event.events & EPOLLRDHUP))
			pass(side);
		if (side->ended && side->other->ended) {
			struct side *pair = side < side->other ? side : side->other;

			close(pair[0].alarm);
			close(pair[0].fd);
			close(pair[1].fd);
			free(pair);
			continue;
		}
		watch(side);
		watch(side->other);
	}
}
