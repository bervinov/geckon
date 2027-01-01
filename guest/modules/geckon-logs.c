// SPDX-License-Identifier: Apache-2.0
/*
 * Gives the Mac the whole log of a container, as dockerd does for a plain "docker logs NAME". dockerd sends every line on
 * its own, with a frame and a chunk of HTTP around it, and the docker command writes them out one by one, so a log of
 * 100 MB takes more than a second. Here neighbouring lines of one stream share a frame, as the format allows.
 *
 * geckon-logs ID	with the connection to the Mac as its output (see geckon-helper.c)
 *
 * Answers no unless the log is an ordinary json-file, else ok and then the body of the answer in chunks of HTTP. Takes
 * only lines that look exactly as dockerd writes them (see its jsonlogbytes.go). If one looks different, after a crash of
 * the Mac for instance, the rest comes from dockerd, whatever it makes of it.
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

#define FRAME (32 << 10) /* so much the docker command reads at a time */
#define TEXT (128 << 10) /* dockerd cuts long lines every 16 KB */

static char *row, text[TEXT], out[2 * TEXT + 8]; /* a line of the file, the same as a program wrote it, and the next chunk */
static size_t room, fill, frame; /* where the chunk ends so far, and where its last frame begins */
static size_t sent; /* how much of the log the Mac has or is about to get */
static int framed, last; /* streams have numbers, 1 is stdout and 2 is stderr; a terminal has neither streams nor frames */

/* If the Mac is gone, this ends the program. */
static void flush(void)
{
	if (fill) {
		printf("%zx\r\n", fill);
		fwrite(out, 1, fill, stdout);
		fputs("\r\n", stdout);
	}
	fill = last = 0;
}

/* Not more than TEXT at a time. */
static void add(int stream, const char *data, size_t length)
{
	uint32_t head[2] = { htonl((uint32_t)stream << 24) };

	if (fill + 8 + length > sizeof(out))
		flush();
	if (framed && (stream != last || fill - frame - 8 + length > FRAME)) {
		frame = fill;
		fill += 8;
		last = stream;
	}
	memcpy(out + fill, data, length);
	fill += length;
	sent += length;
	if (framed) {
		head[1] = htonl(fill - frame - 8);
		memcpy(out + frame, head, sizeof(head));
	}
	if (sent == length) { /* the first line goes at once, dockerd does not make it wait either */
		flush();
		fflush(stdout);
	}
}

/* How long the character is. 0 if JSON would write it in another way or if it is not UTF-8. */
static inline int character(const unsigned char *c)
{
	if (c[0] < 0x80)
		return c[0] >= ' ' && c[0] != '"' && c[0] != '\\';
	if (c[0] < 0xc2 || c[0] > 0xf4 || (c[1] & 0xc0) != 0x80)
		return 0;
	if (c[0] < 0xe0)
		return 2;
	if ((c[2] & 0xc0) != 0x80 || (c[0] == 0xe0 && c[1] < 0xa0) || (c[0] == 0xed && c[1] > 0x9f))
		return 0;
	if (c[0] < 0xf0)
		return 3;
	return (c[3] & 0xc0) != 0x80 || (c[0] == 0xf0 && c[1] < 0x90) || (c[0] == 0xf4 && c[1] > 0x8f) ? 0 : 4;
}

/* What comes after a backslash: n, r, ", \, u00XX, u2028, u2029 and ufffd. 0 if it is something else. */
static int unescape(const char *at, char *to)
{
	unsigned int code = 0;
	int i;

	to[0] = at[0] == 'n' ? '\n' : at[0] == 'r' ? '\r' : at[0];
	if (at[0] != 'u')
		return at[0] && strchr("nr\"\\", at[0]);
	for (i = 1; i < 5; i++) {
		if (!at[i] || !strchr("0123456789abcdef", at[i]))
			return 0;
		code = code * 16 + (at[i] <= '9' ? at[i] - '0' : at[i] - 'a' + 10);
	}
	to[0] = code < 0x80 ? code : 0xe0 | code >> 12;
	to[1] = 0x80 | (code >> 6 & 0x3f);
	to[2] = 0x80 | (code & 0x3f);
	return code < 0x80 ? 1 : code == 0x2028 || code == 0x2029 || code == 0xfffd ? 3 : 0;
}

/* Steps over WHAT. There is always so much room behind a line. */
#define SKIP(at, what) (memcmp(at, what, sizeof(what) - 1) ? 0 : ((at) += sizeof(what) - 1, 1))

/* {"log":"text\n","stream":"stdout","time":"2026-12-24T09:41:00.123456789Z"} */
static int line(const char *at)
{
	const char *from;
	char *to = text;
	int size, stream;

	if (!SKIP(at, "{\"log\":\""))
		return 0;
	for (;; to += size) {
		for (from = at; (size = character((const unsigned char *)at)); at += size)
			;
		memcpy(to, from, at - from);
		to += at - from;
		if (*at != '\\')
			break;
		size = unescape(at + 1, to);
		if (!size)
			return 0;
		at += at[1] == 'u' ? 6 : 2;
	}
	stream = SKIP(at, "\",\"stream\":\"stdout\",\"time\":\"") ? 1 : SKIP(at, "\",\"stream\":\"stderr\",\"time\":\"") ? 2 : 0;
	while (*at >= '-' && *at <= 'Z') /* digits, and - . : T Z between them */
		at++;
	if (!stream || !SKIP(at, "\"}\n"))
		return 0;
	add(stream, text, to - text);
	return 1;
}

/* All that follows what the Mac already has. */
static void rest(const char *id)
{
	struct sockaddr_un address = { .sun_family = AF_UNIX, .sun_path = "/run/docker.sock" };
	int docker = socket(AF_UNIX, SOCK_STREAM, 0);
	size_t old = sent, part, left;
	uint32_t head[2] = { htonl(1 << 24) };
	FILE *answer = fdopen(docker, "r");

	if (!answer || connect(docker, (void *)&address, sizeof(address)) ||
	    dprintf(docker, "GET /containers/%s/logs?stdout=1&stderr=1 HTTP/1.0\r\n\r\n", id) < 0 ||
	    getline(&row, &room, answer) < 0 || !strstr(row, " 200 "))
		exit(1); /* the Mac sees that the body has no end */
	while (getline(&row, &room, answer) > 2)
		;
	while (!framed || fread(head, sizeof(head), 1, answer) == 1) {
		left = framed ? ntohl(head[1]) : TEXT;
		for (; left; left -= part) {
			part = fread(text, 1, left < TEXT ? left : TEXT, answer);
			if (!part)
				return;
			if (old < part)
				add(ntohl(head[0]) >> 24, text + old, part - old);
			old -= old < part ? old : part;
		}
	}
}

/* Whether these words are in a file of the container. */
static int says(const char *name, const char *words)
{
	FILE *file = fopen(name, "r");

	return file && getline(&row, &room, file) > 0 && strstr(row, words);
}

int main(int count, char **list)
{
	static char buffer[1 << 20];
	char folder[128], name[128], *id = list[count - 1];
	FILE *log = NULL;
	struct stat now;
	ssize_t length;

	snprintf(folder, sizeof(folder), "/var/lib/docker/containers/%s", id);
	snprintf(name, sizeof(name), "%s-json.log", id);
	/* With max-size there would be more files, and other settings add something to every line. */
	if (!chdir(folder) && says("hostconfig.json", "\"LogConfig\":{\"Type\":\"json-file\",\"Config\":{}}"))
		log = fopen(name, "r");
	framed = says("config.v2.json", "\"Tty\":false");
	if (!log || fstat(fileno(log), &now) || (!framed && !says("config.v2.json", "\"Tty\":true")))
		return puts("no") < 0;
	puts("ok");
	setvbuf(log, buffer, _IOFBF, sizeof(buffer));
	row = realloc(row, room = TEXT + 64);
	/* What the container writes from now on does not count. */
	for (; now.st_size > 0 && (length = getline(&row, &room, log)) > 0; now.st_size -= length) {
		if (length > TEXT || !line(row)) {
			rest(id);
			break;
		}
	}
	flush();
	return fputs("0\r\n\r\n", stdout) < 0;
}
