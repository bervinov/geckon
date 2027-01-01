# The Linux kernel of geckon, 7.3.11-geckon

Three files for the virtual machine, from one build of one source tree. `guest/build.sh` downloads them and compares their
sums with `guest/modules/kernel.sha256`. If a sum differs, it stops with an error. It does not fall back to another kernel.
The sums of the sources in this folder are in the same file, those of the small programs (`geckon-*.c`, `runc.c` and two more in
`guest/listen` and `guest/copier`) in `programs.sha256`: if a source has changed since the last build, `guest/build.sh` stops as well.

| File | What | Size |
|---|---|---|
| `Image` | the kernel | 25.7 MB |
| `modloop` | all 810 modules, FEX, which runs programs for Intel, and a program of 197 bytes to check it, squashfs | 14.7 MB |
| `drivers` | the 39 modules that every start needs, a cpio for the initrd | 1.6 MB |

## What it is built from

- **Source:** Linux 7.3.11, <https://cdn.kernel.org/pub/linux/kernel/v7.x/linux-7.3.11.tar.xz>,
  SHA-256 `8113b22d40f3b971283e134e5c666b3ad7f3874d9c1e9bbc0356ca3ff6cfc65e`, the same as in `sha256sums.asc` on kernel.org.
- **Settings:** those of the Alpine Linux 3.25.1 kernel for virtual machines,
  <https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/aarch64/netboot-3.25.1/config-7.3.9-0-virt>,
  SHA-256 `aaf071e38a1b1872b5a582e61b3bab04e55543111ebdacc68461b7821814b921`, with the changes below. The complete difference
  is in `config.diff`, and the build stops if it comes out different.
- **Changes**, all in this folder: `kernel.patch` (the kernel itself, two of its fixes are from Alpine), `geckon.patch`
  (`fuse`, `virtiofs`, `virtio_blk`), `virtio-fs-sync.patch` (`virtiofs`, by an author of libkrun), `virtio-net.patch`
  (`virtio_net`, `virtio_mmio`), `geckon_idle.c` and `geckon_idle.h` (a driver of our own), `geckon_x86.c` and `geckon_x86.h` (another one, for
  programs for Intel), `geckon_pulse.c` (the third one, for an idle Redis).
- **FEX:** the release FEX-2612.1 with our changes in `guest/x86/fex.patch`. `guest/x86/build.sh` builds it, see `THIRD_PARTY.md`.
- **Compiler:** the one of the `alpine:3.25` image, now GCC 15.2.0-r9 with binutils 2.45.1-r1.

## How to repeat the build

On Linux or macOS on arm64, with any running Docker and 6 GB free on its disk (the build takes about 5 of them):

    sh guest/x86/build.sh
    sh guest/modules/build.sh

The first script builds FEX, about ten minutes. Without it `modloop` comes out without FEX, and QEMU runs programs for Intel.
The second one downloads both files above, checks their sums, applies the changes, builds everything in a container and
puts the three files into `guest/build`. It took 31 minutes on 3 cores of an M4 Pro. `JOBS=n` limits the cores. An interrupted
build continues where it stopped, and after a change in one driver only that driver is rebuilt, 1.5 minutes. The tree stays in
the Docker volume `geckon-kernel`: remove it to start from scratch. `sh guest/modules/build.sh programs` builds only the small
programs, in seconds.

The date, the names, the paths and the random seed are fixed, so that one build can be compared with another. GCC does not
always repeat its debug information, and the linker counts the build ID from that too. So the script counts the ID of `Image`
again, from the finished file, and the modules have none. The expected sums are in `guest/modules/kernel.sha256`. The code came
out the same to the byte in two builds in empty volumes on 27 December 2026, with `JOBS=6` and `JOBS=4`, gcc 15.2.0-r9 and
binutils 2.45.1-r1 of Alpine. At the end the script prints `done, the sums are the same` or writes the new sums there. So the
check is

    git diff --exit-code guest

If the sums differ and the source does not, Alpine has most likely updated the compiler in 3.25. Then check the new kernel and
commit the new sums.

**In GitHub Actions** the workflow `kernel.yml` does the same on `ubuntu-24.04-arm`, compares the sums, and puts the files into
a draft of a separate release, `kernel-7.3.11-3`, with the sources next to them. Publish it before the release of geckon,
`guest/build.sh` downloads the kernel from there:

    gh release edit kernel-7.3.11-3 --draft=false --latest=false

With `--latest=false` the link `releases/latest`, where `install.sh` looks for a new version, still leads to geckon.

## How it differs from the kernel of Alpine, and why

| Change | Why | What we give up |
|---|---|---|
| `SHADOW_CALL_STACK` instead of `ARM64_PTR_AUTH_KERNEL` | The kernel of Alpine signs return addresses and for that changes a key of the CPU at every entry and exit, about a sixth of an empty system call. A shadow stack keeps the addresses in separate memory instead. | A little: both guard against an overwritten return address, but who can already read and write all memory of the kernel may find the second stack. It takes 4 KB of memory per thread. Programs that sign their own return addresses still can. |
| `-foptimize-sibling-calls` | A packet between two containers goes through up to 57 nested functions, an M4 remembers about 60 return addresses, and beyond that it guesses none of them. With this flag the depth is 42. | `perf` and crash reports do not show the wrapper functions. |
| `DT_HASH` in the vDSO | Programs built with musl older than 1.2.6 find the fast clock functions only through it. | Nothing. |
| A mask instead of `CSDB` for the number of a system call | Even after the check the CPU may guess the number wrong and read outside of the table (Spectre v1). Linux makes it wait there with `CSDB`, 36 cycles on an M4, twice for every call of a container: at the table of calls and at the bitmap of seccomp. Both now have 512 entries, and the number is cut to 9 bits, so nothing outside of them can be read, whatever the CPU guesses. | Nothing. |
| seccomp looks into its cache first | A call that the filter allows in any case is found before its arguments are copied for the filter. | Nothing, the answer is the same. |
| A call that the filter of Docker does not know does not exist | Docker keeps some system calls from containers with a filter (seccomp). To a call newer than the filter, `runc` answers "there is no such call", and the program takes another way. `crun`, which starts ordinary containers here, answers "not permitted", and a program could give up. Now Linux answers for both of them as `runc` does. | Nothing: such a call is refused either way. |
| Copies of 1 KB and more go in pairs of registers | `read`, `write` and messages between programs copy between the kernel and the program. Linux does it with instructions that move 8 bytes and obey the rights of the program. An M4 moves pairs of 16 bytes twice as fast: a file in memory is read in 9-19 % less time and written in 15-28 % less, and a program that sends itself 16 KB over TCP needs 15 % less. Data on its way out of the virtual machine still goes in the old way: the Mac reads it on another processor, and after the fast copy that takes a tenth longer. | Memory that a program maps for execution only can be read by the system calls of that same program: it can `write` its own code out. Other programs and containers see no more than before, and an address of the kernel is still refused. On a processor with keys or tags of memory (POE, GCS, MTE) the old way stays, so they hold. |
| No `ARM64_CNP` | With it, processors may share the entries of their address translation caches, and for that Linux writes one more register, with a barrier, at every switch from program to program. | On a processor that does share them, a few more misses. An M4 Pro shows none: one to eight threads that read 8 to 512 MB at random are as fast as before. |
| No `PREEMPT_DYNAMIC` | It lets you choose at boot when a program may be interrupted inside the kernel. The choice itself stays that of Alpine, `PREEMPT_LAZY`, but it is made at build time, and readers of shared data (RCU) need no function calls any more. | The boot parameter `preempt=`. |
| `LIST_HARDENED` without `DEBUG_LIST` | The same checks of linked lists, but in place instead of a call for each. | A shorter message when a list is broken. |
| No `SCHED_CORE` | It is for processors with two threads per core, a Mac has none, and Linux refuses to use it there. | Nothing. |
| No `ARM64_ERRATUM_1463225` | A workaround for a fault of the Cortex-A76, which Linux looks at in every system call. | Nothing. |
| Keys of programs are written only if they differ | At a switch Linux writes ten registers with the keys that a program signs its pointers with. Threads and children of one program have the same keys. | Nothing. |
| Three shortcuts in the scheduler | Work that every switch did with no result, see `kernel.patch`. | Nothing. |
| A lock goes to whoever is running, not to the first in a queue | Linux keeps a fair queue at a lock of the kernel. Each processor of this Linux is a thread of the Mac, and a busy Mac stops it for milliseconds. When that happens to the first in the queue, all the others wait although the lock is free. In a virtual machine on x86 Linux does without the queue, on arm64 it did not. Others have met the same: [microsandbox](https://github.com/superradcompany/microsandbox/issues/2450) on a Mac, [WSL](https://github.com/microsoft/WSL/issues/42200) on Windows. | Nobody is promised a turn: while a lock is busy without a break, the unluckiest processor waited up to 0.7 s in our test instead of 0.3. `qspinlock.fair=1` on the kernel command line, or the same in `/sys/module`, brings the queue back. |
| Accounting of kernel memory without calls | Every message in a socket takes two objects from the kernel, and each is charged to its container. While the processor has memory already charged to that container, this now takes a few instructions instead of five functions and two locked additions. | Nothing: the sums and the limits are the same. |
| The check of copies looks first where nearly everything lies | Linux checks that a copy does not leave its object (`HARDENED_USERCOPY`), and for that finds out what memory it is. Now it first compares the address with the largest region of memory instead of a search in a list. | Nothing, all checks stay. |
| A connection keeps one accounted page | TCP returned the memory of each message to the container and asked for it again for the next one. | Up to 4 KB per connection stay charged to the container while it is open, and only while all connections together take less than some 4 MB. |
| Packets of up to 512 KB between containers | Containers of one network hand each other packets in memory, no cable limits them to 64 KB, and one large packet costs as much as a small one on its way through veth and the bridge. | An `iptables` rule of the kind `-m length` does not see packets over 64 KB. As soon as a real card is in the bridge, or a gateway on the way, everything is as in Alpine. |
| A long write into a pipe copies before it takes the lock | Writer and reader copied in turn, because each did it under the lock of the pipe. Now a write of 32 KB or more fills its pages first, and both copy at the same time. Shorter writes go the old way, and so does the promise that 4096 bytes stay whole. | A writer that waits for room may hold 64 KB more than the size of the pipe. |
| `sendfile` between files takes up to 1 MB at a time | It took 64 KB, and in a folder of the Mac each portion is a request to the Mac. `cp`, `docker cp` and `COPY` go this way. | Nothing. Sockets and pipes get their data as before. |
| `compact_memory` looks at every page | geckon asks for it before it gives memory back to the Mac. After five blocks without room Linux looked at one page in 32 only and missed nearly all holes. | It takes a little longer, only in this case. |
| A name that cannot be created is looked up with a mark | To create a folder in a folder of the Mac, Linux asks twice: is there such a name, and create it. The Mac refuses a name that exists, so our `fuse` leaves out the first question. Where nothing can be created, as in a read-only folder, only that question tells that the name exists, and the mark keeps it. | Nothing. |
| Huge pages only for programs that have grown | In a large program pages of 2 MB save time, but the first byte takes all 2 MB from the Mac. Small programs touch a few bytes in several of them. Now a program gets them when it has 8 MB of its own memory, or at once if it asks with `MADV_HUGEPAGE`. 20 idle Redis have 3.0 MB of their own each instead of 8.3, and the virtual machine grows on the Mac by 38 MB instead of 159. | The first 8 MB of a program come in pages of 4 KB, `khugepaged` may join them later. The first touch of 512 MB takes 6.6 ms instead of 5.3, once per program. Random reads, `memcpy` and Postgres stay within the spread of the measurement (medians within 2.3 % either way), and so did a JVM with a heap of 1 GB, `tsc` and Redis with 16 MB instead of 8. `huge_memory.huge_after_mb=0` gives huge pages to all. |
| Freed memory goes back at once, but not all of it | Linux gives free memory back to the Mac in blocks of 2 MB. What a program has just freed, the next one mostly takes right away, and to fill a page that Linux still has is four times faster than to get one from the Mac. So Linux learns from its mistakes how much to keep: when a program takes a block that the Mac already has and that was given away early, one more is kept from then on, and a block that has rested for ten seconds for nothing makes it one less. What the CPUs hold in reserve goes back too. Zero in `page_reporting_rest_ms` gives back everything, geckon writes it there when a project falls asleep. | A program that takes a lot of memory again and again pays for it once or twice before Linux knows. |
| No `ZERO_CALL_USED_REGS` | With it, every function of the kernel clears the registers it has used before it returns, so that an attacker finds fewer ready pieces of code. Linux itself leaves it off. Without it, small operations such as a new thread, a new connection or a small file take 3-10 % less time. | A little: one of several guards against an attacker who can already overwrite the stack of the kernel. The shadow stack stays. |
| No `GCC_PLUGIN_LATENT_ENTROPY` | It mixes random numbers out of the order in which the kernel runs, for machines that have no other source. A Mac has one, and geckon passes it on. | Nothing. |
| A program that fills its memory in a row gets larger pieces | Up to 256 KB at a time instead of 4 to 16, and only where four times as much right before it is already in use. Small programs take no more memory than before. | Nothing. |
| Four pages of zeros instead of one | Memory that nobody has written to is one and the same page of 4 KB. The first cache of an M4 has places for 16 KB in a row, and lines of a single page pushed each other out. | 12 KB. This helps benchmarks more than people. |
| A long write into a pipe takes the pages that were just read | It took new ones from the allocator for every portion. | A pipe with long writes keeps up to 64 KB while it is open. |
| `ext4` compares the length of a name first | In a folder without encryption there is nothing else to prepare before the comparison. | Nothing. |
| Neighbors talk past the bridge | A TCP segment between two containers of one network goes straight into the socket of the other one, after conntrack and the rules of both containers. | The chains `FORWARD` and `DOCKER-USER` see only the first packets of a connection. `quick_neighbors=off` brings the bridge back. |
| Memory is described when it is needed, off by default | Linux describes every page of 4 KB with 64 bytes and maps it with 8 more, and writes all of that at boot: 216 MB for a machine of 12 GB, although most of it is never needed. With `lazy_memory=on` in the settings of geckon it does so for 4 MB at a time, when that memory is first needed. A minute after the start geckon without containers then took 223 MB on the Mac instead of 426 (one pair of measurements). | `kexec`, a dump of a crashed kernel and hibernation, also with the setting off: they write to memory that they did not ask for, so they cannot live with it. geckon does not use them. With `on`, the first use of new memory costs a little more, by our estimate 1-2 %. |
| A file that gives its blocks away counts as changed | With `EXT4_IOC_MOVE_EXT`, as `e4defrag` does, the contents of a file change, but its change counter stayed the same. The ready code for programs for Intel relies on that counter. | Nothing. |
| A driver for programs for Intel | QEMU gives a program memory wherever Linux finds it, on arm64 right below 2^48. An address on Intel has 47 bits, and jemalloc (Redis) and the garbage collector of Go keep something else in the rest of a pointer, so they crashed ([QEMU 2560](https://gitlab.com/qemu-project/qemu/-/work_items/2560)). The driver lowers the place where Linux starts to look for room by 2^47, only for a process that has just become QEMU. With `intel=fex` it keeps the memory order of Intel while a processor runs such a program, so that FEX need not spell it out in every instruction, and hands out code that is already translated. Other programs run as before. | With `intel=fex` file leases (`F_SETLEASE`) are off in the whole virtual machine, see `SECURITY.md`. |
| No video, sound, USB, Ethernet cards, ATA, two SCSI cards, Hyper-V | A virtual machine on a Mac does not have this hardware: 67 modules and 3.8 MB less. | A driver for it cannot be loaded. |
| Modules without a signature | A private key cannot be published, and a random one would make the build impossible to repeat. The kernel of Alpine accepts unsigned modules as well. | The log says once that the kernel is tainted. |
| Modules not compressed one by one, debug information compressed | `modloop` compresses them together, and the build needs less disk. | Nothing. |
| Our drivers | Fewer exits from the virtual machine for files, disk and network. `fuse` also tells geckon which files and folders programs watch, so that it can watch them on the Mac. See the comments at the top of `build.sh`. | |
| A module for Redis that nobody talks to | Ten times a second a Redis server counts its memory. Versions 7.4 to 8.2 and Valkey 8.0 ask their allocator for every number by a name that they put together as text, and that is nine tenths of the work of a silent server. If it has read and written nothing and has hardly worked since the last count, the module returns from that function at once. It finds it by its name, `cronUpdateMemoryStats`, in the symbols of the program, and leaves all other programs alone. | The numbers about memory in `INFO` of a silent server may be up to ten seconds old, `used_memory` is always exact. `quiet_redis=off` turns it off. |
| Our idle driver starts a thread where its waker is about to sleep | A server with one thread answers and waits for the next request. Linux starts the client that it has woken on another CPU, and the Mac needs tens of microseconds to wake one. If the waker usually falls asleep within 50 µs (`soon`), the client now waits for its CPU. A thread that wakes another one through a futex mostly goes on, it has only unlocked something, so here the driver first wants to see eight times in a row that it falls asleep within 15 µs (`futexes`). In our test Node read many files one after another in 18 % less time, and a Java queue went there and back in 28 % less. If the other CPU is still looking out for work, it takes the client at once, and two CPUs also have two caches, so then only two programs that do nothing but talk to each other stay on one CPU (`at_once`). | When the driver is wrong, the client starts a few microseconds later. A thread that is wrong more often than once in thirty times is not believed any more. |
| Our idle driver keeps small work on one CPU | Eight clients that asked one server something every few milliseconds sat on eight CPUs, and each question woke two or three of them. Now whoever is woken runs on the CPU that is awake anyway if the other CPU would have to be woken, this one is less than half busy (`calm`), its task has lately fallen asleep within 200 µs after waking somebody (`go`), and the woken one has lately run for no longer than 50 µs at once (`brief`). Both are means of the last times, and a task that needs four times as long more often than once in thirty times is not trusted at all. In our test such a project took 11 % of a CPU instead of 20 %, or 23 % instead of 59 % if it also writes a log, and Postgres wrote 15 % more for eight clients. The first version of this rule had no `brief`: eight processes of a site that got a request each at the same moment shared one CPU and answered 1.7 times slower. Threads of one program that wait for each other's lock in the kernel, as they do to take and to return memory, stay together at any load (`locks`): four of them took and returned 4 KB 1.5 times as often. | When the driver is wrong, a thread waits for its CPU although another one is free: usually less than 0.2 ms, at worst a few milliseconds, until Linux takes the CPU away from the other thread. |
| Our idle driver can wait in `WFE`, turned off for now | A CPU that has just had work looks out for more for up to 0.1 ms before it goes to sleep, because the Mac needs tens of microseconds to wake it. Watches in vain may not cost more than all of them have saved (`pays`). It looks in a loop at full speed. With `doze=Y` it stands still instead, until another CPU calls it or about a microsecond has passed. On a Mac with nothing else to do, four programs that talk to another container with pauses of 50 µs then took 2.4 W instead of 6.0 W, and an answer 3.0 µs instead of 3.5 µs. On a Mac whose cores were all busy with other work we saw no saving, and could not show that it does no harm: a program that keeps calling the other CPUs (`membarrier`, moving from one to the next) got a third fewer calls done with it in a short test, and 5 % fewer in a longer one, which may be chance. So `init` loads the driver with `doze=N`. | With `doze=N`, only that saving. With `doze=Y`, a short answer through a port takes up to 3 % longer, and Activity Monitor can show a higher percentage, because the Mac counts a CPU that stands still as busy. No wakeup was lost with it in 2.5 million, and if the Mac takes too long to end such a wait, the driver goes back to the loop by itself and says so in the kernel log. To turn it on until the next start: `docker run --rm --privileged alpine sh -c 'echo Y >/sys/module/geckon_idle/parameters/doze'`. |

Everything else is as in Alpine, all other guards included, and so are the file systems, network protocols and
`iptables` and `nft` modules. One guard of Alpine, `init_on_alloc`, is turned off when geckon starts the kernel, see
`SECURITY.md`.

## What the GPL requires

Linux, its modules and the changes to them are under GPL-2.0. Whoever offers these three files for download must offer the
complete source at the same place, for as long as the files are there:

1. `linux-7.3.11.tar.xz` and `config-7.3.9-0-virt`, unchanged. `kernel.yml` attaches both to the kernel release.
2. `guest/modules` as it was for this build: the patches, `geckon_idle.[ch]`, `geckon_x86.[ch]`, `geckon_pulse.c`, `config.diff` and `build.sh`. GitHub adds the
   source code of the repository to every release by itself, so the tag of the kernel release must point to that commit.
3. The archive of geckon contains the same kernel, so its release needs the sources too: `licenses/sources.sh` puts all of the
   above into `geckon-VERSION-sources.tar`.

A link to kernel.org alone is not enough. The text of the license is in `licenses/GPL-2.0.txt`. The notice that the files were
changed, and when, is in `THIRD_PARTY.md`.
