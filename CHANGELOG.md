# Changes

## Not released yet

- **geckon for a Linux server.** It puts idle projects to sleep next to the Docker that is already there, without a virtual
  machine, and the first request wakes them. It opens sites by their names, over http and, if you agree to the terms of Let's
  Encrypt, over https: it gets the certificates and renews them itself. It has to be built from the source so far, and
  `geckon deploy` is still to come. docs/server.md tells how to try it.
- **Projects of Supabase CLI and DDEV fall asleep by themselves.** Supabase always has the scheduler `pg_cron` in its
  database, and now geckon asks the database whether there is any job for it. DDEV starts its web server with
  `docker exec -d`, and that no longer counts as somebody sitting in the container. Traefik keeps other projects awake
  only if it can see Docker: the one in DDEV cannot.
- **A sleeping container is not sick.** Programs that ask Docker about it hear that it is running, and healthy if it fell
  asleep healthy. Before, `supabase status` ended with an error while the project slept, and DDEV started the site anew
  before each command: 11 seconds instead of one or two. `docker ps` still marks it as `(Paused)` for you.
- **Testcontainers finds geckon by itself.** For Node.js it does not read Docker contexts, it looks for a socket in
  `~/.docker/run`. If there is none, `geckon use` puts a link there.

## 0.3.0

The first public release. geckon runs Docker containers on a Mac with Apple silicon in a small Linux virtual machine.
Projects that nobody uses fall asleep and give their memory back, and the next request wakes them.

This is an early version, tested on one Mac so far: keep backups of anything you cannot recreate. Download geckon.dmg,
it is signed and notarized, or install geckon with the command from README.md.

What is in it:

- **An app to download.** Drag geckon from the image to Applications, press Start and then Set up docker, and the
  `docker` command works in the next Terminal window. Everything of geckon is inside this app.
- **Sleep.** When a project has not been used for 15 minutes, geckon freezes it and moves nearly all of its memory to
  disk. Its ports and addresses stay open. The next request wakes it, and its programs go on from the same place.
- **The regular Docker Engine.** `docker` and Compose work as usual. `geckon use` points them to geckon, and brings them
  if your Mac has none. `geckon import` copies images and volumes from the Docker you have now.
- **A window and an icon in the menu bar.** They show your projects, who is asleep and how much memory came back, with a
  log and with buttons to start, stop, put to sleep and wake up.
- **Addresses without ports.** A project called shop opens at `http://shop.localhost`, and after `geckon https on` at
  `https://shop.localhost` too.
- **Folders of your Mac in containers.** Programs that watch files, such as Vite and nodemon, learn about an edit within
  a few milliseconds.
- **A shell in any container.** `geckon debug CONTAINER` brings its own tools, so it works even if the image has none or
  its files are read-only. It leaves nothing behind.
- **The network of your office.** Containers go through the proxy from System Settings, and Docker trusts the
  certificates that the administrator has put on the Mac. docs/settings.md says what of this we have tried so far.
- **Updates of Docker.** Each version of geckon looks once for a newer Docker and downloads it while your containers
  keep running. The next start switches to it. If the new one does not work, geckon brings the old one back and says
  why.
- **When the Mac runs short.** Without free space on its disk whatever containers write waits, and they go on by
  themselves as soon as there is some again. When macOS needs memory, geckon gives back within seconds all that Linux
  keeps only to read files faster.

To be quicker and lighter, geckon does some things not as Docker does them by itself. It starts ordinary containers with
crun instead of runc, hands TCP between containers on one network straight to the other side, past the bridge, and lets
a Redis that nobody talks to count its memory less often. docs/settings.md has a switch for each of them.

Two more things are off until you ask for them in `~/.geckon/config`, because we have tried them less:

- `intel=fex` runs images for Intel through FEX instead of QEMU. Whole commands with Node, Python, Java and gcc took 1.7
  to 6.9 times less time in our test.
- `lazy_memory=on` makes geckon take about 200 MB less on a Mac with 24 GB while no container is running.

docs/limits.md says what geckon cannot do yet, docs/speed.md how quick it is and how to measure it on your Mac.
