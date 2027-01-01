BIN := target/release/geckon
GUEST := Image initrd modloop
VERSION := $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
PREFIX ?= $(HOME)/.local
APPS ?= $(HOME)/Applications
NAME := geckon-$(VERSION)
ARCHIVE := $(NAME)-macos-arm64.tar.gz
LICENSES := LICENSE THIRD_PARTY.md $(wildcard licenses/*.txt) target/crates.txt
# Files in the archive get the date of the commit, so that the same sources give the same archive.
DATE := $(shell git log -1 --format=%ct 2>/dev/null || date +%s)

# The compiler writes source paths into the program, and they contain the name of whoever built it, so we replace
# the beginning of the paths. Flags are separated by 0x1f, because paths may have spaces.
export CARGO_ENCODED_RUSTFLAGS := --remap-path-prefix=$(HOME)=/build$(shell printf '\037')--remap-path-prefix=$(CURDIR)=/geckon
# The same macOS version as in src/system.rs.
export MACOSX_DEPLOYMENT_TARGET := 15.0

# The app: a window and an icon in the menu bar, its source is in app. Command Line Tools are enough, no Xcode needed.
APP := target/geckon.app
SWIFT := -Osize -wmo -swift-version 5 -target arm64-apple-macosx$(MACOSX_DEPLOYMENT_TARGET) -file-prefix-map "$(CURDIR)=/geckon"
# In mode 6 the compiler itself finds calls to the window that are not from the main thread. We
# build in mode 5: in mode 6 the program would also stop at such a call in the middle of its work.
SWIFT_6 := swiftc -typecheck -swift-version 6 -target arm64-apple-macosx$(MACOSX_DEPLOYMENT_TARGET) app/*.swift

.PHONY: build app test check dist dmg notarize sources version install clean

build: guest/build/initrd
	cargo build --release --locked
	codesign --force --sign - --identifier io.geckon --entitlements geckon.entitlements $(BIN)

guest/build/initrd: guest/build.sh $(wildcard guest/modules/* guest/initrd/* guest/initrd/rootfs/* guest/initrd/rootfs/geckon-bin/*)
	sh guest/build.sh

app: $(APP)

$(APP): $(wildcard app/*.swift app/*.svg) app/Info.plist Cargo.toml
	rm -rf $@ target/geckon.iconset
	mkdir -p $@/Contents/MacOS $@/Contents/Resources
	swiftc $(SWIFT) app/*.swift -o $@/Contents/MacOS/geckon-app
	strip $@/Contents/MacOS/geckon-app
	sed 's/@VERSION@/$(VERSION)/' app/Info.plist >$@/Contents/Info.plist
	$@/Contents/MacOS/geckon-app --icon target/geckon.iconset app/icon.svg app/face.svg
	iconutil -c icns target/geckon.iconset -o $@/Contents/Resources/geckon.icns
	codesign --force --sign - $@

# Checks without a virtual machine. The second line checks our copy of libkrun (vendor), which would be skipped otherwise:
# to cargo it is an external crate. One at a time: some take the whole CPU or a counter shared by the process.
# The tests of due.rs watch the clock to the millisecond. GitHub's Macs (it sets CI) are small virtual machines and
# are late by themselves, so there we leave them out.
test: app
	cargo test --release --locked
	cargo test --release --locked --manifest-path vendor/krun-devices/Cargo.toml --target-dir target/vendor \
	    --features blk,net --lib -- --test-threads=1 $(if $(CI),--skip due::)
	$(APP)/Contents/MacOS/geckon-app --selftest
	$(SWIFT_6)

# The full check on temporary data: ~/.geckon and other programs with Docker are not touched.
check: build app test
	bash tests/use.sh
	bash tests/check.sh

install: build app target/crates.txt
	install -d "$(PREFIX)/bin" "$(PREFIX)/share/geckon/licenses"
	install -m 755 $(BIN) "$(PREFIX)/bin/geckon"
	cd guest/build && install -m 644 $(GUEST) "$(PREFIX)/share/geckon"
	install -m 644 $(LICENSES) "$(PREFIX)/share/geckon/licenses"
ifneq ($(GECKON_APP),no) # as in install.sh: no means no window, and another app with the same name is left alone
	[ ! -e "$(APPS)/geckon.app" ] || grep -qs '<string>io.geckon.app<' "$(APPS)/geckon.app/Contents/Info.plist"
	rm -rf "$(APPS)/geckon.app"
	mkdir -p "$(APPS)" && cp -R $(APP) "$(APPS)"
endif

# Licenses of the crates. Fails when there is a crate with a license we do not know.
target/crates.txt: Cargo.lock licenses/crates.py
	mkdir -p target
	python3 licenses/crates.py >$@.new
	mv $@.new $@

# The release archive, its checksum and the Homebrew formula. Owners and times of the files
# are fixed, so that two builds give the same archive, and macOS attributes are left out.
dist: build
	rm -rf target/dist
	$(MAKE) install PREFIX="$(CURDIR)/target/dist/$(NAME)" APPS="$(CURDIR)/target/dist/$(NAME)"
	cp README.md LICENSE THIRD_PARTY.md target/dist/$(NAME)
	cp CHANGELOG.md CONTRIBUTING.md SECURITY.md target/dist/$(NAME)
	install -d target/dist/$(NAME)/docs/img
	cp docs/*.md docs/*.svg target/dist/$(NAME)/docs
	cp docs/img/*.svg docs/img/*.png target/dist/$(NAME)/docs/img
	install -d target/dist/$(NAME)/guest
	cp -R guest/modules target/dist/$(NAME)/guest
	install -d target/dist/$(NAME)/tests target/dist/$(NAME)/vendor
	cp tests/README.md target/dist/$(NAME)/tests
	cp vendor/README.md target/dist/$(NAME)/vendor
	find target/dist -exec touch -h -t $(shell date -u -r $(DATE) +%Y%m%d%H%M.%S) {} +
	cd target/dist && find $(NAME) | LC_ALL=C sort | COPYFILE_DISABLE=1 tar -cf - --format ustar --no-recursion \
	    --no-xattrs --no-mac-metadata --uid 0 --gid 0 --uname root --gname wheel -T - | gzip -9n >../$(ARCHIVE)
	bash tests/private.sh target/$(ARCHIVE)
	cd target && shasum -a 256 $(ARCHIVE) >$(ARCHIVE).sha256
	sed "s/@VERSION@/$(VERSION)/g; s/@SHA256@/$$(cut -d ' ' -f 1 target/$(ARCHIVE).sha256)/" packaging/geckon.rb >target/geckon.rb

# The download for a browser: the app with geckon and its Linux files inside, and a link to drag it to. The name has no version, so
# that the address of the latest one does not change. Without SIGN only this Mac would open the app. To sign it for others:
#   make dmg SIGN="Developer ID Application"
# Signed from the inside out, as Apple wants it. In both cases the program is under the same guard (hardened runtime).
DMG := target/geckon.dmg
INSIDE := target/dmg/geckon.app/Contents
SIGN ?= -
STAMP := $(if $(filter-out -,$(SIGN)),--timestamp)
CODESIGN := codesign --force --options runtime $(STAMP) --sign "$(SIGN)"

dmg: build app target/crates.txt
	rm -rf target/dmg $(DMG)
	mkdir -p target/dmg
	cp -R $(APP) target/dmg
	install -d $(INSIDE)/Helpers $(INSIDE)/Resources/linux $(INSIDE)/Resources/licenses
	install -m 755 $(BIN) $(INSIDE)/Helpers/geckon
	install -m 644 $(addprefix guest/build/,$(GUEST)) $(INSIDE)/Resources/linux
	install -m 644 $(LICENSES) $(INSIDE)/Resources/licenses
	bash tests/private.sh target/dmg # before the signature: that one has the name of the developer
	$(CODESIGN) --identifier io.geckon --entitlements geckon.entitlements $(INSIDE)/Helpers/geckon
	$(CODESIGN) target/dmg/geckon.app
	ln -s /Applications target/dmg/Applications
	hdiutil create -volname geckon -srcfolder target/dmg -format ULMO $(DMG)
	$(if $(STAMP),codesign --force $(STAMP) --sign "$(SIGN)" $(DMG))

# Apple looks through the image for malware, and its answer is attached to it. Then macOS opens the app without a warning. The
# password goes into the keychain once: xcrun notarytool store-credentials geckon
notarize:
	@[ -n "$(STAMP)" ] || { echo 'Apple takes only a signed image: make notarize SIGN="Developer ID Application"'; exit 1; }
	$(MAKE) dmg
	xcrun notarytool submit $(DMG) --keychain-profile geckon --wait
	xcrun stapler staple $(DMG)
	xcrun stapler validate $(DMG)
	spctl --assess --verbose --type open --context context:primary-signature $(DMG)

# Source code of the GPL parts. It is published in the same release, next to the archive.
sources:
	mkdir -p target
	sh licenses/sources.sh target/$(NAME)-sources.tar

version:
	@echo $(VERSION)

clean:
	rm -rf target guest/build
