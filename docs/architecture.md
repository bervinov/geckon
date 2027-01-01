# How geckon works

[geckon](../README.md) · [All pages](README.md)

For someone who has just opened the code: what the parts are, how a request, a write to the disk and an edit of a file go through them, what each part promises and where that is checked. Unknown words are explained [at the end](#words).

- [What it is made of](#what-it-is-made-of)
- [A request to a port](#a-request-to-a-port)
- [Neighboring containers](#neighboring-containers)
- [A write with fsync](#a-write-with-fsync)
- [Falling asleep and waking up](#falling-asleep-and-waking-up)
- [An edit of a file on the Mac](#an-edit-of-a-file-on-the-mac)
- [Changes made by a container](#changes-made-by-a-container)
- [A docker command](#a-docker-command)
- [Memory](#memory)
- [Other parts](#other-parts)
- [Where things are](#where-things-are)
- [Other people's code](#other-peoples-code)
- [Promises and checks](#promises-and-checks)
- [What is easy to break](#what-is-easy-to-break)
- [Words](#words)

## What it is made of

<p><picture>
  <source media="(prefers-color-scheme: dark)" srcset="img/arch-overview.dark.svg">
  <img alt="The processes of geckon and what goes between them: the service, the virtual machine and the Linux inside it" src="img/arch-overview.light.svg" width="900">
</picture></p>

Two processes run, both from the same program `geckon`:

- **The service**, `geckon daemon`. It keeps the Docker socket, watches which containers are running, opens their ports on the Mac and decides who sleeps. It does not see the data that goes through the ports, except for https, which it decrypts itself.
- **The virtual machine**, `geckon vm`. Linux runs in it, and it does everything that Linux takes for hardware: the network card, the disk, the folders of the Mac. It has to be a separate process because libkrun ends the process together with Linux.

The Linux inside is put together from well-known parts: kernel 7.3 with [our changes](../guest/modules/README.md), packages of Alpine and the real `dockerd`. Entirely ours are the start scripts ([guest/initrd](../guest/initrd)) and a few small programs named `geckon-*`.

The window and the icon in the menu bar, `geckon.app`, are a separate program in Swift, in the folder `app`. The app from the disk image also has the `geckon` program and the Linux files inside. Everything it shows it asks from the command `geckon status --json` and from Docker through `docker.sock`. geckon does not depend on it.

The processes are connected like this:

| What | What for |
|---|---|
| `~/.geckon/docker.sock` | the `docker` command comes here, the service listens |
| `vm-docker.sock`, `control.sock`, `helper.sock` in the same folder | the service talks to Linux through them: to `dockerd`, to the script `geckon-ctl` and to the helper `geckon-helper`. The virtual machine listens, inside these are the vsock ports 2375, 1 and 2 |
| a pair of sockets, descriptor 3 | the service hands the virtual machine ports that are already open, and commands for the network: "hold new clients", "let them in". Back come the news that somebody has used a port |
| `geckon.lock` | locked while at least one of the two processes is alive. The virtual machine gets it at its start, so there cannot be a second one on the same disk, even if the service has been killed |

`geckon start` checks the Mac, starts the service and waits until Docker answers. The service prepares the disk at the first start and starts the virtual machine. The other commands ask the service through the same `docker.sock`, at addresses that begin with `/geckon/`.

## A request to a port

<p><picture>
  <source media="(prefers-color-scheme: dark)" srcset="img/arch-port.dark.svg">
  <img alt="The way of a request to a port of a container: the client, the service, the virtual machine, Linux" src="img/arch-port.light.svg" width="900">
</picture></p>

The service opens the port, but the virtual machine accepts the connections: it gets the listening socket itself (`ports.rs`, `net.rs`). So there is not a single extra process between the browser and the container. Only https goes through the service, which decrypts it.

- **Accepting.** The thread `door` ([src/net/door.rs](../src/net/door.rs)) runs with real-time priority: the queue of new connections in macOS is short, 128, and on a busy Mac it would overflow.
- **The network.** Linux has no real network card. `net.rs` takes apart the frames it sends and answers it the way a gateway and a distant server would. To Linux a connection from the Mac looks like one from 192.168.127.1, and from there ordinary Docker takes it further. This needs no administrator rights, and a VPN on the Mac works by itself.
- **The data.** To the Mac it goes right from the memory of Linux. In the other direction the virtual machine reads ahead from the socket, up to 4 MB, and puts what it has read into the buffers of the network card after it has let the common lock go (`Piece` in `net/work.rs`).
- **Names.** Questions of DNS are answered by the service of macOS, so a container sees names from a VPN too. The question stays open: if the address changes, the service says so, and while it is silent, the virtual machine answers the same question at once (`Lines` in `dns.rs`). An answer lives no longer than its owner has allowed, and never longer than a minute.
- **The addresses** `http://service.project.localhost` are the work of `names.rs` in the service: it reads the name out of the request without taking it from the socket, and hands the virtual machine the socket of the client itself. Names that are not ours are refused, or any site could reach your containers through its own DNS.
- **The local network** is closed until `lan=on`. With it `lan.rs` lets in only neighbors in the same network.

## Neighboring containers

The usual way from a container to its neighbor is long: IP, a pair of veth, the bridge, another pair of veth and IP again, and twice in between Linux puts the work off for later. Yet both sockets live in one kernel.

So the two ends of such a connection find each other when it is set up, and from then on TCP puts its segments right into the socket of the neighbor (`tcp_door` in [kernel.patch](../guest/modules/kernel.patch), item 29). It is still TCP, with its numbers, windows, acknowledgments and repeats, only the road is shorter. Any segment may take the usual road. It does when:

- the socket of the neighbor is busy, or the connection is ending;
- somebody looks at the packets: `tcpdump`, `tc`, XDP, a BPF program;
- the container itself has rules of iptables. A rule added in the middle of a connection works at once.

Rules of the bridge, that is the chains `FORWARD` and `DOCKER-USER`, decide about a connection by its first packets and do not see it after that, as with flow offload in nftables. If you need every packet there, `quick_neighbors=off` helps.

## A write with fsync

<p><picture>
  <source media="(prefers-color-scheme: dark)" srcset="img/arch-fsync.dark.svg">
  <img alt="The way of a write with fsync: a program, ext4, the virtual machine, the disk file, the drive" src="img/arch-fsync.light.svg" width="900">
</picture></p>

The disk of Linux is one file, `~/.geckon/disk.img`, with ext4 in it. An ordinary write stays in the memory of Linux. What matters is what happens at `fsync`:

1. ext4 sends the data and the records of its journal, and the commit record last. That one is marked as a barrier: everything before it has to be on the drive earlier than it.
2. `direct.rs` copies the data into the disk file right from the memory of Linux, without a buffer in between.
3. Before the commit record comes a flush. First, what macOS still keeps in memory goes to the drive, many pieces at once (`dirty.rs`), then `F_BARRIERFSYNC` fixes the order.
4. The commit record is written, and a second flush fixes it too. Only after that does `fsync` in the container report success.

`F_BARRIERFSYNC` does not wait until the drive has emptied its own memory. So after a power cut the file system and the database should be intact, but the very last moments may be lost. The command that does wait (`F_FULLFSYNC`) is what geckon calls where there is no barrier.

There is a short way (`Aside` in `device.rs`): `msync` sends the data to the drive, and the barrier is put on a neighboring file in which nothing has changed. APFS then does no extra work. Apple's documentation does not promise this, so it is on only for the versions of macOS on which we have tested it (the list `TRIED`, [what we checked](speed.md#about-fsync)), and never on a plain M1 or M2 (`LITTLE`). Everywhere else geckon makes an ordinary flush.

If a flush has failed even once, every `fsync` after it reports an error until the next start. macOS tells about an error once and then takes the pages for written, so a second try would "succeed" although the data is not on the drive.

**A full Mac** is another matter. An error would be the end for ext4: it gives up its journal and stays read-only until the next start. But nothing is lost yet. A write that macOS refuses still has its data in the memory of Linux. A flush that finds no room (the blocks belong to a snapshot too, so changing them takes new ones) leaves the pages in the memory of macOS, and it says the same to every flush until all of them are on the drive. So such requests wait inside `direct.rs` (`Disk::wait`), and Linux only sees a slow disk. Small reads go on, they need no request (see below), and so do writes to places that the drive already has. A big read waits only when it comes from a CPU whose queue is full of waiting writes. That is why `geckon-cache` takes nothing from Linux meanwhile, unless the Mac is short of memory too: a site goes on answering as long as its program is in memory. After a flush without room new writes wait as well, or they would fill the memory of the Mac. Five times a second geckon looks how much is free, and from 100 MB on everything starts again. Swap does not wait: Linux keeps in memory what it could not put there. Docker writes something at almost every step, so meanwhile no project falls asleep, and `docker ps` does not wait until Docker knows who has just woken up.

With folders of the Mac it is simpler: `fsync` of a file in such a folder is `F_BARRIERFSYNC` for this file (`Share::sync`).

**Small reads** need no request to the virtual machine. The disk file is mapped into the memory of Linux, read-only, and the driver copies from there (`block/window.rs`). A plain M1 or M2 has 64 GB of addresses for everything, so there Linux sees only the beginning of the disk, 49 to 57 GB of it, and geckon copies the rest from its own mapping.

## Falling asleep and waking up

<p><picture>
  <source media="(prefers-color-scheme: dark)" srcset="img/arch-sleep.dark.svg">
  <img alt="How a project falls asleep and wakes up, and what has to be true for that" src="img/arch-sleep.light.svg" width="900">
</picture></p>

A project is the containers that see each other over the network: if only some of them fell asleep, the others would wait for an answer in vain. Usually it is one `compose` project or a single container. Every half a minute `projects.rs` checks who has not been used for long, and `idle.rs` finds out whether the project is busy on its own.

**Falling asleep.** The virtual machine is told to hold new clients of this project, and only then the containers are stopped with `docker pause`. A little later, if the Mac has space, Linux moves their memory to `swap.img`, and the pages that have become free go back to macOS. The last 8 MB of each container stay: they will be needed first.

**Waking up.** The virtual machine holds the client, and Linux does not know about it yet, so the client sees neither a refusal nor half of an answer.

1. `geckon-helper` thaws the containers and waits until their threads fall asleep by themselves again: that means the programs are ready to take requests. It does not wait longer than 3 seconds.
2. The virtual machine lets the clients in.
3. Docker is told last, in the background: its `unpause` takes long, and there is no reason to wait for it.

The opposite order would break health checks: Docker would think that the container is running while it is still frozen.

A project can be woken by a request to a port or an address, by `docker exec` or `docker compose`, and by an edit of its files on the Mac.

## An edit of a file on the Mac

<p><picture>
  <source media="(prefers-color-scheme: dark)" srcset="img/arch-edit.dark.svg">
  <img alt="How an edit on the Mac shows up in a container: the editor, macOS, the virtual machine, the counters, the program" src="img/arch-edit.light.svg" width="900">
</picture></p>

Linux remembers everything it has learned about the files of the Mac, or every `stat` would cost an exit from the virtual machine. So that this memory does not lie, there are counters, shared by `share` and the driver in Linux. When a file changes, its counter grows, and at the next access the driver asks again.

While kqueue watches a file, Linux trusts this for an hour and not for a second: to walk through the folder of a project after half a day is as quick as to do it twice in a row. The exception is a file that a program on the Mac has mapped into its memory (`mmap`). macOS does not tell about the writes there, but it does tell about the mapping, and from that moment such a file is trusted for a second.

Before Linux creates a file or a folder, it does not ask whether the name is free: macOS itself does not give away one that is taken. Before a link, a pipe or a socket it still asks.

macOS tells us about edits: FSEvents watches the folders that containers use, kqueue the files that are in use right now. The second one is there before the call that changed the file has returned.

The main rule here: **Linux learns about an edit earlier than about anything that follows from it.** Before every message from the Mac, be it a request to a port, a docker command or a signal to the helper, the virtual machine goes through the news that are still on their way (`share::arrived`). So "saved the file and reloaded the page" shows the new page, even if there is a millisecond between the two.

For programs that wait for the news themselves (Vite, nodemon) a counter is not enough. For them `folders.rs` passes the edit through `geckon-helper` to the driver, and whoever watches the file gets an ordinary inotify event.

They do not have to wait for FSEvents. It reports a file only 10 ms after it has been closed, and sometimes it breaks and is seconds late for every program on the Mac. So the driver tells the virtual machine about every file and folder that a program has asked to watch, and the program goes on only after the answer. This way even an edit made in the very next moment is not lost. geckon then looks there itself with kqueue (`share/heed.rs`). At most 30,000 files are watched this way, and no more than a sixth of all that macOS allows to be open. The rest and other disks are left to FSEvents. `witness.rs` checks whether it is late, and if it is, `geckon status` says so. `quick_edits=off` turns all this off.

## Changes made by a container

**A long write.** A write of 128 KB or more that starts at the beginning of a page goes to the Mac right from the memory of the program, and in a copy through `sendfile` right from the cache of the file being copied. The driver makes no copy for later reading: that took as much time as the write itself (`geckon_long_write` in `geckon.patch`). The usual way is left for an incomplete page at the end, for a file that somebody has mapped into memory, and for places that are in the cache already.

**Who has changed the file.** After every write a file has a new time, and Linux cannot tell from it who wrote. Ordinary FUSE takes it for somebody else and throws the whole file out of its memory, though it has just written it itself. A database in a folder of the Mac would read itself anew like this after every insert.

APFS counts how many times the contents of a file have changed, and tells this number together with the size and the time. Our own writes we count ourselves. **As long as the difference is the same, nobody but us has changed the file**, and what Linux remembers of it stays. The virtual machine puts this difference into what it says about the file (`share/seal.rs`), and the driver compares it with the last one.

A mistake can only lead to one reading too many:

- a write counts as ours only if all of it has succeeded. After any other one the difference jumps;
- while a write of ours is under way, or the file is mapped into memory on the Mac, the number is unknown. Then the time of the file decides, as before;
- Apple does not promise that the count grows by exactly one, so geckon checks this at every start. If it does not, or the disk is not APFS, everything works in the old way.

**Deleting.** It takes macOS 30-50 µs to delete a file, and `rm -r` on thousands of files waits for nothing else. So from the third file in a row on, geckon first makes sure that the file can be deleted, tells Linux that it is, and two threads of their own do it (`share/posted.rs`). Nobody outside can notice this: until the debt is paid, the virtual machine lets nothing out, neither an answer to another request to the folders, except for reading, nor a single byte to the network or to the Docker socket. So a program on the Mac that hears "done" from a container does not find the file any more. At most 32 files are owed at a time, which is half a millisecond. Large files and files with several names are deleted right away. If geckon itself is killed at that very moment, up to 32 files stay on the Mac although they were said to be deleted.

As long as kqueue watches a deleted file, macOS does not wipe it off the drive. And while it does so, everybody who is creating something has to wait. So geckon stops watching when the containers are no longer busy with names in the folders, but not later than after a second, because until then the space is taken. Files larger than 1 MB are not made to wait.

## A docker command

The service takes the connection and passes it on to `dockerd` (`docker.rs`). On the way it does eight things:

- it remembers which containers were addressed, and wakes those that sleep;
- it answers a repeated `docker ps` itself if nothing has changed since the last time (`list.rs`). The setting `quick_ps=off` turns this off;
- it answers `docker stats --no-stream` in 0.2 seconds: that is the time between two measurements that `dockerd` itself takes (`stats.rs`). The setting `quick_stats=off` turns this off;
- it sends a big log in pieces and not line by line (`logs.rs`);
- it describes a sleeping container as it was before the sleep. To Docker it is paused and unhealthy, and DDEV and the Supabase CLI would take it for a broken one (`projects/portrait.rs`);
- after a sleep Docker calls a container unhealthy until its next healthcheck, and `docker compose up` refuses to start what depends on it. If the container fell asleep healthy, the service answers `healthy` until that check (`mend`);
- for `docker cp` it asks Docker not to compress the files: within one Mac that only costs time (`plain`);
- at `docker exec -it` and `docker attach` it steps aside: it hands the virtual machine the socket itself, and from then on what you type goes without anybody in between.

Lists, numbers and logs come from the service only if it has recognized the whole request. If there is anything unusual in it, such as an unknown header, Docker answers.

The container itself is created by a program that containerd calls. Usually it is runc. In its place we have a small [runc.c](../guest/modules/runc.c). It gives an ordinary container to crun, which does the same faster, and a special one (`--privileged`, processes shared with Linux, users of its own, hooks) to the real runc. If crun could not create a container, runc does. The errors of crun it puts into the words of runc: Docker looks for them to tell the codes 126 and 127. The setting `crun=off` turns this off.

A command of `docker exec -i` gets the pipes of `dockerd` itself, so its input and output go without anybody in between. Usually a process of containerd carries every piece over and has to be woken up for each.

## Memory

The memory of a program that has ended goes back to macOS at once, not after ten seconds. How much to keep for the next program Linux learns from its mistakes: a block that it gave away and needed right after makes it keep one more, a block that has lain there for nothing makes it keep one less (`kernel.patch`, item 24). What the CPUs held in reserve follows.

The cache of files is given back by the script `geckon-cache`: every 30 seconds it asks Linux to forget a quarter of it, what has not been used for a while. When the Mac itself runs short of memory, there is no time for that. The service looks every 5 seconds whether macOS warns about memory: on our Mac with 24 GB the warning came when `memory_pressure` showed 42 % free. Then all of the cache goes back at once (`pressure.rs`): 4.7 GB took half a second. While the shortage lasts, we ask again, less and less often. The names of files in the folders of the Mac weigh little, but to ask for them again is expensive. So for the time of this cleaning the driver keeps up to 32 thousand names in each folder (the parameter `remember`).

A program that fills its memory in a row gets it in pieces of up to 256 KB. More than the usual 16 KB is given only where four times as much is already full, so the others take nothing extra (item 28).

## Other parts

**https.** `geckon https on` makes a certificate authority on the Mac (`https.rs`) and asks macOS to trust it. Any program of this user can steal its key, so the certificate itself says that the authority can vouch only for `localhost` and the names under it. The authority lasts two years. A certificate for a name is made at the first visit to it, lasts 30 days and stays in memory only. The service decrypts the request (`names/secure.rs`) and hands the virtual machine the other end of an ordinary connection. From there it goes the same way as http, and the header `X-Forwarded-Proto` tells the program in the container about https.

**The proxy.** Neither Docker nor the containers know about it. `proxy.rs`, in the process of the virtual machine, carries their connections to ports 80 and 443 over to it. Whether to go to an address through a proxy, and through which one, is decided by macOS, so exceptions and PAC scripts work as in Safari. `proxy.rs` takes the name of the server from the first words of the client: with https it stands at the beginning of the handshake as plain text. It does not decrypt https, it passes it on as it is. A name that only the proxy knows gets an address from 198.51.100.x. Real networks have no such addresses, and this is how `proxy.rs` recognizes the connection.

**Certificates of an organization.** `roots.rs` asks macOS for those that the administrator has added, and at every start puts them into the archive that Linux starts from. Docker trusts them, containers do not get them.

**A new Docker.** Every version of geckon looks once, a minute after the start, whether there is a new Docker, and `geckon update` looks at once. `update.rs` only starts this work, `geckon-update` in Linux does it. It downloads the new programs next to the old ones and checks them. They take their places at the next start of Linux, in whole folders, before any program from the disk runs. The name of one file tells how far this has come, and a name cannot change halfway, so an interruption at any point only leaves the work to the next start. If the new Docker has not shown that it works, that start brings the previous one back.

**Programs for Intel.** Usually QEMU runs them. It gives a program memory wherever Linux finds it, but an address on Intel has 47 bits, and Redis and programs built by Go 1.24 or older keep something else in the rest of a pointer. So our driver `geckon_x86.c` sees to it that QEMU gets only addresses that exist on Intel. With `intel=fex` FEX runs these programs, and the same driver helps it in two ways. The processor keeps writes to memory in the order that Intel programs count on, but only while it runs such a program. And what has been translated once serves all containers: `geckon-x86` makes this translation itself, from the contents of the files, and containers can only read it. Perhaps not every chip can keep that order, so `intel.rs` first tries it in a virtual machine of five instructions, and at every start Linux has FEX run a program of 197 bytes (`guest/x86/check.s`). If either fails, QEMU stays.

**Less memory without containers.** When Linux starts, it describes all the memory it may ever get, and that alone takes 216 MB for 12 GB. With `lazy_memory=on` it does this in pieces of 4 MB, when it comes to them.

**`geckon debug`.** The shell sees the processes, the network and the files of the container, but the limits of the container do not apply to it. Its tools are a small Alpine, one for all containers. It is mounted where only this shell can see it, so nothing changes in the container and nothing stays behind. The container may be hostile: simple commands such as `ls` are our own, and its programs get no more rights from this shell than Docker gives by default, except that they may look into its other processes. While the shell is open, the project does not fall asleep.

## Where things are

**The service**

| File | What is there |
|---|---|
| `src/daemon.rs` | starting and stopping the processes |
| `src/home.rs` | the folder `~/.geckon` and what is in it |
| `src/docker.rs`, `shortcuts.rs`, `list.rs`, `logs.rs`, `stats.rs` | the Docker socket and quick answers |
| `src/running.rs` | which containers are running: first subscribe to the events, then ask for the list |
| `src/projects.rs`, `projects/`, `idle.rs` | falling asleep and waking up: who sleeps together (`group.rs`), whom nobody has used for a while (`watch.rs`), how a container is stopped (`leaving.rs`, `farewell.rs`), how a sleeping one is described (`portrait.rs`), what `geckon sleep` and `geckon wake` do (`command.rs`) |
| `src/ports.rs`, `names.rs`, `lan.rs` | ports on the Mac, `*.localhost` addresses, the local network |
| `src/sites.rs`, `talk.rs` | which address leads to which container, and requests and answers of HTTP as far as we look into them |
| `src/https.rs`, `der.rs`, `names/secure.rs` | the certificate authority, how a certificate is written, and clients that come by https |
| `src/update.rs` | when to download a new Docker |
| `src/pressure.rs` | the Mac is short of memory: Linux gives back the files it has cached |
| `src/helper.rs`, `http.rs`, `clock.rs` | talking to the helper in Linux and to Docker, the clock of Linux |
| `src/threads.rs`, `listen.rs` | small things for all: threads and locks, a port that no other program can take over |

**The virtual machine**

| File | What is there |
|---|---|
| `src/vm.rs` | what the virtual machine is put together from |
| `src/net.rs` | the network: the loop of events, and the frames that Linux sends |
| `src/net/calls.rs`, `door.rs`, `protocol.rs` | how a connection begins: from Linux, from a client of a port, from one that came by name. How it is accepted, and what the service and the virtual machine say to each other |
| `src/net/tcp.rs`, `udp.rs`, `src/dns.rs` | one TCP connection from beginning to end, UDP and ping, DNS through the service of macOS |
| `src/net/frame.rs`, `ring.rs`, `work.rs` | frames and checksums, a buffer for what Linux has not confirmed yet, big pieces in threads of their own |
| `src/socket.rs` | sockets of macOS and kqueue: what the library of Rust lacks |
| `src/proxy.rs`, `roots.rs`, `apple.rs` | the proxy and the certificates that macOS knows, and the objects of its libraries |
| `src/carry.rs` | carries data between two connections and changes it on the way: for the proxy and for https |
| `src/intel.rs` | what runs programs for Intel |
| `src/share.rs` | folders of the Mac: the files Linux knows about, and answers to its requests |
| `src/share/proto.rs` | the language of FUSE: numbers, fields, errors |
| `src/share/place.rs`, `list.rs`, `early.rs` | reaching a file of macOS, lists of directories, reading ahead |
| `src/share/distant.rs` | network disks: a server may never answer, so requests to them wait in threads of their own |
| `src/share/seal.rs` | whether anybody but us has changed a file |
| `src/share/posted.rs` | a deletion that Linux has heard about before it was finished |
| `src/share/edits.rs`, `src/folders.rs` | edits on the Mac: how we learn about them and whom we tell |
| `src/share/heed.rs`, `src/witness.rs` | files whose edits programs wait for, and a check whether macOS reports edits late |
| `src/disk.rs` | the size of the disk |
| `src/memory.rs` | big buffers that go back to macOS at once |
| [`vendor/krun-devices`](../vendor/README.md) | our copy of the devices of libkrun: disk, vsock, memory, scheduler |

**Commands and the rest**

| File | What is there |
|---|---|
| `src/main.rs` | reading the command line, `start`, `stop`, `status` |
| `src/status.rs`, `usage.rs`, `projects/report.rs` | the answers of `geckon status`, also as JSON for the window, memory and processor as in Activity Monitor |
| `src/system.rs`, `settings.rs` | does this Mac fit, the settings and mistakes in them |
| `src/context.rs`, `autostart.rs`, `uninstall.rs` | `geckon use`, start at login, removal |
| `src/client.rs`, `client.txt` | the `docker` command with Compose and buildx, for a Mac that has none of its own |
| `src/import.rs`, `import/` | copying from another Docker |
| `src/text.rs` | a line for the log |
| `src/debug.rs` | `geckon debug`: the terminal on the side of the Mac |
| `app/` | the window and the icon in the menu bar |

**Linux**

| File | What is there |
|---|---|
| `guest/initrd/init` | the first seconds: drivers, the check of the disk |
| `guest/initrd/rootfs/geckon-start`, `geckon-engine` | connecting the folders, starting `dockerd` and looking after it |
| `guest/initrd/rootfs/geckon-stop` | stopping: how long to wait and for whom |
| `guest/initrd/rootfs/geckon-tidy`, `geckon-cache` | give macOS back the memory that is not needed any more |
| `guest/initrd/rootfs/geckon-update` | a new Docker in the place of the old one, and back |
| `guest/modules/geckon-helper.c` | the helper: wake up, tell about an edit |
| `guest/modules/geckon-docker.c`, `geckon-logs.c` | connections from the Mac to `dockerd`, a whole log at once |
| `guest/modules/runc.c` | stands in front of `crun` and `runc`: decides who gets a container, and keeps Docker from taking one that has just been woken for a frozen one |
| `guest/modules/geckon_pulse.c` | an idle Redis does not count its memory ten times a second |
| `guest/modules/geckon_x86.c`, `geckon-x86.c`, `guest/x86` | help for QEMU and FEX, translations for all containers, our changes to FEX |
| `guest/modules/geckon-debug.c` | `geckon debug`: the shell inside a container |
| `guest/listen/listen.c` | keeps the Docker socket open while `dockerd` restarts |
| `guest/copier/copier.c` | copies a volume for `geckon import`: packs it on one side and unpacks it on the other |
| `guest/modules/*.patch` | changes to the kernel |

**[On a Linux server](server.md)**

This is another program, `server/Cargo.toml` builds it from the same `src`. It shares the rules of sleep, the names of sites and the Docker socket with the one for the Mac. What the virtual machine and macOS do there, these files do here.

| File | What is there |
|---|---|
| `src/server.rs`, `src/server/daemon.rs` | reading the command line, the service, how it starts and how it leaves |
| `src/server/helper.rs`, `cgroup.rs`, `process.rs` | moving the memory of a frozen container to swap, seeing when it has come round, what Linux knows about its programs |
| `src/server/fill.rs` | bringing the memory back before a container is stopped, or when it wakes too slowly |
| `src/server/connections.rs`, `knock.rs` | who is connected to a container, and somebody who comes to a sleeping one past our port |
| `src/server/intake.rs`, `visits.rs` | sites by name on two ports, for http and https, and who is there now |
| `src/server/secure.rs` | what a client says and hears over TLS: behind it everything goes the same way as http |
| `src/server/certificates.rs`, `acme.rs`, `web.rs` | certificates for the sites: when to ask for one and when to wait, how to talk to an authority such as Let's Encrypt (ACME, RFC 8555), and a small client for that |
| `src/server/home.rs`, `system.rs` | the folder, the socket and the rights, whether this server fits |
| `src/server/clock.rs`, `farewell.rs`, `net.rs`, `shortcuts.rs`, `socket.rs` | small ones in the place of files that are only for the Mac |
| `server/geckon.service` | how systemd starts it |

## Other people's code

| Part | Made of |
|---|---|
| Virtual machine | [libkrun](https://github.com/libkrun/libkrun) on Apple's Hypervisor.framework |
| Linux | a kernel that we build ourselves with the settings of Alpine, and the packages of Alpine, `dockerd` and `containerd` among them |
| Programs for Intel | QEMU from Alpine or [FEX](https://github.com/FEX-Emu/FEX) with our changes |
| Network | our own code in `src/net.rs`, `src/net` and `src/dns.rs`, no administrator rights |
| Mac folders | our own server in `src/share.rs` and patched Linux drivers |
| Sleep, ports, commands | our own code in `src` |

Our changes to it are kept apart: `vendor/krun-devices.patch` for libkrun, `guest/modules` for Linux and `guest/x86/fex.patch` for FEX. The kernel in the archive is our own build: the source of Linux 7.3.11 from kernel.org, the settings of Alpine and these changes. [guest/modules/README.md](../guest/modules/README.md) says how it differs from the kernel of Alpine and why. One of the changes has a price: a lock of the kernel goes to whoever is running, not to the first in the queue. While a lock is busy without a break, the unluckiest processor may wait longer, at worst 0.7 s instead of 0.3 in our test. `sh guest/modules/build.sh` builds it, the expected sums are in `guest/modules/kernel.sha256`.

## Promises and checks

The unit tests (`make test`) need no virtual machine, the groups in `tests/check` (`make check`) start one each. What is in each group: [tests/README.md](../tests/README.md).

| Promise | Who keeps it | What checks it |
|---|---|---|
| `fsync` has said "done": the data has been handed to the drive, and its order is kept | `vendor/.../virtio/block` | `block/direct_test.rs`, the groups `disk` and `crash`. The interrupted writes and the comparison with what `fsync` had confirmed are on the page about [speed](speed.md#about-fsync) |
| A flush has failed: from then on every `fsync` reports an error | `DiskProperties::give_up` | `block/direct_test.rs` |
| The Mac is full: whatever Linux writes waits and goes on by itself, nothing is lost | `Disk::wait` | `block/direct_test.rs`, the group `disk` |
| Two virtual machines cannot run on one disk | `home.rs`, `vm.rs`, locks on files | the group `crash` |
| An edit is visible earlier than anything that follows from it | `share::arrived`, `vsock::ARRIVED` | `share/order.rs`, the group `changes` |
| A program that watches a file learns about an edit even if the service of macOS is late | `share/heed.rs`, the driver | `share/order.rs`, the group `changes` |
| A folder of the Mac behaves like a disk of Linux | `share.rs`, the driver | `share/fuzz.rs`: random actions from both sides, compared with a model, `tests/grow.js` and `tests/early.c`: what is written is seen even if others were reading the file at that moment, `tests/both.js`: the container and the Mac both edit a file |
| Something was said to be deleted: the file is gone from the Mac by the time anybody else could find out | `share::settle_debts`, `vsock::LEAVING` | `share/order.rs`, `share/fuzz.rs` |
| Data between neighboring containers arrives intact, and a rule inside a container stops a connection that has already begun | `tcp_door` in the kernel | `tests/network.js`, `tests/neighbor.js` in the group `network` |
| A container behaves the same whoever has started it | `runc.c` | the group `docker` |
| Whatever Linux sends, it cannot get out of the shared folder | `Backend::handle`, `Name::set` | `share/hostile.rs` |
| A request to a sleeping project is not lost | `net.rs`, `projects.rs` | the groups `sleep`, `idle` and `names`, `tests/nap.py` |
| A sleeping project that is being stopped has time to save its data | `projects/leaving.rs`, `geckon-stop` | the groups `stop` and `deaf` |
| The Mac is short of memory: Linux gives back the files it has cached within seconds | `pressure.rs`, `geckon-cache` | the group `memory` |
| Ports are visible from this Mac only until `lan` is on | `ports.rs`, `lan.rs` | the groups `ports` and `lan` |
| A site from the internet cannot open a container through its own DNS | `names.rs` | `names/tests.rs`, the group `names` |
| `dockerd` has crashed: the containers go on working | `geckon-engine` | the group `engine` |
| An update is interrupted, or the new Docker does not work: the previous one comes back, the data stays | `geckon-update` | the groups `update` and `return` |
| With the key of the `https` authority nobody can pretend to be another site | `https.rs` | the group `names`: macOS and `curl` refuse such a certificate |
| An Intel program behaves the same with a ready translation as without it | `geckon-x86`, FEX | the group `intel` runs every program both ways |
| An error inside the virtual machine stops the whole of it and does not leave it half alive | `vm::stop_on_panic` | a test in `vm.rs` |
| On a server the memory of a sleeping project goes to swap, and the same programs go on when somebody comes | `server/helper.rs`, `projects.rs` | `tests/server.sh` |
| On a server nobody stays frozen or without a limit, and no setting of Linux stays changed, because geckon was killed | marks on the groups of containers in `server/cgroup.rs` | `tests/server.sh` |
| On a server a request that the site would understand differently does not get through | `talk.rs`, `server/intake.rs` | the tests in `server/intake.rs` |
| On a server a stranger who does not know the name of a site gets no certificate and wakes nobody | `server/secure.rs`, `server/intake.rs` | the tests there, `tests/server.sh` |
| On a server geckon asks for a certificate only when it needs one: not after a restart, not again and again after a refusal | `server/certificates.rs` | the tests there, `tests/server.sh` with an authority of its own, `tests/authority.js` |

`make check` runs its checks in virtual machines, on temporary data, and does not touch your containers. Before them it runs the unit tests, which need no virtual machine.

What geckon does not promise is on the page about [limits](limits.md) and in [SECURITY.md](../SECURITY.md).

## What is easy to break

- **A new way from the Mac into Linux** has to call `share::arrived()` first. Without it a container will sometimes see an old file, and that is hard to catch.
- **A new way out of Linux** has to call `share::settle_debts()` first. Otherwise the Mac learns about a deletion before it has happened.
- **Large pieces of cache in the folders** are our doing, Linux 7.3 itself does not have them in FUSE. Behind the end of a file a reader sees zeros, so the length of the file has to grow before the driver lets the added piece go. Otherwise the zeros stay in memory, although the file on the Mac is right. And a reader learns the length first and takes the pieces after it (`geckon_to_end` in `geckon.patch`): the old ones are thrown out before it grows.
- **The count of our own writes.** Everything that changes the contents of a file on the Mac, except `Share::write`, is left out of it on purpose: to read once too often is allowed, to miss an edit is not. A page that was thrown out in the middle of our write may be read by Linux as it was before, so for that time the driver does not trust the number (`geckon_writes`).
- **The memory of Linux changes while we work.** We copy the parameters of a request once and from then on look only at the copy.
- **An error of a flush.** `fsync` must not be repeated after an error, except when the Mac is full, see above.
- **The order around sleep.** Docker learns about the stop first and about the waking up last. Clients are held before the containers are frozen.
- **The order of locks in `projects.rs`** is written above the structure `Projects`: first the list, then the turn of a project, then what has fallen behind in it. If they are taken in another order, the service will hang one day.
- **The order of locks in `share.rs`** is written above the structure `Share`: first one of those that may be held while the disk is asked (rights lent for a moment, the list of mounted folders, the events being read, the list of network volumes), then the nodes of files, then the list of what programs watch (`HEEDED`). While the last one is taken, do not touch files and do not report edits, or one day the virtual machine will stop answering requests to the folders of the Mac.
- **Reading from unix sockets** only through `http::Socket`: on macOS 27 an ordinary `read()` may miss the end of the stream.
- **Printing in the background** only through `note`: `println!` brings the thread down if the Mac has run out of space.
- **A new setting** has to be added to `settings.rs` and to `docs/settings.md`. A test checks the first.
- **Other people's crate.** After a change in `vendor/krun-devices` run `sh vendor/update.sh`, or the patch will not match the code.

## Words

| Word | What it means |
|---|---|
| virtual machine, VM | the process `geckon vm` and the Linux in it |
| guest | Linux inside the virtual machine. The Mac is the host |
| service | the process `geckon daemon` |
| processor of the virtual machine, vCPU | a thread on the Mac that carries out the instructions of Linux. While it is busy with our work, this processor of Linux stands still |
| exit from the virtual machine | the moment when Linux asks for something and we take over. It costs microseconds, so the code tries to do without it |
| HVF, Hypervisor.framework | the part of macOS that can run virtual machines |
| libkrun | a library on top of it: memory, processors, devices |
| virtio | the language in which Linux talks to the devices of a virtual machine: queues of requests in shared memory |
| vsock | connections between the Mac and Linux without a network and addresses |
| FUSE, virtiofs | the language of requests to the folders of the Mac: open, read, rename |
| window (DAX) | a file of the disk that is visible right in the memory of Linux: reading without a request to the device |
| counters | 256 KB of memory shared by `share` and the driver in Linux. From them the driver sees that a file on the Mac has changed |
| eye, sight | an eye is kqueue watching one file (`Eye` in `share/edits.rs`). A sight is what it saw: written, replaced, appeared, moved (`Sight` in `share/heed.rs`) |
| FSEvents | a service of macOS that tells about edits in folders |
| witness | `witness.rs`, which finds out whether FSEvents is late |
| barrier | a command to the drive: everything before it has to be written earlier than everything after it |
| commit of the journal | the record of ext4 "the changes are complete". If it is missing after a failure, the changes never happened |
| freeze | the container exists, but does not carry out a single instruction. This is how `docker pause` works |
| reclaim | Linux moves the memory of those who sleep to `swap.img`, and macOS gets the pages |
| balloon | the device through which Linux gives memory it does not need back to macOS |
| hold, HOLD | the virtual machine has accepted a client, but has not told Linux about it yet |
| door | the thread that accepts connections to the ports. In the kernel the direct way between neighboring containers has the same name |
| helper | `geckon-helper` in Linux: does what somebody is waiting for right now |
| project | containers that fall asleep and wake up together: one `compose` project, several that share a network, or a single container |
