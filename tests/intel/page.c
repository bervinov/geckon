// page.c prints a number. The function that computes it has its own page in the file, and trick.c replaces this page
#include <stdio.h>
__attribute__((noinline, aligned(4096))) unsigned number(unsigned x) { return x ^ 0x5ca1ab1e; }
__attribute__((aligned(4096))) int main(void) {
    volatile unsigned x = 0;
    printf("%x\n", number(x));
    return 0;
}
