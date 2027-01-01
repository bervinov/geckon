# Install, update, uninstall

[geckon](../README.md) · [All pages](README.md)

You need a Mac with Apple silicon (M1 or later) and macOS 15 or later. The first start needs 3 GB of free disk space. Keep more than 5 GB free after that: with less, projects still fall asleep, but their memory is not moved to disk. No administrator password.

```sh
curl -fsSL https://raw.githubusercontent.com/bervinov/geckon/main/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
geckon start
geckon use             # point the docker command to geckon
docker compose up -d   # in your project, as usual
```

If your project is running in another Docker now, stop it there first, with `docker compose stop` in its folder. If it has data there, [copy it](moving.md) before the last command.

If a new window says `command not found: geckon`, run this once: `echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc`.

**What the installer does.** The [installer](../install.sh) downloads the archive from GitHub, checks its SHA-256, puts the program in `~/.local` and [the window](window.md) in `~/Applications`. If you do not want the window: `curl ... | GECKON_APP=no sh`. It does not touch your Docker settings. Only `geckon use` does: it adds an ordinary Docker context called `geckon` and switches to it, and `geckon use off` switches back. If there is no `docker` command, it [brings one](#the-docker-command). The first `geckon start` downloads Docker from the Alpine package mirror.

**The signature.** geckon is not signed with an Apple developer certificate yet. The command above works without one. If you download the archive in a browser instead, macOS will ask you to allow the program in System Settings, [step by step](window.md#the-first-launch). GitHub builds every archive from the code you see here, and [SECURITY.md](../SECURITY.md) shows how to check that.

**From source,** with Rust 1.91 or newer and the Command Line Tools: `make install`.

## The docker command

You need nothing else for it. `geckon use` looks for `docker`, Compose and buildx on your Mac and downloads what is missing, 110 MB if there is nothing at all. These are Docker's own programs, `docker` from download.docker.com and the others from Docker's releases on GitHub. geckon knows the SHA-256 of every file and refuses any other. [The list](../src/client.txt) has the versions and addresses.

It puts them in `~/.geckon/bin` and makes links to them next to the `geckon` command and in `~/.docker/cli-plugins`. With them comes `docker-credential-osxkeychain`, so that `docker login` keeps your passwords in the keychain and not in a file.

- **A `docker` that is a part of another app,** such as OrbStack.app or Docker.app, would be gone together with that app. In that case `geckon use` brings its own too, and you can remove the app when you like. As long as it is there, it works as before.
- **What you have installed yourself stays,** from Homebrew or by hand. Homebrew keeps Compose and buildx where `docker` does not look for them, there geckon only makes the links.
- **A newer version** comes with a newer geckon: `geckon start` tells you, `geckon use` downloads it.
- **`geckon use off`** leaves the programs, they work with any Docker. `geckon uninstall` removes them and puts back the links that were there before.

## After you restart the Mac

geckon is off then. Run `geckon start`, or once `geckon autostart on`, and it will start at every login.

Containers with a `restart` rule, such as `restart: unless-stopped`, come back by themselves. Start the others with `docker compose up -d`.

With `geckon autostart on`, geckon runs as a macOS service with permissions of its own: macOS may ask whether it can use the local network, other disks and folders such as Documents or Desktop. Say yes, or containers will not reach other computers in your network or projects in those places.

## Update

Run the command that installed it again, then:

```sh
geckon stop && geckon start
```

Images, volumes and containers stay.

### Docker inside

Docker, containerd, runc, Compose, QEMU and the other programs in Linux come from the package mirror of Alpine Linux, not from us, and are updated separately. `geckon status` shows their versions.

**By itself.** Each version of geckon asks this mirror once, a minute after its start, whether there is a newer Docker. If there is, geckon downloads it, about 75 MB, next to the present one and checks it, while your containers keep running. The next `geckon start` switches to it and takes about a second longer. Without internet or space for it, geckon tries again in an hour, six hours after that, and then at its next start. If you do not want this, write `update=off` into the [settings](settings.md#settings).

**When you ask.** `geckon update` does the same now and says what came of it. It works with `update=off` too. Then `geckon stop && geckon start`: containers stop, and those with a `restart` rule start again.

- **If the new Docker does not work:** it neither answers nor starts anything for a minute and a half, does not see your containers and volumes, or cannot start a container. Then geckon brings the previous one back by itself, and `geckon status` tells you why. Images, containers and volumes are in other folders, the change does not touch them.
- **If the download or the change is interrupted,** the previous Docker stays or comes back. We killed the virtual machine during a download and in the middle of the change: the next start had the previous Docker and all the data. On a model we also interrupted the change before each of its steps.
- **When the first number changes,** say from 29 to 30, or that of containerd or runc, geckon does not switch by itself: the new Docker may keep its data in a way that the old one cannot read, and then there is no way back. `geckon status` tells you that it is out, and `geckon update 30` means you agree.
- **If you go back to an older geckon,** it starts with the Docker you have now and does not change it back.
- **If you have put a file of your own among the programs of Linux,** as `docker run -v /usr/share/shop:/data` does, and the new Docker needs that name, geckon moves your file to `/var/lib/geckon-update/kept` inside Linux, and `geckon status` tells you.
- It needs 2 GB of free space on the Mac and 700 MB on the disk of Linux.

The Linux kernel comes with geckon itself.

## Uninstall

```sh
geckon uninstall
```

It points the `docker` command back to where it was, removes [what it has brought for it](#the-docker-command), the window and the trust in the [https](addresses.md#https) certificate, and asks before it deletes your images, containers and volumes.
