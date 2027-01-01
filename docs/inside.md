# Inside a container

[geckon](../README.md) · [All pages](README.md)

## A shell in any container

Many small images have neither a shell nor tools, and `docker exec` cannot help there. `geckon debug` brings its own:

```sh
geckon debug shop-web-1                       # a shell with tools
geckon debug shop-web-1 curl localhost:3000   # or just one command
```

- **You see what the container sees:** its processes, its network, its variables and its files, even if they are read-only. The shell itself changes nothing there and leaves nothing behind. What you change by hand, a file for example, stays changed.
- **Tools.** Simple commands are there at once, without the internet. curl, vim, strace, htop and others are downloaded on their first call. `add NAME` brings any other package of Alpine Linux. What has been downloaded stays and is there for all containers.
- **Limits.** The memory and processor limits of the container do not apply to this shell.
- **Sleep.** A sleeping project wakes up and stays awake while the shell is open.
- `exit` leaves. With one command, `geckon debug` returns its exit code.
