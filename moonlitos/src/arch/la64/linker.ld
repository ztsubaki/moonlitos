ENTRY(_start)
BASE_ADDRESS = 0x200000;

SECTIONS
{
    . = BASE_ADDRESS;

    stext = .;
    .text : {
        *(.text.entry)
        *(.text .text.*)
    }
    etext = .;

    srodata = .;
    .rodata : {
        *(.rodata .rodata.*)
    }
    erodata = .;

    sdata = .;
    .data : {
        *(.data .data.*)
    }
    edata = .;

    . = ALIGN(8);
    sbss = .;
    .bss : {
        . = ALIGN(4K);
        sheap = .;
        KEEP(*(.bss.heap))
        sstack = .;
        KEEP(*(.bss.stack))
        estack = .;    
        *(.bss .bss.*)

        . = ALIGN(4K);
        BOOT_MEMORY_START = .;
        . += 4K;
    }
    ebss = .;
    . = ALIGN(4K);
    DATA_START = .;

    /DISCARD/ : {
        *(.eh_frame)
        *(.comment)
    }
}
