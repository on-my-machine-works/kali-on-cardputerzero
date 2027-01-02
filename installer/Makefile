HOST_ARCH := $(shell uname -m)
ifeq ($(origin CC),default)
ifeq ($(HOST_ARCH),aarch64)
CC      := gcc
else
CC      := aarch64-linux-gnu-gcc
endif
endif
CFLAGS  ?= -O2 -Wall -Wextra -Werror
LDFLAGS ?=

VERSION := $(shell python3 -c 'import json; print(json.load(open("app-builder.json"))["version"])')
TARGET_ARCH := $(shell $(CC) -dumpmachine 2>/dev/null | cut -d- -f1)
ifeq ($(TARGET_ARCH),aarch64)
ARCH_CFLAGS := -march=armv8-a+crc
else
ARCH_CFLAGS :=
endif

BINS := src/kali-cyberdeck-installer src/kali-cz-initrd-ui

.PHONY: all assets screenshots deb check test clean

all: $(BINS)

src/kali-cyberdeck-installer: src/kali-cyberdeck-installer.c include/kci_ui.h include/kci_fonts.h app-builder.json
	$(CC) $(CFLAGS) $(ARCH_CFLAGS) -DKCI_VERSION=\"$(VERSION)\" -Iinclude $< -o $@ $(LDFLAGS)

src/kali-cz-initrd-ui: src/kali-cz-initrd-ui.c include/kci_ui.h include/kci_fonts.h
	$(CC) $(CFLAGS) $(ARCH_CFLAGS) -Iinclude $< -o $@ $(LDFLAGS)

assets: all
	python3 packaging/generate_assets.py

screenshots: assets

deb: assets
	./packaging/build-deb.sh

check: deb
	python3 tests/test_store_compliance.py
	bash tests/test_sources.sh
	bash tests/test_boot_snapshot.sh

test: check
	./tests/test_offline_shrink.sh
	./tests/test_engine_loop.sh
	./tests/test_kci_init.sh
	./tests/test_dualboot_guards.sh
	./tests/test_keep_awake.sh

clean:
	rm -rf $(BINS) build dist *.ppm
