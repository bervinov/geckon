# Speed, and how we measured it

[geckon](../README.md) · [All pages](README.md)

The numbers were measured on 27 December 2026 with the release candidate of 0.3.0 on one Mac: M4 Pro, 24 GB, macOS 27.0.1. The first answer after a pause is from 25 December, from an earlier build. On another Mac everything will be different, so [measure on yours](#compare-it-with-the-docker-you-use-now).

| | geckon | the Mac itself, no VM |
|---|---|---|
| **Databases and disk** | | |
| PostgreSQL, `pgbench`, 1 client | 6,110 tps | |
| PostgreSQL, `pgbench`, 8 clients | 15,026 tps | |
| write 4 KB to a volume and wait for `fsync` | 70 µs | 166 µs |
| **A Mac folder with 3,000 small files** | | |
| create them | 180 ms | 149 ms |
| walk again | 4.8 ms | 5.58 ms |
| read again | 20.6 ms | 35.6 ms |
| `rm -rf` | 111 ms | 133 ms |
| write 4 KB to one file and wait for `fsync` | 189 µs | 172 µs |
| **Network** | | |
| request to a published port and back | 31.3 µs | 27.2 µs |
| new connection to a published port | 125 µs | 71.3 µs |
| download from a container | 7.41 GB/s | 14.7 GB/s |
| upload to a container | 5.09 GB/s | 12 GB/s |
| request from one container to another | 18.2 µs | |
| **Docker** | | |
| `docker run --rm` | 97.5 ms | |
| memory with no containers, on a Mac with 24 GB | 434 MB, 434 to 505 in three starts | |

*Medians of 9 rounds, with other work going on on the Mac: a load of 4 to 7 on 12 cores.* A write with `fsync` to a volume is faster than on the Mac itself because geckon takes [a shorter way to the same barrier](#about-fsync). How long a sleeping project takes to answer is on the page about [sleep](sleep.md#how-long-the-first-answer-takes).

20 Redis containers with nothing to do add about 3.2 % of one core and about 2.7 mW. A Redis server counts its memory ten times a second even if nobody talks to it. In geckon a silent one does so once in ten seconds ([how](../guest/modules/README.md)), so the memory numbers in its `INFO` may be that old. With `quiet_redis=off` it counts as often as it is used to: about 16.5 % and 22 mW.

## Compare it with the Docker you use now

From a clone of this repository:

```sh
python3 tests/bench.py                  # lists what you can compare with
python3 tests/bench.py geckon mac -n 9  # the table above except the memory, needs node on the Mac
python3 tests/bench.py geckon OTHER     # OTHER is another Docker from the list
```

It runs the same tests on both sides in turns, prints the medians and removes its containers, volumes and networks. The images `postgres:17-alpine` and `node:22-alpine` stay. Its last line, SHA-256 of 64 MB, is not in the table above: next to the Mac it mostly shows which of two builds of Node is faster.

If geckon loses somewhere, we want to know: please post the output in an [issue](https://github.com/bervinov/geckon/issues).

## The first answer when nobody has used the port

While nobody waits for your containers, geckon lives on the efficiency cores and hardly uses the battery. That makes the first answer after a pause slower. So when somebody on this Mac waits, geckon tells macOS so and works on the performance cores:

- when a program asks a container something through a port or a `.localhost` address: until the answer is there, but not much longer than 0.15 s, and for a quarter of a second after it, because the next question is usually near. If nobody comes three times in a row, geckon stops expecting one;
- while a `docker` command works;
- for 0.15 s after you save a file in a folder that a container uses: a development server makes the new page now;
- when the containers are at work by themselves with hardly a pause, but only on mains power and for a third of the time at most.

After that macOS chooses the cores by itself again. A page that takes the server 5 to 60 ms opens 1.6 to 3.2 times faster after a pause than without this.

<p><picture>
  <source media="(prefers-color-scheme: dark)" srcset="img/pause.dark.svg">
  <img alt="The first answer after a pause, without this and with it. The server thinks for 5 ms: 23 and 7.3 ms. For 20 ms: 55 and 24 ms. For 60 ms: 109 and 69 ms." src="img/pause.light.svg" width="600">
</picture></p>

| After a pause | without it | with it |
|---|---|---|
| The server thinks for 5 ms | 23 ms | 7.3 ms |
| The server thinks for 20 ms | 55 ms | 24 ms |
| The server thinks for 60 ms | 109 ms | 69 ms |
| A page of 50 small requests | 5.5 ms | 2.7 ms |
| One small request | 0.46-0.61 ms | 0.25-0.32 ms |
| You save a file on the Mac, the server thinks for 5 ms and tells the page | 31 ms | 21 ms |
| The same, it thinks for 20 ms | 63 ms | 35 ms |
| The same, it thinks for 60 ms | 113 ms | 73 ms |

The gain gets smaller when the server thinks for long (200 ms: 230 ms instead of 263) and when the pause was longer (20 ms of thinking after 3 s: 23 ms instead of 55; one small request after 0.2 s: 0.34 ms instead of 0.60).

*Medians of 6 rounds, 18 for the saved file, each with a freshly started virtual machine. M4 Pro, macOS 27, 25 December 2026, the same build of geckon (an earlier one) with `GECKON_DUE=0` and without it. The pause was 0.3 s, 10 and 50 ms for the small request, 0.2 s for the page. "Thinks for 20 ms" means 20 ms of work for a performance core; Redis in a container did the work, Node.js for the saved file, and the client ran on the same Mac. Requests from the local network and the internet were not measured.*

### What it does to the battery

- Nothing changes at rest, and one request per second adds 3 mW.
- Frequent polling costs more: when a program on the Mac asks a port 10 times a second and the server thinks for 5 ms each time, geckon takes 0.3 to 0.4 W instead of about 0.05 W for as long as that goes on, on battery too.
- On mains power, containers that are hard at work by themselves take a third more, 0.23 W instead of 0.17 W in our test, and finish sooner.

geckon does not ask for the performance cores while other programs keep them busy, or in Low Power Mode. Requests from the local network are not affected.

### How to turn it off

`geckon stop`, then `GECKON_DUE=0 geckon start`. This lasts until the next start. To have it off after login too: `GECKON_DUE=0 geckon autostart on`.

## On a busy Mac

When other programs take the processor, macOS stops the processors of Linux for milliseconds at a time. Linux gives out the locks of its kernel strictly in turn, so all its processors waited for the one that had been stopped. In geckon a lock goes to whoever is running: [how and at what price](../guest/modules/README.md).

In our test a program starts itself again and again on all 12 processors. How many times a second:

| | in turn | as now |
|---|---|---|
| other programs take 41 to 88 % of the processor, twelve rounds | 127 (22 to 562) | 5,139 (2,757 to 9,038) |
| an almost idle Mac, 23 rounds | 1,490 | 14,201 |

- With 6 processors or fewer we saw no difference.
- One of twelve kinds of work got slower, by 9 to 14 %: four threads of one program that do nothing but take memory and give it back.
- A real build, libgit2 with gcc and `make -j12`, compiled one file in 38 seconds before and 13 files a second now. That is only one pair of runs.
- `docker compose up` with twenty services we have not measured since then.

*M4 Pro, 26 December 2026.*

## About fsync

A program calls `fsync` when it wants to be sure that its data is on the disk: a database does so at the end of every transaction.

**What geckon promises.** When a container calls `fsync`, geckon hands everything written so far to the drive and puts a barrier after it (`F_BARRIERFSYNC` on the Mac). The order of writes is kept, but nobody waits until the drive empties its own cache. So a database should survive a power cut intact, but its last moments may be lost. The strictest setting on a Mac, `F_FULLFSYNC`, does wait. It takes 4,041 µs here.

**The short way.** On macOS 27.0.1, when the disk of geckon is on APFS, geckon takes a shorter way to the same barrier: it writes the changed pages with `msync` and puts the barrier on a small file next to the disk. Apple does not document that a barrier on one file orders the writes of another. So geckon does this only on the versions of macOS where we have tested it, now that is 27.0.1. On any other, on a plain M1 or M2, and whenever it cannot make sure that the short way has worked, it puts the barrier on the disk itself, which is slower.

If a flush fails, the program in the container hears about it, and so does everyone who calls `fsync` after that until the next start: geckon does not say "saved" about a disk that has failed once. A full Mac is no such failure: there `fsync` waits until there is space again, see [Troubleshooting](troubleshooting.md#no-space-left).

To turn the short way off yourself: `geckon stop`, then `GECKON_NEAR=0 geckon start`. This lasts until the next start. To have it off after login too: `GECKON_NEAR=0 geckon autostart on`.

**What we have checked.** We interrupted writes 32 times: 20 times with a simulated disk failure, 4 times on a disk that was really full, and 8 times with `kill -9`, two of them while the project was asleep. Then we compared 47,732 records that `fsync` had confirmed: none was lost. The same check caught a build of geckon that we had broken on purpose: in 9 runs out of 12 it lost the contents of confirmed files. PostgreSQL 17 also came back with every confirmed row after 88 simulated power cuts. On 26 December 2026 we cut the power again, on this version. We recorded everything that Linux asked of geckon and geckon of the disk while PostgreSQL and other programs were writing, and played it back with 12,000 cuts at random moments, each time with another order of whatever the drive had not yet promised to keep. And 45 times we copied the whole disk of geckon in the middle of the work and started geckon from the copy. Everything confirmed was there every time. On 28 December 2026 we filled the drive to the end while PostgreSQL and Redis were writing. For almost two minutes both waited, neither got an error, and both went on by themselves when there was space again. Then we filled it once more and killed the virtual machine: after the start both had every record that they had confirmed.

**What we have not checked.** Nobody has really pulled the plug yet. A simulated power cut does not show in what order the drive itself writes what it has in its cache. And all of this was on an M4 Pro, while the short way is on for other chips with macOS 27.0.1 too, except a plain M1 or M2.
