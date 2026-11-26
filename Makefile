.PHONY: all rv64 la64 run run-rv64 run-la64 debug debug-rv64 debug-la64
.PHONY: clean fmt initramfs shell-initramfs libc.a busybox busybox-initramfs

QEMU_RV64=qemu-system-riscv64 -M virt -nographic
QEMU_LA64=qemu-system-loongarch64 -m 1G -M virt -nographic

# Build a boot check or interactive image: make initramfs arch=la64
# or make shell-initramfs arch=la64. Then pass its .cpio to make run:
#   make run arch=la64 INITRAMFS=build/user/la64/initramfs.cpio
# To package an external root, use uncompressed newc:
#   (cd rootfs && find . -print0 | cpio -o -0 -H newc) > rootfs.cpio
# /init must be a static fixed-address ELF with mapped program headers.
# The kernel shuts down if no registered filesystem supplies a usable /init.
# To enable kernel self-checks: (cd moonlitos && cargo build --release --features boot-checks)
# GNU Make: make libc.a arch=rv64 CROSS_COMPILE=riscv64-linux-musl-
# For Clang, supply TARGET_CC='clang --target=riscv64-linux-musl -fuse-ld=lld',
# TARGET_AR=llvm-ar TARGET_RANLIB=llvm-ranlib TARGET_NM=llvm-nm.
# The target toolchain must also provide its runtime (libgcc or compiler-rt).
# make busybox (or busybox-initramfs) also needs LINUX_UAPI=/path/to/exported/include
# for the selected architecture (contains linux/ and asm/ from headers_install).
# make run arch=rv64 INITRAMFS=build/user/rv64/busybox.cpio
# At moonlit>, run /bin/busybox sh -i.
# run/debug consume a prebuilt image; build it with an explicit image target.
INITRAMFS ?=
INITRD = $(if $(strip $(INITRAMFS)),-initrd '$(INITRAMFS)')
CHECK_INITRD = $(if $(strip $(INITRAMFS)),test -r '$(INITRAMFS)' || { printf 'Cannot read initramfs: %s\n' '$(INITRAMFS)' >&2; exit 1; })

RUSTC ?= rustc
USER_BUILD := build/user
USER_COMMON := user/syscall.rs user/init.ld
USER_SRC := user/init.rs user/pthread.rs $(USER_COMMON)
USER_FLAGS := --edition=2024 -C panic=abort -C opt-level=s -C relocation-model=static \
	-C link-arg=-static -C link-arg=--no-pie -C link-arg=-Tuser/init.ld
MUSL_VERSION := 1.2.5
MUSL_SHA256 := a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4
MUSL_ARCHIVE := $(USER_BUILD)/musl-$(MUSL_VERSION).tar.gz
TARGET_TRIPLE = $(if $(filter rv64,$(arch)),riscv64-linux-musl,$(if $(filter la64,$(arch)),loongarch64-linux-musl))
CROSS_COMPILE ?= $(TARGET_TRIPLE)-
TARGET_CC ?= $(CROSS_COMPILE)gcc
TARGET_AR ?= $(CROSS_COMPILE)ar
TARGET_RANLIB ?= $(CROSS_COMPILE)ranlib
TARGET_LDFLAGS ?=
TARGET_NM ?= $(CROSS_COMPILE)nm
HOSTCC ?= cc

BUSYBOX_VERSION := 1.37.0
BUSYBOX_SHA256 := 3311dff32e746499f4df0d5df04d7eb396382d7e108bb9250e7b519b837043a4
BUSYBOX_ARCHIVE := $(USER_BUILD)/busybox-$(BUSYBOX_VERSION).tar.bz2

SRC=$(shell find moonlitos/src -name "*.rs")
SRC += $(shell find moonlitos/src -name "*.asm")
SRC += $(shell find moonlitos/src -name "*.ld")
SRC += moonlitos/Cargo.toml moonlitos/Cargo.lock moonlitos/.cargo/config.toml


all: $(arch)

run: run-$(arch)

debug: debug-$(arch)

initramfs: $(USER_BUILD)/$(arch)/initramfs.cpio

shell-initramfs: $(USER_BUILD)/$(arch)/shell.cpio

libc.a: $(USER_BUILD)/$(arch)/sysroot/lib/libc.a

busybox: $(USER_BUILD)/$(arch)/busybox

busybox-initramfs: $(USER_BUILD)/$(arch)/busybox.cpio

$(MUSL_ARCHIVE):
	mkdir -p $(@D)
	curl -fL https://musl.libc.org/releases/$(notdir $@) -o $@.tmp
	printf '%s  %s\n' '$(MUSL_SHA256)' '$@.tmp' | shasum -a 256 -c
	mv $@.tmp $@

$(USER_BUILD)/%/sysroot/lib/libc.a: $(MUSL_ARCHIVE) Makefile
	@test -n '$(TARGET_TRIPLE)' || { echo 'Set arch=rv64 or arch=la64' >&2; exit 1; }
	mkdir -p $(USER_BUILD)/$*/musl-src $(USER_BUILD)/$*/musl-obj
	tar -xzf $< --strip-components=1 -C $(USER_BUILD)/$*/musl-src
	cd $(USER_BUILD)/$*/musl-obj && ../musl-src/configure --target='$(TARGET_TRIPLE)' \
		--prefix='$(abspath $(USER_BUILD)/$*/sysroot)' --disable-shared --disable-wrapper \
		CC='$(TARGET_CC)' AR='$(TARGET_AR)' RANLIB='$(TARGET_RANLIB)'
	$(MAKE) -C $(USER_BUILD)/$*/musl-obj install

$(BUSYBOX_ARCHIVE):
	mkdir -p $(@D)
	curl -fL https://busybox.net/downloads/$(notdir $@) -o $@.tmp
	printf '%s  %s\n' '$(BUSYBOX_SHA256)' '$@.tmp' | shasum -a 256 -c
	mv $@.tmp $@

$(USER_BUILD)/%/busybox: $(BUSYBOX_ARCHIVE) $(USER_BUILD)/%/sysroot/lib/libc.a Makefile
	@test -n '$(LINUX_UAPI)' && test -d '$(LINUX_UAPI)/linux' && test -d '$(LINUX_UAPI)/asm' || { echo 'Set LINUX_UAPI to the target Linux headers_install include directory' >&2; exit 1; }
	mkdir -p $(@D)/busybox-src
	tar -xjf $< --strip-components=1 -C $(@D)/busybox-src
	$(MAKE) -C $(@D)/busybox-src HOSTCC='$(HOSTCC)' defconfig
	# Disable PIE, legacy tc, and x86-only SHA1 acceleration.
	awk '/^(# )?CONFIG_(STATIC|PIE|TC|SHA1_HWACCEL)(=| )/ {next} {print} END { print "CONFIG_STATIC=y\n# CONFIG_PIE is not set\n# CONFIG_TC is not set\n# CONFIG_SHA1_HWACCEL is not set" }' $(@D)/busybox-src/.config > $(@D)/busybox-src/.config.tmp
	mv $(@D)/busybox-src/.config.tmp $(@D)/busybox-src/.config
	# MoonlitOS requires fixed images at USER_BASE with non-overlapping load pages.
	@case "$$($(TARGET_CC) -nostdlib -Wl,--version -x c /dev/null 2>&1)" in \
		*LLD*) layout='--image-base=0x40000000,-z,separate-loadable-segments' ;; \
		*) layout='-Ttext-segment=0x40000000,-z,separate-code' ;; \
	esac; \
	$(MAKE) -C $(@D)/busybox-src HOSTCC='$(HOSTCC)' SKIP_STRIP=y \
		EXTRA_LDFLAGS="-Wl,$$layout,-z,norelro $(TARGET_LDFLAGS)" \
		CC='$(TARGET_CC) --sysroot=$(abspath $(@D)/sysroot) -B$(abspath $(@D)/sysroot/lib) -isystem $(abspath $(LINUX_UAPI))' \
		AR='$(TARGET_AR)' NM='$(TARGET_NM)' busybox
	cp $(@D)/busybox-src/busybox $@

$(USER_BUILD)/rv64/busybox.cpio: USER_TARGET = riscv64gc-unknown-none-elf
$(USER_BUILD)/la64/busybox.cpio: USER_TARGET = loongarch64-unknown-none
$(USER_BUILD)/%/busybox.cpio: user/shell.rs $(USER_COMMON) $(USER_BUILD)/%/busybox Makefile
	mkdir -p $(@D)/busybox-root/bin
	cp $(@D)/busybox $(@D)/busybox-root/bin/busybox
	$(RUSTC) $(USER_FLAGS) --target $(USER_TARGET) $< -o $(@D)/busybox-root/init
	cd $(@D)/busybox-root && printf '%s\n' init bin bin/busybox | cpio -o -H newc > ../busybox.cpio.tmp
	mv $@.tmp $@

$(USER_BUILD)/rv64/init $(USER_BUILD)/rv64/shell.cpio: USER_TARGET = riscv64gc-unknown-none-elf
$(USER_BUILD)/la64/init $(USER_BUILD)/la64/shell.cpio: USER_TARGET = loongarch64-unknown-none
$(USER_BUILD)/%/shell.cpio: user/shell.rs user/echo.rs $(USER_COMMON) Makefile
	mkdir -p $(@D)/shell-root/bin
	$(RUSTC) $(USER_FLAGS) --target $(USER_TARGET) user/shell.rs -o $(@D)/shell-root/init
	$(RUSTC) $(USER_FLAGS) --target $(USER_TARGET) user/echo.rs -o $(@D)/shell-root/bin/echo
	cd $(@D)/shell-root && printf '%s\n' init bin bin/echo | cpio -o -H newc > ../shell.cpio.tmp
	mv $@.tmp $@

$(USER_BUILD)/rv64/init $(USER_BUILD)/la64/init: $(USER_SRC) Makefile
	mkdir -p $(@D)
	$(RUSTC) $(USER_FLAGS) --target $(USER_TARGET) $< -o $@

$(USER_BUILD)/%/initramfs.cpio: $(USER_BUILD)/%/init
	cd $(@D) && printf '%s\n' init | cpio -o -H newc > initramfs.cpio.tmp
	mv $@.tmp $@

rv64:rustsbi.bin moonlitos-rv64.elf 

moonlitos-rv64.elf:$(SRC)
	cd moonlitos && \
	cargo build --release --target riscv64gc-unknown-none-elf
	cp ./moonlitos/target/riscv64gc-unknown-none-elf/release/moonlitos ./moonlitos-rv64.elf

moonlitos-debug-rv64.elf:$(SRC)
	cd moonlitos && \
	cargo build --target riscv64gc-unknown-none-elf
	cp ./moonlitos/target/riscv64gc-unknown-none-elf/debug/moonlitos ./moonlitos-debug-rv64.elf

rustsbi.bin:
	rm -rf rustsbi
	git clone --depth=1 --branch=main https://github.com/rustsbi/rustsbi.git
	cargo install cargo-binutils
	cd rustsbi && \
	cargo prototyper build
	cp ./rustsbi/target/riscv64gc-unknown-none-elf/release/rustsbi-prototyper ./rustsbi.bin

run-rv64:rustsbi.bin moonlitos-rv64.elf
	@$(CHECK_INITRD)
	$(QEMU_RV64) -bios rustsbi.bin -kernel moonlitos-rv64.elf $(INITRD)

debug-rv64:rustsbi.bin moonlitos-debug-rv64.elf
	@$(CHECK_INITRD)
	tmux new-session -s "qemu" \; send-keys "$(QEMU_RV64) -bios rustsbi.bin -kernel moonlitos-debug-rv64.elf $(INITRD) -s -S" C-m \; split-window -h \; send-keys "riscv64-elf-gdb -ex 'file moonlitos-debug-rv64.elf' -ex 'target remote localhost:1234'" C-m \; attach

la64:moonlitos-la64.elf 

moonlitos-la64.elf:$(SRC)
	cd moonlitos && \
	cargo build --release --target loongarch64-unknown-none
	cp ./moonlitos/target/loongarch64-unknown-none/release/moonlitos ./moonlitos-la64.elf

moonlitos-debug-la64.elf:$(SRC)
	cd moonlitos && \
	cargo build --target loongarch64-unknown-none
	cp ./moonlitos/target/loongarch64-unknown-none/debug/moonlitos ./moonlitos-debug-la64.elf

run-la64:moonlitos-la64.elf
	@$(CHECK_INITRD)
	$(QEMU_LA64) -kernel moonlitos-la64.elf $(INITRD)

debug-la64:moonlitos-debug-la64.elf
	@$(CHECK_INITRD)
	tmux new-session -s "qemu" \; send-keys "$(QEMU_LA64) -kernel moonlitos-debug-la64.elf $(INITRD) -s -S" C-m \; split-window -h \; send-keys "loongarch64-elf-gdb -ex 'file moonlitos-debug-la64.elf' -ex 'target remote localhost:1234'" C-m \; attach


fmt:
	cd moonlitos && cargo fmt

clean:
	cd moonlitos && cargo clean
	rm -f moonlitos-rv64.elf moonlitos-debug-rv64.elf moonlitos-la64.elf moonlitos-debug-la64.elf
	# Keep downloaded archives, cross-toolchain inputs, and RustSBI firmware.
	set -e; for dir in '$(USER_BUILD)/rv64' '$(USER_BUILD)/la64'; do \
		rm -f "$$dir/init" "$$dir/initramfs.cpio" "$$dir/shell.cpio" \
			"$$dir/busybox" "$$dir/busybox.cpio" "$$dir/"*.cpio.tmp; \
		rm -rf "$$dir/shell-root" "$$dir/busybox-root" \
			"$$dir/musl-src" "$$dir/musl-obj" "$$dir/sysroot" "$$dir/busybox-src"; \
	done
