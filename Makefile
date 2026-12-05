PREFIX ?= $(HOME)/.local
APP_ID = org.hermesapp.Hermes
APP_ICON = hicolor/scalable/apps/$(APP_ID).svg
BIN = $(DESTDIR)$(PREFIX)/bin/hermes
SHARE = $(DESTDIR)$(PREFIX)/share

build:
	cargo build --release

run:
	cargo run

test:
	cargo test

# What a change has to pass.
check:
	cargo fmt --check
	cargo clippy --all-targets -- -D warnings
	cargo test

# The icons go in twice: the application icon where the desktop looks for
# it, and all of them where Hermes looks for its own (the tray needs the
# folder).
install: build
	install -D -m 755 target/release/hermes $(BIN)
	install -D -m 644 data/$(APP_ID).desktop $(SHARE)/applications/$(APP_ID).desktop
	install -D -m 644 data/icons/$(APP_ICON) $(SHARE)/icons/$(APP_ICON)
	install -d $(SHARE)/hermes
	cp -r data/icons $(SHARE)/hermes/

# Every path ends in a fixed name, so an empty PREFIX cannot widen what
# is removed.
uninstall:
	rm -rf "$(SHARE)/hermes/icons"
	-rmdir "$(SHARE)/hermes"
	rm -f "$(BIN)" "$(SHARE)/applications/$(APP_ID).desktop" "$(SHARE)/icons/$(APP_ICON)"

.PHONY: build run test check install uninstall
