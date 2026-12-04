PREFIX ?= $(HOME)/.local
APP_ID = org.hermesapp.Hermes
ICON = share/icons/hicolor/scalable/apps/$(APP_ID).svg

run:
	python3 -m hermes

test:
	python3 -m unittest discover tests

install:
	install -d $(DESTDIR)$(PREFIX)/share/hermes/hermes $(DESTDIR)$(PREFIX)/bin \
		$(DESTDIR)$(PREFIX)/share/applications $(DESTDIR)$(PREFIX)/$(dir $(ICON))
	cp -r hermes/*.py hermes/icons $(DESTDIR)$(PREFIX)/share/hermes/hermes/
	printf '#!/bin/sh\nPYTHONPATH="%s$${PYTHONPATH:+:$$PYTHONPATH}" exec python3 -m hermes "$$@"\n' \
		'$(PREFIX)/share/hermes' > $(DESTDIR)$(PREFIX)/bin/hermes
	chmod 755 $(DESTDIR)$(PREFIX)/bin/hermes
	install -m 644 data/$(APP_ID).desktop $(DESTDIR)$(PREFIX)/share/applications/
	install -m 644 hermes/icons/hicolor/scalable/apps/$(APP_ID).svg $(DESTDIR)$(PREFIX)/$(ICON)

# Every path ends in a fixed name, so an empty PREFIX cannot widen what
# is removed.
uninstall:
	rm -rf "$(DESTDIR)$(PREFIX)/share/hermes/hermes"
	-rmdir "$(DESTDIR)$(PREFIX)/share/hermes"
	rm -f "$(DESTDIR)$(PREFIX)/bin/hermes" \
		"$(DESTDIR)$(PREFIX)/share/applications/$(APP_ID).desktop" \
		"$(DESTDIR)$(PREFIX)/$(ICON)"

.PHONY: run test install uninstall
