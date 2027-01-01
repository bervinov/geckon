# Files on your Mac

[geckon](../README.md) · [All pages](README.md)

Containers see the folders of your Mac at the same paths: `/Users`, `/Volumes`, `/private`, `/tmp` and the ones inside `/opt` and `/usr/local`. A folder from any other place looks empty in a container. Edits reach Vite, nodemon and `node --watch`.

## An edit is there before the next request

<p><picture>
  <source media="(prefers-color-scheme: dark)" srcset="img/edit.dark.svg">
  <img alt="You save a file. geckon tells Linux that its copy is old, and only then lets the request in. The program reads the new file." src="img/edit.light.svg" width="600">
</picture></p>

Linux keeps copies of your files to read them fast, and a copy can be a moment out of date. geckon tells Linux about an edit before it lets a request in, so a program that reads the file to answer you reads the new one. We tried eleven kinds of edits with a request right behind each: 0 old answers out of 12,227. Five exceptions:

- On external drives, and rarely for the first edit right after a container starts with a new folder, it can take about a second.
- A file that a program opened earlier and reads through `sendfile` or `mmap` stays the same for it until somebody in the container opens the file or asks about it (`stat`). For example, nginx with `open_file_cache` turned on checks a file once a minute by itself.
- If a program on the Mac has changed a file through `mmap` or has put its old modification time back, a program in a container that keeps this file open sees the old contents until it opens the file again. With `mmap` the one on the Mac has to finish first (`msync` or `munmap`).
- Programs with a cache of their own, like Vite, wait for a notice from their file watcher. geckon itself watches the files and folders that they watch, so the notice of an edit comes within a few milliseconds, even if the file stays open, like a log.
- A request from one container straight to another does not pass through geckon, so nothing makes it wait for the edit. There an edit shows up by itself, usually after 2 to 3 ms.

The service of macOS that reports edits, `fseventsd`, [sometimes breaks](https://developer.apple.com/forums/thread/849819): it keeps a processor core busy and reports edits seconds late, to every program on the Mac. `geckon status` notices this and says so. Programs in containers still learn about edits in time, except on external and network drives and in very large projects: geckon itself watches at most 30,000 files, about 5,000 on a Mac with 8 GB, and no folder with more than 10,000 files. To help the other programs, restart the Mac.

## A single mounted file stays fresh too

Replace a mounted file or folder on the Mac (an editor that saves by renaming, `git checkout`, `rm -rf dist && npm run build`) and a running container picks up the new one without a restart: usually right away, occasionally a few hundredths of a second later. The program still has to read the file again: for nginx that is `nginx -s reload`.

If the old file still exists under another name (`mv conf conf.bak`) or the container keeps it open, the container stays with it, as on Linux.

## One file, two sides

File locks are not shared between macOS and Linux. If a container and a program on the Mac write to the same SQLite database in a Mac folder at the same time, the database can be damaged (in WAL mode it was, all eight times we tried), so open it from one side only.

And if a program in a container writes to a file through `mmap`, your edit of the same file on the Mac within the next half minute may be lost.

## Other disks

- **Network disks.** If the server of an SMB or NFS disk disappears, the programs that use this disk wait until it is back or the disk is unmounted, as they would on the Mac. Everything else keeps working while only a few requests wait. With 16 of them other network disks wait too, and with several dozen `fsync` and big reads may stop in all Mac folders. We tried this with an NFS server that had died, not with a real NAS yet.
- **Folders that macOS guards.** With [`geckon autostart on`](install.md#after-you-restart-the-mac) macOS may ask whether geckon can use other disks and folders such as Documents or Desktop. Say yes, or containers will not reach projects in those places.

## How we check it

The unit tests, `cargo test`, cover the network and the Mac folders. The folder test has made 9.5 million random actions from both sides and found four rare bugs. None of them damaged a file, and three are fixed. One remains: when the mode of a file is changed on the Mac and then changed back, a setuid bit set from a container comes back too. The files on the Mac were real, the Linux side was played by the test. To run it for ten minutes:

```sh
SOAK=600 cargo test --release share::fuzz::soak -- --ignored
```

How fast the folders are is in the [speed table](speed.md).
