/* SPDX-License-Identifier: MIT
 * Test helper: LD_PRELOAD into the app, whose engine runs in its own process,
 * to make every write to the device a little slow, so the screenshots can
 * catch the work in progress. Only the program called "xfdefrag-gui" is
 * slowed down (not the webview's processes).
 *   cc -shared -fPIC -O2 -o slow_writes.so slow_writes.c -ldl
 *   XFDEFRAG_SLOW_US=3000 LD_PRELOAD=$PWD/slow_writes.so ...
 * While the file named by XFDEFRAG_SLOW_FILE exists, each write waits 200 ms
 * instead: the test creates it just before pressing Stop, so that the
 * "stopping" screen lasts long enough to be seen. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int slow = -1;

static void wait_a_bit(void)
{
	if (slow < 0) {
		char exe[256] = "";
		ssize_t n = readlink("/proc/self/exe", exe, sizeof exe - 1);
		const char *b = n > 0 ? strrchr(exe, '/') : NULL;
		const char *us = getenv("XFDEFRAG_SLOW_US");
		slow = (b && !strcmp(b + 1, "xfdefrag-gui") && us) ? atoi(us) : 0;
	}
	if (slow <= 0)
		return;
	const char *f = getenv("XFDEFRAG_SLOW_FILE");
	usleep(f && access(f, F_OK) == 0 ? 200000 : (useconds_t)slow);
}

ssize_t pwrite(int fd, const void *buf, size_t n, off_t off)
{
	static ssize_t (*real)(int, const void *, size_t, off_t);
	if (!real)
		real = (ssize_t (*)(int, const void *, size_t, off_t))dlsym(RTLD_NEXT, "pwrite");
	wait_a_bit();
	return real(fd, buf, n, off);
}

ssize_t pwrite64(int fd, const void *buf, size_t n, off_t off)
{
	return pwrite(fd, buf, n, off);
}
