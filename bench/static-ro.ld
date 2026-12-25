/* Link fixed-address static musl builds with immutable TLS templates and tables in R pages. */
ENTRY(_start)
PHDRS {
    headers PT_PHDR PHDRS;
    ro PT_LOAD FILEHDR PHDRS FLAGS(4);
    text PT_LOAD FLAGS(5);
    data PT_LOAD FLAGS(6);
    tls PT_TLS FLAGS(4);
    eh PT_GNU_EH_FRAME FLAGS(4);
    stack PT_GNU_STACK FLAGS(6);
}
SECTIONS {
    . = 0x200000 + SIZEOF_HEADERS;
    .rodata : { *(.rodata .rodata.* .srodata .srodata.*) } :ro
    .gcc_except_table : { *(.gcc_except_table .gcc_except_table.*) } :ro
    .eh_frame_hdr : { *(.eh_frame_hdr) } :ro :eh
    .eh_frame : { *(.eh_frame) } :ro
    .data.rel.ro : { *(.data.rel.ro .data.rel.ro.* .got .got.*) } :ro
    .preinit_array : {
        PROVIDE_HIDDEN(__preinit_array_start = .);
        KEEP(*(.preinit_array))
        PROVIDE_HIDDEN(__preinit_array_end = .);
    } :ro
    .init_array : {
        PROVIDE_HIDDEN(__init_array_start = .);
        KEEP(*(SORT_BY_INIT_PRIORITY(.init_array.*))) KEEP(*(.init_array))
        PROVIDE_HIDDEN(__init_array_end = .);
    } :ro
    .fini_array : {
        PROVIDE_HIDDEN(__fini_array_start = .);
        KEEP(*(SORT_BY_INIT_PRIORITY(.fini_array.*))) KEEP(*(.fini_array))
        PROVIDE_HIDDEN(__fini_array_end = .);
    } :ro
    .tdata : { *(.tdata .tdata.*) } :ro :tls
    .tbss : { *(.tbss .tbss.* .tcommon) } :ro :tls
    . = ALIGN(CONSTANT(MAXPAGESIZE));
    .text : { *(.text .text.*) } :text
    .init : { *(.init) } :text
    .fini : { *(.fini) } :text
    . = ALIGN(CONSTANT(MAXPAGESIZE));
    .data : { *(.data .data.* .sdata .sdata.*) } :data
    .bss : { *(.bss .bss.* .sbss .sbss.* COMMON) } :data
    _end = .;
}
