# SPDX-License-Identifier: MIT
# defragmenter for exFAT and FAT volumes
#
#   make                 build ./xfdefrag for this machine
#   make universal       macOS: build an arm64 + x86_64 binary
#   make check-unit      run the unit tests (no disk, no root)
#   make test            run the unit tests and the test suite (needs root on Linux)
#   make install         install to $(PREFIX)/bin (default /usr/local)

PREFIX  ?= /usr/local
CC      ?= cc
CFLAGS  ?= -O2 -g
LDLIBS  ?=
# Extra flags for 'make universal' (the Release workflow adds -Werror).
UNIVERSAL_EXTRA ?=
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
  TD_LDLIBS += -framework CoreFoundation -framework DiskArbitration -framework IOKit \
               -framework Security
  TD_CFLAGS += -mmacosx-version-min=10.13
else
  PLATFORM := src/platform_linux.c
endif

SRCS := $(filter-out src/platform_%.c,$(wildcard src/*.c)) $(PLATFORM)
OBJS := $(SRCS:.c=.o)

xfdefrag: $(OBJS)
	$(CC) $(TD_CFLAGS) $(CFLAGS) $(LDFLAGS) -o $@ $(OBJS) $(TD_LDLIBS) $(LDLIBS)

src/%.o: src/%.c src/xfdefrag.h
	$(CC) $(TD_CFLAGS) $(CFLAGS) -c -o $@ $<

universal: clean
	$(MAKE) CFLAGS="-O2 $(UNIVERSAL_EXTRA) -arch arm64 -arch x86_64" xfdefrag

# Unit tests of the pure modules: no disk, no root (tests/unit).
UNIT_SRCS := $(wildcard tests/unit/*.c)
UNIT_OBJS := $(filter-out src/main.o $(PLATFORM:.c=.o),$(OBJS)) # tests/unit/fake_plat.c instead

tests/unit/run: $(UNIT_SRCS) tests/unit/unit.h $(UNIT_OBJS)
	$(CC) $(TD_CFLAGS) $(CFLAGS) $(LDFLAGS) -o $@ $(UNIT_SRCS) $(UNIT_OBJS) $(TD_LDLIBS) $(LDLIBS)

check-unit: tests/unit/run
	tests/unit/run

test: xfdefrag check-unit
	python3 tests/run_tests.py

install: xfdefrag
	install -d $(DESTDIR)$(PREFIX)/bin
	install -m 755 xfdefrag $(DESTDIR)$(PREFIX)/bin/xfdefrag

clean:
	rm -f xfdefrag src/*.o tests/unit/run

.PHONY: universal check-unit test install clean
