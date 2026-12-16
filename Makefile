# Cove build. `make` builds and signs the host binary.
PROFILE ?= release
CARGO_FLAGS := $(if $(filter release,$(PROFILE)),--release,)
BIN := target/$(PROFILE)/cove

.PHONY: all build sign kernel rootfs agent guest clean bench app release
all: build sign

build:
	cargo build $(CARGO_FLAGS) -p cove

sign:
	codesign -f -s - --entitlements entitlements.plist $(BIN)

kernel:
	guest/kernel/build.sh

agent:
	guest/agent/build.sh

rootfs: agent
	guest/rootfs/build.sh

guest: kernel rootfs

app: build sign  ## dist/Cove.app (SwiftUI app + engine + guest)
	app/bundle.sh

release:  ## dist/Cove-<version>.dmg, signed and notarized (see scripts/release.sh)
	scripts/release.sh

bench:  ## make bench [ENGINE=cove|orbstack|colima]
	bench/run.sh $(or $(ENGINE),cove)

clean:
	cargo clean
