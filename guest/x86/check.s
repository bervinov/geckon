# A program for Intel of 197 bytes. geckon-start asks FEX to run it before it trusts FEX with containers: integers, SSE, x87, a call and
# two system calls. It prints ok if the square root of 1000000 is the same everywhere. build.sh makes the program from .text alone, so the
# headers are written here too.
.intel_syntax noprefix
.set at, 0x400000
start:
    .ascii "\177ELF\2\1\1"                  # 64 bits, little endian
    .zero 9
    .short 2, 62                            # an executable for x86-64
    .long 1
    .quad at + code - start, 64, 0          # entry, program headers, no section headers
    .long 0
    .short 64, 56, 1, 0, 0, 0
    .long 1, 5                              # load, read and execute
    .quad 0, at, at, end - start, end - start, 4096
code:
    mov ebx, 1000
    xor eax, eax
1:  lea eax, [rax + rbx * 2 - 1]            # the sum of the first n odd numbers is n * n
    dec ebx
    jnz 1b
    cvtsi2sd xmm0, eax
    sqrtsd xmm0, xmm0
    cvttsd2si ecx, xmm0
    push rax
    fild qword ptr [rsp]
    fsqrt
    fistp qword ptr [rsp]
    pop rdx
    cmp ecx, edx
    jne 2f
    cmp ecx, 1000
    jne 2f
    call 3f
    .ascii "ok\n"
3:  pop rsi
    push 1
    pop rdi
    mov eax, edi
    push 3
    pop rdx
    syscall                                 # write(1, "ok\n", 3)
2:  xor edi, edi
    mov eax, 231
    syscall                                 # exit_group(0)
end:
