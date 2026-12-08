CC      ?= gcc
CFLAGS  ?= -O2 -Wall -Wextra -Werror
LDFLAGS ?=

TARGET_ARCH := $(shell $(CC) -dumpmachine 2>/dev/null | cut -d- -f1)
ifeq ($(TARGET_ARCH),aarch64)
ARCH_CFLAGS := -march=armv8-a+crc
else
ARCH_CFLAGS :=
endif

PREFIX  ?= /usr
BINDIR  ?= $(PREFIX)/bin
LIBDIR  ?= /usr/lib/cz-kali

TERM_APP := cz-term
SPLASH_APP := cz-splash
SHIM := libcz_fb_lcd.so

.PHONY: all apps shim check install install-apps install-splash install-shim clean

all: shim apps

apps: $(TERM_APP) $(SPLASH_APP)

shim: $(SHIM)

$(SHIM): libcz_fb_lcd.c
	$(CC) -O2 -Wall -Wextra $(ARCH_CFLAGS) -shared -fPIC $(LDFLAGS) $< -o $@ -ldl

cz-term: cz-term.c flipper_term_fonts.h
	$(CC) $(CFLAGS) $(ARCH_CFLAGS) -I. $< -o $@ $(LDFLAGS) -lutil

cz-splash: cz-splash.c
	$(CC) $(CFLAGS) $(ARCH_CFLAGS) $< -o $@ $(LDFLAGS)

check: apps
	@set -e; \
	tmp=$$(mktemp); \
	trap 'rm -f "$$tmp"' EXIT; \
	for mode in live deck help; do \
		CZ_DUMP_MODE="$$mode" CZ_DUMP_PPM="$$tmp" "./$(TERM_APP)"; \
		test "$$(wc -c < "$$tmp")" -eq 163215; \
	done; \
	CZ_DUMP_MODE="live" CZ_DUMP_PPM="$$tmp" "./$(TERM_APP)" --80; \
	test "$$(wc -c < "$$tmp")" -eq 163215; \
	CZ_DUMP_PPM="$$tmp" "./$(SPLASH_APP)"; \
	test "$$(wc -c < "$$tmp")" -eq 163215; \
	echo "[OK] $(TERM_APP) and $(SPLASH_APP) rendered valid 320x170 PPM frames"

install: install-shim install-apps

install-shim: $(SHIM)
	install -d -m 755 "$(DESTDIR)$(LIBDIR)"
	install -m 755 $(SHIM) "$(DESTDIR)$(LIBDIR)/$(SHIM)"

install-splash: $(SPLASH_APP)
	install -d -m 755 "$(DESTDIR)$(BINDIR)"
	install -m 755 $(SPLASH_APP) "$(DESTDIR)$(BINDIR)/"

install-apps: $(TERM_APP) $(SPLASH_APP)
	install -d -m 755 "$(DESTDIR)$(BINDIR)" "$(DESTDIR)/usr/local/bin"
	install -m 755 $(TERM_APP) $(SPLASH_APP) "$(DESTDIR)$(BINDIR)/"
	ln -sfn cz-term "$(DESTDIR)$(BINDIR)/cz-flipper-term"
	for b in $(TERM_APP) cz-flipper-term; do \
		ln -sfn "../../bin/$$b" "$(DESTDIR)/usr/local/bin/$$b"; \
	done

clean:
	rm -f $(TERM_APP) $(SPLASH_APP) $(SHIM) *.o
