/* SPDX-License-Identifier: MIT
 *
 * Small helpers: messages, allocation, text, checksums.
 */
#include "xfdefrag.h"

#include <ctype.h>
#include <errno.h>
#include <stdarg.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

int g_verbose;
bool g_quiet;
volatile sig_atomic_t g_stop;
volatile int g_ui_live;
char g_abort_msg[512] = "\nAborted. Your files are intact; run 'xfdefrag recover' on the "
			"drive to tidy up\nthe unfinished step (xfdefrag also does this "
			"by itself the next time).\n";

static const char *code_next, *code_scope;

void errcode(const char *code)
{
	code_next = code;
}

const char *errcode_scope(const char *code)
{
	const char *prev = code_scope;
	code_scope = code;
	return prev;
}

static void vout(FILE *f, const char *prefix, const char *fmt, va_list ap)
{
	if (ui_live_active())
		ui_clear_region();
	if (prefix)
		fputs(prefix, f);
	vfprintf(f, fmt, ap);
	fflush(f);
}

/* With --json, stdout carries only JSON: text for people goes to stderr. */
void msg(const char *fmt, ...)
{
	va_list ap;
	if (g_quiet)
		return;
	va_start(ap, fmt);
	vout(g_json ? stderr : stdout, NULL, fmt, ap);
	va_end(ap);
}

void vmsg(const char *fmt, ...)
{
	va_list ap;
	if (!g_verbose || g_quiet)
		return;
	va_start(ap, fmt);
	vout(g_json ? stderr : stdout, NULL, fmt, ap);
	va_end(ap);
}

void warnmsg(const char *fmt, ...)
{
	va_list ap;
	const char *code = code_next ? code_next : "warning";
	code_next = NULL;
	va_start(ap, fmt);
	vout(stderr, "warning: ", fmt, ap);
	va_end(ap);
	if (g_json) {
		va_start(ap, fmt);
		json_message("warning", code, fmt, ap);
		va_end(ap);
	}
}

void errmsg(const char *fmt, ...)
{
	va_list ap;
	const char *code = code_next ? code_next : code_scope ? code_scope : "error";
	code_next = NULL;
	va_start(ap, fmt);
	vout(stderr, "error: ", fmt, ap);
	va_end(ap);
	if (g_json) {
		va_start(ap, fmt);
		json_message("error", code, fmt, ap);
		va_end(ap);
	}
}

static void oom(void)
{
	fputs("error: out of memory\n", stderr);
	exit(1);
}

void *xmalloc(size_t n)
{
	void *p = malloc(n ? n : 1);
	if (!p)
		oom();
	return p;
}

void *xcalloc(size_t n, size_t m)
{
	void *p = calloc(n ? n : 1, m ? m : 1);
	if (!p)
		oom();
	return p;
}

void *xrealloc(void *p, size_t n)
{
	p = realloc(p, n ? n : 1);
	if (!p)
		oom();
	return p;
}

char *xstrdup(const char *s)
{
	char *p = strdup(s ? s : "");
	if (!p)
		oom();
	return p;
}

void *xmalloc_aligned(size_t n)
{
	void *p = NULL;
	if (posix_memalign(&p, 4096, n ? n : 1) != 0)
		oom();
	return p;
}

const char *human_size(uint64_t b, char buf[32])
{
	static const char *u[] = { "B", "KiB", "MiB", "GiB", "TiB" };
	double x = (double)b;
	int i = 0;
	while (x >= 999.5 && i < 4) { /* "1.00 MiB" rather than "1024 KiB" */
		x /= 1024.0;
		i++;
	}
	if (i == 0)
		snprintf(buf, 32, "%llu B", (unsigned long long)b);
	else
		snprintf(buf, 32, "%.*f %s", x < 10 ? 2 : x < 100 ? 1 : 0, x, u[i]);
	return buf;
}

/* Names and labels come from the volume and are untrusted: replace C0/C1
 * control characters so they cannot inject terminal escape sequences. */
void sanitize_display(char *s)
{
	for (unsigned char *p = (unsigned char *)s; *p; p++) {
		if (*p < 0x20 || *p == 0x7F) {
			*p = '?';
		} else if (*p == 0xC2 && p[1] >= 0x80 && p[1] <= 0x9F) {
			p[0] = '?'; /* U+0080..U+009F (C1 controls, e.g. CSI) */
			p[1] = '?';
			p++;
		}
	}
}

size_t utf16_to_utf8(const uint16_t *in, size_t n, char *out, size_t outsz)
{
	size_t o = 0;
	for (size_t i = 0; i < n; i++) {
		uint32_t c = in[i];
		if (c >= 0xD800 && c < 0xDC00 && i + 1 < n && in[i + 1] >= 0xDC00 &&
		    in[i + 1] < 0xE000) {
			c = 0x10000 + ((c - 0xD800) << 10) + (in[i + 1] - 0xDC00);
			i++;
		} else if (c >= 0xD800 && c < 0xE000) {
			c = 0xFFFD;
		}
		char tmp[4];
		size_t k;
		if (c < 0x80) {
			tmp[0] = (char)c;
			k = 1;
		} else if (c < 0x800) {
			tmp[0] = (char)(0xC0 | c >> 6);
			tmp[1] = (char)(0x80 | (c & 0x3F));
			k = 2;
		} else if (c < 0x10000) {
			tmp[0] = (char)(0xE0 | c >> 12);
			tmp[1] = (char)(0x80 | ((c >> 6) & 0x3F));
			tmp[2] = (char)(0x80 | (c & 0x3F));
			k = 3;
		} else {
			tmp[0] = (char)(0xF0 | c >> 18);
			tmp[1] = (char)(0x80 | ((c >> 12) & 0x3F));
			tmp[2] = (char)(0x80 | ((c >> 6) & 0x3F));
			tmp[3] = (char)(0x80 | (c & 0x3F));
			k = 4;
		}
		if (o + k + 1 > outsz)
			break;
		memcpy(out + o, tmp, k);
		o += k;
	}
	if (outsz)
		out[o < outsz ? o : outsz - 1] = 0;
	return o;
}

size_t utf8_to_utf16(const char *s, uint16_t *out, size_t outmax)
{
	const unsigned char *p = (const unsigned char *)s;
	size_t o = 0;
	while (*p) {
		uint32_t c;
		int extra;
		if (*p < 0x80) {
			c = *p;
			extra = 0;
		} else if ((*p & 0xE0) == 0xC0) {
			c = *p & 0x1F;
			extra = 1;
		} else if ((*p & 0xF0) == 0xE0) {
			c = *p & 0x0F;
			extra = 2;
		} else if ((*p & 0xF8) == 0xF0) {
			c = *p & 0x07;
			extra = 3;
		} else {
			return 0;
		}
		p++;
		for (int i = 0; i < extra; i++, p++) {
			if ((*p & 0xC0) != 0x80)
				return 0;
			c = c << 6 | (*p & 0x3F);
		}
		/* overlong forms, UTF-16 surrogates and values past U+10FFFF */
		static const uint32_t min[4] = { 0, 0x80, 0x800, 0x10000 };
		if (c < min[extra] || (c >= 0xD800 && c <= 0xDFFF) || c > 0x10FFFF)
			return 0;
		if (c >= 0x10000) {
			if (o + 2 > outmax)
				return 0;
			c -= 0x10000;
			out[o++] = (uint16_t)(0xD800 + (c >> 10));
			out[o++] = (uint16_t)(0xDC00 + (c & 0x3FF));
		} else {
			if (o + 1 > outmax)
				return 0;
			out[o++] = (uint16_t)c;
		}
	}
	return o;
}

bool ask_yes_no(const char *prompt, bool def)
{
	char line[64];
	if (g_json || !isatty(STDIN_FILENO)) /* --json: stdin carries "stop" */
		return false;
	for (;;) {
		fprintf(stderr, "%s [%s] ", prompt, def ? "Y/n" : "y/N");
		fflush(stderr);
		if (!fgets(line, sizeof line, stdin))
			return false;
		char *p = line;
		while (*p == ' ' || *p == '\t')
			p++;
		if (*p == '\n' || *p == 0)
			return def;
		if (*p == 'y' || *p == 'Y')
			return true;
		if (*p == 'n' || *p == 'N')
			return false;
	}
}

uint32_t crc32_update(uint32_t crc, const void *buf, size_t len)
{
	static uint32_t table[256];
	static bool init;
	if (!init) {
		for (uint32_t i = 0; i < 256; i++) {
			uint32_t c = i;
			for (int k = 0; k < 8; k++)
				c = c & 1 ? 0xEDB88320u ^ (c >> 1) : c >> 1;
			table[i] = c;
		}
		init = true;
	}
	const uint8_t *p = buf;
	crc = ~crc;
	while (len--)
		crc = table[(crc ^ *p++) & 0xFF] ^ (crc >> 8);
	return ~crc;
}

/* Fast non-cryptographic 64-bit hash used to compare copied data. */
uint64_t hash64(const void *buf, size_t len, uint64_t h)
{
	const uint8_t *p = buf;
	const uint64_t m = 0x9E3779B97F4A7C15ULL;
	h ^= len * m;
	while (len >= 8) {
		uint64_t k;
		memcpy(&k, p, 8);
		h = (h ^ (k * m)) * 0xBF58476D1CE4E5B9ULL;
		h ^= h >> 31;
		p += 8;
		len -= 8;
	}
	while (len--)
		h = (h ^ *p++) * 0x94D049BB133111EBULL;
	h ^= h >> 29;
	return h;
}

double now_seconds(void)
{
	struct timespec ts;
	clock_gettime(CLOCK_MONOTONIC, &ts);
	return (double)ts.tv_sec + ts.tv_nsec / 1e9;
}

static int cmp_key(const void *a, const void *b)
{
	const sortkey_t *x = a, *y = b;
	if (x->k1 != y->k1)
		return x->k1 > y->k1 ? -1 : 1;
	if (x->k2 != y->k2)
		return x->k2 > y->k2 ? -1 : 1;
	return x->idx < y->idx ? -1 : x->idx > y->idx;
}

void sort_keys(sortkey_t *k, size_t n)
{
	qsort(k, n, sizeof *k, cmp_key);
}
