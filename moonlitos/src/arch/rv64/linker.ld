ENTRY(_start)
BASE_ADDRESS = 0x80200000;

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

    sbss = .;
    .bss : {
        sstack = .;
        KEEP(*(.bss.kstack))
        estack = .;
        *(.bss .bss.*)
    }
    ebss = .;
}
