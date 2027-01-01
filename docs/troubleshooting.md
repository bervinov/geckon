# If something does not work

[geckon](../README.md) · [All pages](README.md)

1. `geckon status` says which ports could not be opened and why a project stays awake.
2. The log is `~/.geckon/geckon.log`. The log of the previous run is next to it, `geckon.old.log`.
3. `geckon stop && geckon start` restarts Linux and Docker. Images, volumes and containers stay. Containers without a `restart` rule wait for you to start them.
4. If you have to go on working right now, go back to the Docker you had before: `geckon stop`, so that the ports are free, then `geckon use off`, and start your project there.

| What you see | What to do |
|---|---|
| `command not found: geckon` in a new window | run once: `echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc` |
| `command not found: docker` | `geckon use` [brings it](install.md#the-docker-command) and tells you if Terminal does not look there yet |
| the site does not open, `geckon status` says that a port is not open | another program has this port, for example your old Docker: [stop the project there](moving.md) |
| a folder is empty in a container | the folder is in a place that containers do not see: [which ones they do](files.md) |
| a project does not fall asleep | `geckon status` names the reason, [here are all of them](sleep.md#when-a-project-falls-asleep) |
| geckon takes gigabytes, though the containers do not | these are files that Linux has read and keeps for the next time. It gives back a quarter of them every half a minute, and all of them at once when the Mac runs short of memory. [`memory_mb`](settings.md#settings) sets a limit for everything together |
| a tool does not find Docker | `export DOCKER_HOST=unix://$HOME/.geckon/docker.sock` |
| `docker ps` shows the containers of another Docker | that Docker was started and pointed the `docker` command to itself, as [OrbStack does](moving.md#if-you-come-from-orbstack): `geckon use` |
| `geckon status` says that macOS tells programs about edited files late | restart the Mac when you can, [containers can do without it](files.md#an-edit-is-there-before-the-next-request) |
| `no space left on device` | [the Linux disk is full](#no-space-left) |
| containers hang, and `geckon status` says that the Mac has run out of disk space | [free some, and they go on](#no-space-left) |
| the disk is damaged | [repair it](#if-the-disk-is-damaged) |

## If Docker itself crashes

You do not have to do anything. `dockerd` and `containerd`, its programs inside Linux, sometimes crash like any others, and geckon starts them again, usually in one to three seconds. Containers keep running with their open connections, and new `docker` commands wait. Ports go on answering too, only at the moment when Docker comes back a new connection may be refused.

What breaks off is what was open in a terminal: `docker logs -f`, `docker exec`, `docker run` and `docker compose up` without `-d`, and also `docker build`. `geckon status` shows what crashed and when. With `docker swarm` on, containers are restarted.

**If a container name stays taken after that** (`endpoint with name shop-web-1 already exists in network shop_default`), it is a bug in Docker itself: the container exited in the fraction of a second while Docker was coming back. `geckon stop && geckon start` helps, and so does this without a restart:

```sh
docker rm -f shop-web-1; docker network disconnect -f shop_default shop-web-1
```

## No space left

**Programs in containers and `docker pull` say `no space left on device` while your Mac still has room.** The Linux disk is full. Delete the images you do not need or make the disk larger with [`disk_gb`](settings.md#settings).

**Your Mac runs out of disk space.** `geckon status` and [the window](window.md) tell you. Whatever containers write waits until there is space again, and then they go on by themselves: nothing has to be restarted, and nothing is lost. What Linux has in memory can still be read, but most programs write something sooner or later, so sites and databases may stop answering, and `docker` commands may hang. `docker ps` and `docker logs` still work. No project falls asleep in the meantime. Free at least 1 GB on the Mac.

Do not run `geckon stop` before that: containers cannot save their data on a full Mac. If you do, geckon waits 20 seconds for some space and then turns Linux off as a power cut would. What fsync has confirmed stays.

With your own folders in containers it is different: there a program gets the error `No space left on device` at once, as any program on the Mac does.

## If the disk is damaged

Images and volumes are in one file, `~/.geckon/disk.img`.

- If the file is incomplete, for example because copying it broke off, `geckon start` does not start Linux and says what to do.
- If the drive of the Mac has failed to write to it, every fsync inside containers reports an error, and the disk becomes read-only. `geckon status` tells you. Run `geckon stop` and `geckon start`: geckon checks the disk and repairs what can be repaired without losses.
- If that is not enough, `geckon start` and `geckon status` say that the disk is damaged. Then make the full repair.

Some files may be lost or end up in the folder `lost+found`, so make a copy first, it takes almost no space:

```
geckon stop
mv ~/.geckon/disk.img ~/geckon-damaged.img
cp -c ~/geckon-damaged.img ~/geckon-copy.img
geckon start    # with a new, empty disk
docker run --rm -v ~/geckon-damaged.img:/disk.img alpine sh -c "apk add -q e2fsprogs && e2fsck -fy /disk.img"
geckon stop
mv ~/geckon-damaged.img ~/.geckon/disk.img
geckon start
```

When you are sure that everything is there, delete the copy: `rm ~/geckon-copy.img`.

## How to report a bug

If it looks like a bug in geckon, please open an [issue](https://github.com/bervinov/geckon/issues). What helps most:

- the commands or a small compose file that show the problem;
- both logs, and `~/.geckon/hang.txt` if there is one: geckon writes it when Linux freezes while starting. Look through them first, they may have names of your folders and projects;
- your Mac, macOS and geckon: `sysctl -n machdep.cpu.brand_string; sw_vers -productVersion; geckon version`.

If it is about security, please do not open an issue: [SECURITY.md](../SECURITY.md) says how to report it in private.
