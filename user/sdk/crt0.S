/*
 * WMOS v25.0.0 Ring-3 C Runtime Startup & Linux x86_64 Syscall Trampolines (crt0.S)
 * Compatible with TinyCC's built-in x86_64 assembler and WMOS static ELF64 loader.
 */
.text
.globl _start
_start:
    xor %rbp, %rbp
    mov (%rsp), %rdi        /* argc */
    lea 8(%rsp), %rsi       /* argv */
    mov %rdi, %rdx
    add $1, %rdx
    shl $3, %rdx
    add %rsi, %rdx          /* envp = argv + (argc + 1) * 8 */
    and $-16, %rsp          /* 16-byte System V stack alignment before call */
    call __wmos_crt_start
    mov %rax, %rdi
    mov $231, %rax          /* SYS_EXIT_GROUP */
    syscall
1:
    jmp 1b

.globl __wmos_syscall0
__wmos_syscall0:
    mov %rdi, %rax
    syscall
    ret

.globl __wmos_syscall1
__wmos_syscall1:
    mov %rdi, %rax
    mov %rsi, %rdi
    syscall
    ret

.globl __wmos_syscall2
__wmos_syscall2:
    mov %rdi, %rax
    mov %rsi, %rdi
    mov %rdx, %rsi
    syscall
    ret

.globl __wmos_syscall3
__wmos_syscall3:
    mov %rdi, %rax
    mov %rsi, %rdi
    mov %rdx, %rsi
    mov %rcx, %rdx
    syscall
    ret

.globl __wmos_syscall4
__wmos_syscall4:
    mov %rdi, %rax
    mov %rsi, %rdi
    mov %rdx, %rsi
    mov %rcx, %rdx
    mov %r8, %r10
    syscall
    ret

.globl __wmos_syscall6
__wmos_syscall6:
    mov %rdi, %rax
    mov %rsi, %rdi
    mov %rdx, %rsi
    mov %rcx, %rdx
    mov %r8, %r10
    mov %r9, %r8
    mov 8(%rsp), %r9
    syscall
    ret
