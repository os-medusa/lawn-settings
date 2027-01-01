# Native package staging only. The caller chooses DESTDIR and PREFIX.
PREFIX ?= /usr
CARGO_TARGET_DIR ?= target

.PHONY: build install
build:
	cargo generate-lockfile
	cargo build --locked --release --target-dir "$(CARGO_TARGET_DIR)"

install:
	install -Dm755 "$(CARGO_TARGET_DIR)/release/lawn-settings" "$(DESTDIR)$(PREFIX)/bin/lawn-settings"
	install -Dm644 ru.medusium.lawn.Settings.desktop "$(DESTDIR)$(PREFIX)/share/applications/ru.medusium.lawn.Settings.desktop"
	install -Dm644 LICENSE "$(DESTDIR)$(PREFIX)/share/licenses/lawn-settings/LICENSE"
