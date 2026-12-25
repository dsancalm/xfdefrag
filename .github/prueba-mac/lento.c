/* macOS: hace lentas las escrituras y las lecturas del disco. DYLD_INSERT_LIBRARIES. */
#include <stdlib.h>
#include <unistd.h>
static void espera(const char *v) { const char *us = getenv(v); if (us) usleep(atoi(us)); }
static ssize_t escribe(int fd, const void *b, size_t n, off_t o) { espera("XFDEFRAG_SLOW_US"); return pwrite(fd, b, n, o); }
static ssize_t lee(int fd, void *b, size_t n, off_t o) { espera("XFDEFRAG_SLOW_READ_US"); return pread(fd, b, n, o); }
__attribute__((used, section("__DATA,__interpose"))) static struct { const void *a, *b; } tabla[] = {{escribe, pwrite}, {lee, pread}};
