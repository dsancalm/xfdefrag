/* SPDX-License-Identifier: MIT
 * Test helper: LD_PRELOAD into the app (the engine runs in its process) to
 * make every write to the device a little slow, so the screenshots can
 * catch the work in progress. Only the program called "xfdefrag-gui" is
 * slowed down (not the webview's processes).
 *   cc -shared -fPIC -O2 -o slow_writes.so slow_writes.c -ldl
 *   XFDEFRAG_SLOW_US=3000 LD_PRELOAD=$PWD/slow_writes.so ...
 * While the file named by XFDEFRAG_SLOW_FILE exists, each write waits 400 ms
 * instead: the test creates it just before pressing Stop, so that the
 * "stopping" screen lasts long enough to be seen.
 * While the file named by XFDEFRAG_FAIL_FILE exists, they fail with EIO, as
 * on a drive that is failing. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int slow = -1;

/* 0, or -1 if the write must fail */
static int wait_a_bit(void)
{
	if (slow < 0) {
		char exe[256] = "";
		ssize_t n = readlink("/proc/self/exe", exe, sizeof exe - 1);
		const char *b = n > 0 ? strrchr(exe, '/') : NULL;
		const char *us = getenv("XFDEFRAG_SLOW_US");
		slow = (b && !strcmp(b + 1, "xfdefrag-gui") && us) ? atoi(us) : 0;
	}
	if (slow <= 0)
		return 0;
	const char *bad = getenv("XFDEFRAG_FAIL_FILE");
	if (bad && access(bad, F_OK) == 0) {
		errno = EIO;
		return -1;
	}
	const char *f = getenv("XFDEFRAG_SLOW_FILE");
	usleep(f && access(f, F_OK) == 0 ? 400000 : (useconds_t)slow);
	return 0;
}

ssize_t pwrite(int fd, const void *buf, size_t n, off_t off)
{
	static ssize_t (*real)(int, const void *, size_t, off_t);
	if (!real)
		real = (ssize_t (*)(int, const void *, size_t, off_t))dlsym(RTLD_NEXT, "pwrite");
	if (wait_a_bit() < 0)
		return -1;
	return real(fd, buf, n, off);
}

ssize_t pwrite64(int fd, const void *buf, size_t n, off_t off)
{
	return pwrite(fd, buf, n, off);
}
