# SPDX-License-Identifier: MIT
# defragmenter for exFAT and FAT volumes
#
#   make                 build ./xfdefrag for this machine
#   make universal       macOS: build an arm64 + x86_64 binary
#   make test            run the test suite (needs root on Linux)
#   make install         install to $(PREFIX)/bin (default /usr/local)

PREFIX  ?= /usr/local
CC      ?= cc
CFLAGS  ?= -O2 -g
LDLIBS  ?=
# Flags the code needs.  Kept apart from CFLAGS so that "make CFLAGS=..."
# (as 'make universal' does) cannot drop them: a variable given on the
# command line overrides every assignment to it in this file, += included.
TD_CFLAGS := -std=c11 -Wall -Wextra -Wshadow -Wno-unused-parameter \
             -D_FILE_OFFSET_BITS=64 -D_DEFAULT_SOURCE -D_DARWIN_C_SOURCE -D_GNU_SOURCE \
             -pthread
TD_LDLIBS :=

UNAME_S := $(shell uname -s)
ifeq ($(UNAME_S),Darwin)
  PLATFORM := src/platform_macos.c
  TD_LDLIBS += -framework CoreFoundation -framework DiskArbitration -framework IOKit
  TD_CFLAGS += -mmacosx-version-min=10.13
else
  PLATFORM := src/platform_linux.c
endif

SRCS := $(filter-out src/platform_%.c,$(wildcard src/*.c)) $(PLATFORM)
OBJS := $(SRCS:.c=.o)
UNIT_OBJS := $(filter-out src/main.o,$(OBJS))

xfdefrag: $(OBJS)
	$(CC) $(TD_CFLAGS) $(CFLAGS) $(LDFLAGS) -o $@ $(OBJS) $(TD_LDLIBS) $(LDLIBS)

src/%.o: src/%.c src/xfdefrag.h
	$(CC) $(TD_CFLAGS) $(CFLAGS) -c -o $@ $<

tests/unit_test: tests/unit_test.c $(UNIT_OBJS) src/xfdefrag.h
	$(CC) $(TD_CFLAGS) $(CFLAGS) $(LDFLAGS) -o $@ tests/unit_test.c $(UNIT_OBJS) $(TD_LDLIBS) $(LDLIBS)

tests/fuzz_probe: tests/fuzz_probe.c $(UNIT_OBJS) src/xfdefrag.h
	$(CC) $(TD_CFLAGS) -O1 -g -fsanitize=fuzzer,address,undefined $(LDFLAGS) -o $@ tests/fuzz_probe.c $(UNIT_OBJS) $(TD_LDLIBS) $(LDLIBS)

universal: clean
	$(MAKE) CFLAGS="-O2 -arch arm64 -arch x86_64" xfdefrag

test: xfdefrag
	python3 tests/run_tests.py

test-unit: xfdefrag tests/unit_test
	./tests/unit_test
	python3 tests/test_cli.py

fuzz: tests/fuzz_probe

install: xfdefrag
	install -d $(DESTDIR)$(PREFIX)/bin
	install -m 755 xfdefrag $(DESTDIR)$(PREFIX)/bin/xfdefrag
	install -d $(DESTDIR)$(PREFIX)/share/man/man1
	install -m 644 docs/xfdefrag.1 $(DESTDIR)$(PREFIX)/share/man/man1/xfdefrag.1
	install -d $(DESTDIR)$(PREFIX)/share/bash-completion/completions
	install -m 644 completions/xfdefrag.bash $(DESTDIR)$(PREFIX)/share/bash-completion/completions/xfdefrag
	install -d $(DESTDIR)$(PREFIX)/share/zsh/site-functions
	install -m 644 completions/_xfdefrag $(DESTDIR)$(PREFIX)/share/zsh/site-functions/_xfdefrag
	install -d $(DESTDIR)$(PREFIX)/share/fish/vendor_completions.d
	install -m 644 completions/xfdefrag.fish $(DESTDIR)$(PREFIX)/share/fish/vendor_completions.d/xfdefrag.fish

clean:
	rm -f xfdefrag src/*.o tests/unit_test tests/fuzz_probe

.PHONY: universal test test-unit fuzz install clean
