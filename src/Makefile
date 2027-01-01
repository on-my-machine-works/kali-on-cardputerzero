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

SPLASH_APP := cz-splash
SHIMS := libcz_fb_lcd.so libcz_mtp_gate.so

.PHONY: all apps shim check install install-apps install-splash install-shim clean

all: shim apps

apps: $(SPLASH_APP)

shim: $(SHIMS)

%.so: %.c
	$(CC) -O2 -Wall -Wextra $(ARCH_CFLAGS) -shared -fPIC $(LDFLAGS) $< -o $@ -ldl

cz-splash: cz-splash.c
	$(CC) $(CFLAGS) $(ARCH_CFLAGS) $< -o $@ $(LDFLAGS)

check: apps shim
	@set -e; \
	tmp=$$(mktemp); \
	trap 'rm -f "$$tmp"' EXIT; \
	$(CXX) -std=c++20 -O2 -Wall -Wextra -Werror tests/qr-resolution.cpp -o "$$tmp"; \
	"$$tmp"; \
	$(CXX) -std=c++20 -O2 -Wall -Wextra -Werror tests/qr-decoder.cpp -ldl -o "$$tmp"; \
	"$$tmp"; \
	$(CXX) -std=c++20 -O2 -Wall -Wextra -Werror tests/camera.cpp -ldl -o "$$tmp"; \
	"$$tmp"; \
	$(CXX) -std=c++20 -O2 -Wall -Wextra -Werror -DCZ_CAMERA_FAKE cz-camera-engine.cpp -ldl -pthread -o "$$tmp"; \
	"$$tmp" --help 2>/dev/null; \
	echo "[OK] QR resolution and sampling, camera engine"; \
	$(CC) $(CFLAGS) tests/splash.c -o "$$tmp"; \
	"$$tmp"
	@set -e; \
	tmp=$$(mktemp -d); \
	trap 'rm -rf "$$tmp"' EXIT; \
	$(CC) $(CFLAGS) tests/mtp-gate.c -rdynamic -o "$$tmp/mtp-gate" -pthread; \
	(cd "$$tmp" && ./mtp-gate "$(CURDIR)/libcz_mtp_gate.so")
	@set -e; \
	tmp=$$(mktemp); \
	trap 'rm -f "$$tmp"' EXIT; \
	CZ_DUMP_PPM="$$tmp" "./$(SPLASH_APP)"; \
	test "$$(wc -c < "$$tmp")" -eq 163215; \
	echo "[OK] $(SPLASH_APP) rendered a valid 320x170 PPM frame"

install: install-shim install-apps

install-shim: $(SHIMS)
	install -d -m 755 "$(DESTDIR)$(LIBDIR)"
	install -m 755 $(SHIMS) "$(DESTDIR)$(LIBDIR)/"

install-splash: $(SPLASH_APP)
	install -d -m 755 "$(DESTDIR)$(BINDIR)"
	install -m 755 $(SPLASH_APP) "$(DESTDIR)$(BINDIR)/"

install-apps: $(SPLASH_APP)
	install -d -m 755 "$(DESTDIR)$(BINDIR)"
	install -m 755 $(SPLASH_APP) "$(DESTDIR)$(BINDIR)/"

clean:
	rm -f $(SPLASH_APP) $(SHIMS) *.o
