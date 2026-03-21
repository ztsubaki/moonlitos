ENTRY(_start)
BASE_ADDRESS = 0x80200000;

SECTIONS
{
    . = BASE_ADDRESS;
    .text : {
        *(.text.entry)
        *(.text .text.*)
    }

    .rodata : {
        *(.rodata .rodata.*)
    }

    .data : {
        *(.data .data.*)
    }

    sbss = .;
    .bss : {
        sstack = .;
        *(.bss.kstack)
        estack = .;
        *(.bss .bss.*)
    }
    ebss = .;
}
