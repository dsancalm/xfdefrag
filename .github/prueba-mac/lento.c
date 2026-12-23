/* macOS: hace lentas las escrituras (como gui/tests/slow_writes.c en Linux). DYLD_INSERT_LIBRARIES. */
#include <stdlib.h>
#include <unistd.h>
static ssize_t lento(int fd, const void *b, size_t n, off_t o) {
    const char *us = getenv("XFDEFRAG_SLOW_US");
    if (us) usleep(atoi(us));
    return pwrite(fd, b, n, o);
}
__attribute__((used, section("__DATA,__interpose"))) static struct { const void *a, *b; } tabla[] = {{lento, pwrite}};
