// library.c: libw0.so, libw1.so and libw2.so differ only in the number W. The names are our own: dlsym would find step of glibc.
__attribute__((noinline)) long w_step(long x) { return x * (W + 2) + 1000 + W; }
__attribute__((noinline)) long w_twice(long x) { return w_step(w_step(x)); }
__attribute__((noinline, aligned(4096))) long w_far(long x) { return x + 77 + W; }
// The number lies in the instruction itself, and the loop does not leave the library.
static __attribute__((noinline)) long w_inner(void) {
    long x = 111111 + W;
    __asm__ volatile("" : "+r"(x));
    return x;
}
__attribute__((noinline)) void w_spin(volatile long *cell) {
    while (!cell[0]) cell[1] = w_inner();
}
void *w_place(void) { return w_inner; }
// The same number in a loop of direct calls alone: each round throws away
// its return address, and by itself such a loop never leaves the ready code.
#define TEXT_(x) #x
#define TEXT(x) TEXT_(x)
__asm__(".text\n.p2align 6\n.globl w_chain\n.type w_chain, @function\nw_chain: call w_lap\n.p2align 6\n.type w_lap, @function\n"
        "w_lap: mov $111111 + " TEXT(W) ", %eax\nadd $8, %rsp\nmov %rax, 8(%rdi)\ncmpq $0, (%rdi)\njne 1f\ncall w_lap\n1: ret\n");
extern __attribute__((visibility("hidden"))) char w_lap[];
void *w_ring(void) { return w_lap; }
