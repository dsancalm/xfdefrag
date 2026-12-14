/* SPDX-License-Identifier: MIT
 *
 * --json: one JSON object per line on stdout (JSON Lines), for programs
 * such as the GUI.  Every object has "v" (format version) and "event".
 * Messages for people go to stderr meanwhile.
 *
 * Stopping: in this mode stdin is read in the background; the line "stop",
 * or stdin being closed, works like the first Ctrl-C (stop without leaving
 * anything half-moved).  If the reader of stdout goes away, the run stops the
 * same way instead of being killed by SIGPIPE halfway through a step.
 */
#include "xfdefrag.h"

#include <errno.h>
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

/* Length of the valid UTF-8 sequence at p (1-4), or 0 if invalid. */
static size_t utf8_len(const unsigned char *p)
{
	unsigned c = p[0];
	size_t n = c < 0x80 ? 1 : (c & 0xE0) == 0xC0 ? 2 : (c & 0xF0) == 0xE0 ? 3 :
		   (c & 0xF8) == 0xF0 ? 4 : 0;
	if (!n)
		return 0;
	uint32_t u = n == 1 ? c : n == 2 ? c & 0x1F : n == 3 ? c & 0x0F : c & 0x07;
	for (size_t i = 1; i < n; i++) {
		if ((p[i] & 0xC0) != 0x80)
			return 0;
		u = u << 6 | (p[i] & 0x3F);
	}
	static const uint32_t min[5] = { 0, 0, 0x80, 0x800, 0x10000 };
	if (u < min[n] || (u >= 0xD800 && u <= 0xDFFF) || u > 0x10FFFF)
		return 0;
	return n;
}

/* A JSON string.  Invalid UTF-8 (names and labels come from the volume or
 * the command line) becomes U+FFFD, so that every line is valid JSON. */
static void put_string(const char *s)
{
	put("\"", 1);
	for (const unsigned char *p = (const unsigned char *)(s ? s : ""); *p;) {
		size_t n = utf8_len(p);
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

/* Write the line in one go.  If nobody reads stdout any more (EPIPE), stop
 * like after Ctrl-C and write nothing more. */
void json_end(void)
{
	put("}\n", 2);
	if (jdead)
		return;
	for (size_t off = 0; off < jn;) {
		ssize_t r = write(STDOUT_FILENO, jb + off, jn - off);
		if (r < 0 && errno == EINTR)
			continue;
		if (r <= 0) {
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

void json_start(void)
{
	g_json = true;
	signal(SIGPIPE, SIG_IGN);
	pthread_t t;
	if (pthread_create(&t, NULL, stdin_watch, NULL) == 0)
		pthread_detach(t);
}
