/* Fixed user VA aperture: each process maps its own backing RAM here,
 * while inheriting the kernel mappings in its private page-table root. */
ENTRY(_start)

PHDRS {
    phdr  PT_PHDR PHDRS FLAGS(4);
    text  PT_LOAD FILEHDR PHDRS FLAGS(5);
    rodata PT_LOAD FLAGS(4);
    data   PT_LOAD FLAGS(6);
    tls   PT_TLS FLAGS(4);
}

SECTIONS {
    . = 0x40000000 + SIZEOF_HEADERS;
    .text ALIGN(4K) : { *(.text .text.*) } :text
    .rodata ALIGN(4K) : { *(.rodata .rodata.* .srodata .srodata.*) } :rodata
    .data ALIGN(4K) : { *(.data .data.* .sdata .sdata.*) } :data
    .tdata ALIGN(16) : { KEEP(*(.tdata .tdata.*)) } :data :tls
    .tbss (NOLOAD) : { KEEP(*(.tbss .tbss.*)) } :data :tls
    .bss (NOLOAD) : { *(.bss .bss.* .sbss .sbss.*) *(COMMON) } :data
}
