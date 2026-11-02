.PHONY:rv64 la64 all run debug clean fmt

QEMU_RV64=qemu-system-riscv64 -M virt -nographic
QEMU_LA64=qemu-system-loongarch64 -m 1G -M virt -nographic

SRC=$(shell find moonlitos/src -name "*.rs")
SRC += $(shell find moonlitos/src -name "*.asm")
SRC += $(shell find moonlitos/src -name "*.ld")
SRC += moonlitos/Cargo.toml moonlitos/Cargo.lock moonlitos/.cargo/config.toml


all: $(arch)

run: run-$(arch)

debug: debug-$(arch)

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
	cargo prototyper
	cp ./rustsbi/target/riscv64gc-unknown-none-elf/release/rustsbi-prototyper ./rustsbi.bin

run-rv64:rustsbi.bin moonlitos-rv64.elf
	$(QEMU_RV64) -bios rustsbi.bin -kernel moonlitos-rv64.elf

debug-rv64:rustsbi.bin moonlitos-debug-rv64.elf
	tmux new-session -s "qemu" \; send-keys "$(QEMU_RV64) -bios rustsbi.bin -kernel moonlitos-debug-rv64.elf -s -S" C-m \; split-window -h \; send-keys "riscv64-elf-gdb -ex 'file moonlitos-debug-rv64.elf' -ex 'target remote localhost:1234'" C-m \; attach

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
	$(QEMU_LA64) -kernel moonlitos-la64.elf

debug-la64:moonlitos-debug-la64.elf
	tmux new-session -s "qemu" \; send-keys "$(QEMU_LA64) -kernel moonlitos-debug-la64.elf -s -S" C-m \; split-window -h \; send-keys "loongarch64-elf-gdb -ex 'file moonlitos-debug-la64.elf' -ex 'target remote localhost:1234'" C-m \; attach


fmt:
	cd moonlitos && cargo fmt

clean:
	cd moonlitos && cargo clean
	rm -rf ./moonlitos-rv64.elf
	rm -rf ./moonlitos-debug-rv64.elf
	rm -rf ./moonlitos-la64.elf
	rm -rf ./moonlitos-debug-la64.elf
