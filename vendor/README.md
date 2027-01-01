# What is changed in libkrun and why

`krun-devices` is part of libkrun 2.0.0: the virtual disk, network, folders, vsock and memory. Here is a copy of it with our changes, the rest of libkrun comes from crates.io as it is. `krun-devices.patch` shows everything that is changed.
The license is the same, Apache-2.0, and every changed file says in its first line that it was changed.

## Why we cannot do without changes

libkrun expects that a program gives it a disk, a folder and a socket, and then it does everything itself. We need things that it has no place for:

- to learn that a file in a folder on the Mac has changed before a container asks about it;
- to accept a connection to a port before the container does, while the project sleeps;
- to answer a short request in the same thread that brought it: waking another thread takes longer than reading a file;
- to give macOS the memory that Linux does not need any more;
- to tell macOS that the user is waiting for an answer.

## How the changes are made

Our own code is in new files. The files of libkrun have only hooks to it, marked `geckon:` in a comment. The program connects through static variables, libkrun reads them once, when the virtual machine starts:

| Hook | Who sets it | What it gives |
|---|---|---|
| `virtio::fs::BACKEND` | `src/share.rs` | we serve requests to Mac folders, not the server from libkrun |
| `virtio::net::wire::START` | `src/net.rs` | the program itself becomes the network card, with no socket in the middle |
| `virtio::vsock::ARRIVED` | `src/share.rs` | we are called before every message from the Mac: Linux first learns about edits of files, then about what follows from them |
| `virtio::block::GROWS` | `src/vm.rs` | care with the order of writes while the file system of Linux grows |
| `group`, `due` | `src/vm.rs`, `src/net.rs` | the virtual machine gets its own share of the CPU, and fast cores while somebody waits |

## File by file

Paths are from `krun-devices/src`. "New" means that libkrun has no such file.

### Disk: the promise of fsync lives here

| File | What | What checks it |
|---|---|---|
| `virtio/block/direct.rs`, new | requests to the disk. What can be taken from memory is done at once in the CPU thread, the rest waits in separate threads. The order is here too: what must reach the disk before what. And what the Mac has no room for waits here until there is some (`Disk::wait`) | `direct_test.rs` |
| `virtio/block/dirty.rs`, new | what macOS still holds in memory. Before a flush it sends this to the disk with many threads at once, because `F_BARRIERFSYNC` writes pieces one by one | tests in the file itself |
| `virtio/block/ahead.rs`, new | space on the disk in advance for a file that grows. Without it every new piece would cost a transaction of APFS | tests in the file itself |
| `virtio/block/window.rs`, new | the disk image in memory, read-only: Linux reads files without a request to the device | tests in the file itself |
| `virtio/block/device.rs` | how a flush ends (`DiskProperties::sync` and `order`), a failed flush is for good (`give_up`), the short way `Aside` and the list of macOS versions where it was checked | `direct_test.rs` |
| `virtio/block/worker.rs` | a flush from the old path goes through the same check | |

The first flush that fails is final: macOS reports an error once, and after that treats the pages as clean. So every later fsync in a container returns an error until the next start. A full Mac is the only exception (`is_full`): there macOS keeps the pages and says the same to every flush, until all of them are on the drive.

### Mac folders

| File | What |
|---|---|
| `virtio/fs/backend.rs`, new | the contract between the device and the one that serves the folder |
| `virtio/fs/device.rs`, `worker.rs` | a request is done in the CPU thread that sent it. While the CPU sends short requests one after another, a separate thread watches the queue, so there is no need to leave the virtual machine |
| `virtio/fs/device_tests.rs` | two tests of `device.rs`: how long the CPU rests from polling, and whether the time when the thread did not run is counted |

### Network

| File | What |
|---|---|
| `virtio/net/wire.rs`, new | two queues of the network card right in the hands of the program |
| `virtio/net/device.rs`, `virtio/queue.rs` | they turn on `wire` and put a frame of several pieces so that the driver sees it only as a whole |

### vsock: docker commands

| File | What |
|---|---|
| `virtio/vsock/unix_proxy/unix.rs` | the socket of the program is passed as a whole (`take_over`), large pieces go at once, we can see that the user is typing in `docker exec -it`, connections are not lost when network memory is short |
| `virtio/vsock/unix_proxy/mod.rs` | the count of what was read does not go back if two threads of Linux sent packets out of order |
| `virtio/vsock/device.rs`, `packet.rs`, `mod.rs` | short messages right in the CPU thread, the notice `ARRIVED` |
| `virtio/vsock/muxer_thread.rs` | the thread that waits for sockets joins our group of threads and records how many sockets waited for it at once. If the Mac has no room even for a socket, it is made when there is some (`patiently`) |

### Memory and CPU

| File | What | What checks it |
|---|---|---|
| `virtio/balloon/macos.rs`, `device.rs` | gives memory back to macOS in pieces of 16 KB, not only of 2 MB | tests in the files themselves |
| `again.rs`, new | a CPU of Linux came to a page that macOS does not have right now: the instruction is repeated and does not get a made-up answer | tests in the file itself |
| `group.rs`, new | a group of threads of our own, so that a build in the next terminal does not share one part of the CPU with the virtual machine | tests in the file itself |
| `due.rs`, new | the contract with the macOS scheduler: from a question to its answer threads go to fast cores, with no questions to efficient ones | tests in the file itself |
| `legacy/vcpu.rs` | Linux sees that the CPU has a fast clock (FEAT_ECV) and reads the time without an extra stop | |

### Small things

`virtio/console/process_tx.rs`: if the Mac has no space left, the log loses lines, but Linux does not stop. `legacy/rtc_pl031.rs`: only a test, it failed every eighth time, because the clock of a Mac ticks once in 42 ns. `bus.rs`, `lib.rs`, `virtio/device.rs`, `virtio/mmio.rs`, `virtio/*/mod.rs`: they connect all of the above.
`balloon/linux.rs`, `balloon/windows.rs`, `balloon/test_util.rs`: only new parameters of common functions, without them these files would not build.

## How to check

```
make test                      # runs the tests of this crate too
sh vendor/update.sh --check    # the crate from crates.io and krun-devices.patch together give exactly this folder. Needs the internet
```

## How to change and update

After any change: `sh vendor/update.sh`. The script downloads the original crate, checks its checksum, adds the note to the changed files and builds the patch again.

A new version of libkrun: unpack the new crate next to this folder, apply `krun-devices.patch` to it (`patch -p2`), sort out what did not apply, put it in place of the old folder, change `version` in `Cargo.toml` of the project and `sum` in `update.sh`, run the script,
then `make test` and `make check`. Most hooks are in `virtio/fs/device.rs` and `virtio/vsock/unix_proxy/unix.rs`, expect the differences there.

Some of this is useful to others and worth offering to the authors of libkrun: the log when the disk is full, the count of what was read in vsock, a queue of connections longer than five, the repeated instruction, the fast clock. The rest is tied to our Linux drivers.
