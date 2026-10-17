PREFIX ?= /usr/local
BINDIR ?= $(PREFIX)/bin
BIN := target/release/cableguy

# Only the copy into BINDIR needs root; cargo always runs as the calling user.
SUDO := $(shell d="$(DESTDIR)$(BINDIR)"; while [ ! -e "$$d" ]; do d=$$(dirname "$$d"); done; test -w "$$d" || echo sudo)

.PHONY: all build test install deploy uninstall clean

all: build

build:
	cargo build --release

test:
	cargo clippy --all-targets
	cargo test

# Expects a finished build, so `sudo make install` never runs cargo as root.
install:
	@test -x $(BIN) || { echo "no $(BIN): run 'make build' first" >&2; exit 1; }
	install -Dm755 $(BIN) "$(DESTDIR)$(BINDIR)/cableguy"

# Build as yourself, then install, asking for sudo only if BINDIR needs it.
deploy: build
	$(SUDO) $(MAKE) install PREFIX="$(PREFIX)" BINDIR="$(BINDIR)" DESTDIR="$(DESTDIR)"

uninstall:
	rm -f "$(DESTDIR)$(BINDIR)/cableguy"

clean:
	cargo clean
