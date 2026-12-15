HASH := \#
VERSION := $(lastword $(subst @, ,$(subst $(HASH), ,$(shell cargo pkgid --locked -p xhpc))))
RSYNC := target/rsync

ifeq ($(shell uname -s),Linux)
LINUX := target/linux
.PHONY: linux
linux: $(RSYNC)/rsync
	cargo build --release --locked -p xhpc --no-default-features --target-dir target
	mkdir -p $(LINUX)/bin $(LINUX)/libexec/xhpc $(LINUX)/share/xhpc
	install -m 755 target/release/xhpc $(RSYNC)/rsync $(LINUX)/libexec/xhpc/
	ln -sfn ../libexec/xhpc/xhpc $(LINUX)/bin/xhpc
	cp -RT $(RSYNC)/source $(LINUX)/share/xhpc/rsync
	install -m 644 packaging/linux/xhpc.service $(LINUX)/share/xhpc/
	tar -czf target/release/xhpc-$(VERSION)-linux-$(shell uname -m).tar.gz -C $(LINUX) bin/xhpc libexec/xhpc share/xhpc
else
APP := target/release/XJTLU HPC.app
BUILD := target/macos
MACOS := packaging/macos
ifneq ($(shell uname -sm),Darwin arm64)
$(error Building the macOS app requires Apple Silicon and a native arm64 shell)
endif
BUNDLE_ID = $(shell plutil -extract CFBundleIdentifier raw $(MACOS)/Info.plist)
ARCHIVE = target/release/xhpc-$(VERSION).zip

DIST := target/distribution
SIGNED_APP := $(DIST)/XJTLU HPC.app
RELEASE_ZIP := $(DIST)/xhpc-$(VERSION).zip
TAP_DIR ?= $(if $(wildcard ../../Development/homebrew-tap/Casks),../../Development/homebrew-tap,../homebrew-tap)
CASK := $(TAP_DIR)/Casks/xhpc.rb
TEAM_ID ?= K43V8XURBW
SIGN_IDENTITY ?= $(shell security find-identity -v -p codesigning | awk '/"Developer ID Application: .*\($(TEAM_ID)\)"/ {print $$2; exit}')
NOTARY_PROFILE ?= transcriber-notary
NOTARY := xcrun notarytool

.PHONY: app bundle build dist release release-sign release-notarize release-staple release-cask
app: bundle
	codesign --force --sign - --identifier "$(BUNDLE_ID).rsync" "$(APP)/Contents/Helpers/rsync"
	codesign --force --sign - --identifier "$(BUNDLE_ID).daemon" "$(APP)/Contents/Helpers/xhpc"
	codesign --force --sign - "$(APP)"
	codesign --verify --deep --strict "$(APP)"
	@echo "$(APP)"

bundle: build $(BUILD)/XHPC $(BUILD)/AppIcon.icns $(RSYNC)/rsync
	mkdir -p "$(APP)/Contents/MacOS" "$(APP)/Contents/Helpers" "$(APP)/Contents/Resources"
	install -m 755 $(BUILD)/XHPC "$(APP)/Contents/MacOS/XHPC"
	install -m 755 target/release/xhpc "$(APP)/Contents/Helpers/xhpc"
	install -m 755 $(RSYNC)/rsync "$(APP)/Contents/Helpers/rsync"
	ditto $(RSYNC)/source "$(APP)/Contents/Resources/rsync"
	install -m 644 $(BUILD)/AppIcon.icns "$(APP)/Contents/Resources/AppIcon.icns"
	install -m 644 $(MACOS)/Info.plist "$(APP)/Contents/Info.plist"
	plutil -insert CFBundleShortVersionString -string "$(VERSION)" "$(APP)/Contents/Info.plist"
	plutil -insert CFBundleVersion -string "$(VERSION)" "$(APP)/Contents/Info.plist"
	plutil -lint "$(APP)/Contents/Info.plist"

build:
	cargo build --release --locked -p xhpc --target-dir target
	@test "$$(lipo -archs target/release/xhpc)" = arm64

dist: app
	ditto -c -k --keepParent --norsrc "$(APP)" "$(ARCHIVE)"
	shasum -a 256 "$(ARCHIVE)" > "$(ARCHIVE).sha256"

# Keep the local ad-hoc build separate from the files sent to Apple.
release:
	$(MAKE) release-sign
	$(MAKE) release-notarize
	$(MAKE) release-cask

release-sign:
	rm -rf "$(SIGNED_APP)"
	$(MAKE) bundle APP="$(SIGNED_APP)"
	@set -e; identity="$(SIGN_IDENTITY)"; \
		test -n "$$identity" || { echo 'No Developer ID Application identity found for $(TEAM_ID)' >&2; exit 1; }; \
		codesign --force --options runtime --timestamp --sign "$$identity" --identifier "$(BUNDLE_ID).rsync" "$(SIGNED_APP)/Contents/Helpers/rsync"; \
		codesign --force --options runtime --timestamp --sign "$$identity" --identifier "$(BUNDLE_ID).daemon" "$(SIGNED_APP)/Contents/Helpers/xhpc"; \
		codesign --force --options runtime --timestamp --sign "$$identity" "$(SIGNED_APP)"
	codesign --verify --deep --strict -R='anchor apple generic and certificate leaf[subject.OU] = "$(TEAM_ID)" and certificate leaf[field.1.2.840.113635.100.6.1.13] exists' "$(SIGNED_APP)"

release-notarize:
	ditto -c -k --keepParent "$(SIGNED_APP)" $(DIST)/notarize.zip
	$(NOTARY) submit $(DIST)/notarize.zip --keychain-profile "$(NOTARY_PROFILE)" --output-format plist > $(DIST)/submission.plist
	$(MAKE) release-staple

# Resume a pending submission without uploading the app again.
release-staple:
	@set -e; id=$$(plutil -extract id raw $(DIST)/submission.plist); \
		echo "Notarization submission $$id"; \
		$(NOTARY) wait "$$id" --keychain-profile "$(NOTARY_PROFILE)" --timeout 2h --no-progress || echo 'Checking submission status'; \
		$(NOTARY) info "$$id" --keychain-profile "$(NOTARY_PROFILE)" --output-format plist > $(DIST)/status.plist; \
		status=$$(plutil -extract status raw $(DIST)/status.plist); \
		echo "Notarization status: $$status"; \
		case "$$status" in \
			Accepted) ;; \
			'In Progress') echo 'Run make release-staple to resume' >&2; exit 1 ;; \
			*) $(NOTARY) log "$$id" --keychain-profile "$(NOTARY_PROFILE)"; exit 1 ;; \
		esac
	xcrun stapler staple "$(SIGNED_APP)"
	xcrun stapler validate "$(SIGNED_APP)"
	spctl --assess --type execute -vv "$(SIGNED_APP)"
	ditto -c -k --keepParent "$(SIGNED_APP)" "$(RELEASE_ZIP)"
	shasum -a 256 "$(RELEASE_ZIP)" > "$(RELEASE_ZIP).sha256"
	rm -f $(DIST)/notarize.zip

release-cask: $(MACOS)/xhpc.rb.in
	@test -d "$(TAP_DIR)/Casks" || { echo 'Set TAP_DIR to the homebrew-tap checkout' >&2; exit 1; }
	@set -e; shasum -a 256 -c "$(RELEASE_ZIP).sha256"; \
		digest=$$(cut -d ' ' -f1 "$(RELEASE_ZIP).sha256"); \
		tmp=$$(mktemp "$(CASK).XXXXXX"); trap 'rm -f "$$tmp"' EXIT; \
		sed -e 's/@VERSION@/$(VERSION)/g' -e "s/@SHA256@/$$digest/g" $< > "$$tmp"; \
		chmod 644 "$$tmp"; mv "$$tmp" "$(CASK)"
	@echo "$(CASK)"

$(BUILD)/XHPC: crates/xhpc/src/tray/Tray.swift Makefile | $(BUILD)
	xcrun --sdk macosx swiftc -parse-as-library -O -D XHPC_APP -target arm64-apple-macosx13.0 $< -o $@

$(BUILD)/AppIcon.icns: $(MACOS)/Icon.swift | $(BUILD)
	xcrun swift $< $(BUILD)/AppIcon.iconset
	iconutil -c icns -o $@ $(BUILD)/AppIcon.iconset

$(BUILD):
	mkdir -p $@
endif

$(RSYNC)/rsync: packaging/build-rsync.sh
	mkdir -p $(RSYNC)
	cd $(RSYNC) && sh ../../$<
