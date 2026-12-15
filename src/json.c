/* SPDX-License-Identifier: MIT
 *
 * --json: one JSON object per line on stdout (JSON Lines), for programs
 * such as the GUI.  Every object has "v" (format version) and "event".
 * Messages for people go to stderr meanwhile.
 *
 * Stopping: in this mode stdin is read in the background; the line "stop",
 * or stdin being closed, works like the first Ctrl-C (stop without leaving
 * anything half-moved).  If stdout cannot be written any more (its reader went
 * away, or any other write error), the run stops the same way instead of being
 * killed by SIGPIPE halfway through a step.
 */
#include "xfdefrag.h"

#include <errno.h>
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define JSON_VERSION 1

bool g_json;
int g_fd = -1;

static char *jb;
static size_t jn, jcap;
static bool jdead;

static void put(const char *s, size_t n)
{
	if (jn + n + 1 > jcap) {
		jcap = (jn + n + 1) * 2;
		jb = xrealloc(jb, jcap);
	}
	memcpy(jb + jn, s, n);
	jn += n;
}

static void puts_raw(const char *s)
{
	put(s, strlen(s));
}

/* A JSON string.  Invalid UTF-8 (names and labels come from the volume or
 * the command line) becomes U+FFFD, so that every line is valid JSON. */
static void put_string(const char *s)
{
	put("\"", 1);
	if (!s)
		s = "";
	const unsigned char *p = (const unsigned char *)s, *end = p + strlen(s);
	while (p < end) {
		const unsigned char *q = p;
		size_t n = utf8_decode(&q, end) & UTF8_INVALID ? 0 : (size_t)(q - p);
		if (n == 0) {
			puts_raw("\xEF\xBF\xBD");
			p++;
		} else if (*p == '"' || *p == '\\') {
			put("\\", 1);
			put((const char *)p++, 1);
		} else if (*p < 0x20 || *p == 0x7F) {
			char e[8];
			snprintf(e, sizeof e, "\\u%04x", *p++);
			puts_raw(e);
		} else {
			put((const char *)p, n);
			p += n;
		}
	}
	put("\"", 1);
}

static void key(const char *k)
{
	put(",", 1);
	put_string(k);
	put(":", 1);
}

void json_begin(const char *event)
{
	char h[32];
	jn = 0;
	snprintf(h, sizeof h, "{\"v\":%d,\"event\":", JSON_VERSION);
	puts_raw(h);
	put_string(event);
}

void json_str(const char *k, const char *val)
{
	key(k);
	put_string(val);
}

void json_u64(const char *k, uint64_t val)
{
	char t[32];
	key(k);
	snprintf(t, sizeof t, "%llu", (unsigned long long)val);
	puts_raw(t);
}

void json_num(const char *k, double val)
{
	char t[48];
	key(k);
	snprintf(t, sizeof t, "%.3f", val);
	puts_raw(t);
}

void json_bool(const char *k, bool val)
{
	key(k);
	puts_raw(val ? "true" : "false");
}

/* Write the line in one go (a non-blocking stdout is waited for).  On any
 * write error, such as nobody reading stdout any more (EPIPE), stop like after
 * Ctrl-C and write nothing more. */
void json_end(void)
{
	put("}\n", 2);
	if (jdead)
		return;
	for (size_t off = 0; off < jn;) {
		ssize_t r = write(STDOUT_FILENO, jb + off, jn - off);
		if (r < 0 && errno == EINTR)
			continue;
		if (r < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
			struct pollfd p = { .fd = STDOUT_FILENO, .events = POLLOUT };
			if (poll(&p, 1, -1) >= 0 || errno == EINTR)
				continue;
		}
		if (r <= 0) {
			if (r == 0 || errno != EPIPE) /* EPIPE: whoever would read this is gone */
				fprintf(stderr, "error: cannot write to stdout (%s); stopping\n",
					r == 0 ? "nothing written" : strerror(errno));
			jdead = true;
			if (!g_stop)
				g_stop = 1;
			return;
		}
		off += (size_t)r;
	}
}

void json_message(const char *event, const char *code, const char *fmt, va_list ap)
{
	char m[2048];
	vsnprintf(m, sizeof m, fmt, ap);
	size_t l = strlen(m);
	while (l && m[l - 1] == '\n')
		m[--l] = 0;
	json_begin(event);
	json_str("code", code);
	json_str("message", m);
	json_end();
}

static void *stdin_watch(void *arg)
{
	(void)arg;
	char line[256];
	size_t n = 0;
	for (;;) {
		char c;
		ssize_t r = read(STDIN_FILENO, &c, 1);
		if (r < 0 && errno == EINTR)
			continue;
		if (r < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
			struct pollfd p = { .fd = STDIN_FILENO, .events = POLLIN };
			poll(&p, 1, -1);
			continue;
		}
		if (r <= 0)
			break; /* closed: the GUI is gone */
		if (c != '\n') {
			if (n < sizeof line - 1)
				line[n++] = c;
			continue;
		}
		line[n] = 0;
		n = 0;
		if (!strcmp(line, "stop") || !strcmp(line, "stop\r"))
			break;
	}
	if (!g_stop)
		g_stop = 1;
	return NULL;
}

int json_start(void)
{
	g_json = true;
	signal(SIGPIPE, SIG_IGN);
	pthread_t t;
	if (pthread_create(&t, NULL, stdin_watch, NULL) != 0)
		return -1;
	pthread_detach(t);
	return 0;
}
