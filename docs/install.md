# Install, update, uninstall

[geckon](../README.md) · [All pages](README.md)

You need a Mac with Apple silicon (M1 or later) and macOS 15 or later. The first start needs 3 GB of free disk space. Keep more than 5 GB free after that: with less, projects still fall asleep, but their memory is not moved to disk.

If your project is running in another Docker now, stop it there before you start it in geckon, with `docker compose stop` in its folder. If it has data there, [copy it](moving.md) first.

## The app

1. [Download geckon.dmg](https://github.com/bervinov/geckon/releases/latest/download/geckon.dmg), open it and drag geckon to **Applications**.
2. Open it there. The first time macOS [asks whether you are sure](https://support.apple.com/en-us/102445).
3. Press **Start**. The first start downloads Docker from the Alpine package mirror.
4. Press **Set up docker**. This is [`geckon use`](#what-changes-on-your-mac): it points the `docker` command to geckon, and [brings one](#the-docker-command) if there is none.
5. Open a new Terminal window, and `docker compose up -d` works in your project as usual.

The app is signed with an Apple developer certificate and notarized: Apple has looked through it for malicious software. [SECURITY.md](../SECURITY.md#how-to-check-a-release) shows how to check both.

Everything of geckon is inside the app. The button also makes the `geckon` command for Terminal, a link in `~/.local/bin`. If you move the app later, the link follows at the next start. If Terminal does not look into that folder, `~/.zshrc` gets one line, with the note `# geckon` at the end. With another shell the window tells you which folder to add to `PATH`.

## In Terminal

```sh
curl -fsSL https://raw.githubusercontent.com/bervinov/geckon/main/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
geckon start
geckon use             # point the docker command to geckon
```

If a new window says `command not found: geckon`, run this once: `echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc`.

The [installer](../install.sh) downloads the archive from GitHub, checks its SHA-256, puts the program in `~/.local` and [the window](window.md) in `~/Applications`. If you do not want the window: `curl ... | GECKON_APP=no sh`. GitHub builds this archive from the code you see here, and [SECURITY.md](../SECURITY.md#how-to-check-a-release) shows how to check that. It has no signature of an Apple developer, so take it with this command: if a browser downloads it, macOS stops the program.

**From source,** with Rust 1.91 or newer and the Command Line Tools: `make install`.

**From Terminal to the app.** Both can be on one Mac and share their containers, but then there are two windows and two programs to update. To keep only the app, run `geckon uninstall` first and answer no to its question: images, containers and volumes stay, and the app finds them.

## What changes on your Mac

Neither way asks for an administrator password, unless your account may not change **Applications**: then put the app into the folder `Applications` inside your home folder. The data is in `~/.geckon`.

Your Docker settings stay as they are until you press **Set up docker** or run `geckon use`. It adds an ordinary Docker context called `geckon` and switches to it. Some tools do not read contexts, Testcontainers for Node.js is one of them. They look for a socket in `~/.docker/run`, where Docker Desktop keeps its own, so geckon puts a link there if the place is free. `geckon use off` switches back and removes the link.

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

**The app.** Quit it, download the image again and drag the new app over the old one. Meanwhile geckon goes on running, still the old version, and the window tells you so: turn it off and on again when you have a minute.

**In Terminal.** Run the command that installed it again, then `geckon stop && geckon start`.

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

It points the `docker` command back to where it was, removes [what it has brought for it](#the-docker-command), the line in `~/.zshrc` and the trust in the [https](addresses.md#https) certificate, and asks before it deletes your images, containers and volumes.

Then drag the app to the Trash, in this order: the command is a part of the app. geckon leaves this step to you, because macOS lets a program delete apps only with a permission of its own, App Management. What the installer has put on your Mac is removed without it.
