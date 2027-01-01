# geckon on a Linux server

[geckon](../README.md) · [All pages](README.md)

[What it needs](#what-it-needs) · [Install](#install) · [Sites by name](#sites-by-name) · [https](#https) · [What sleeps](#what-falls-asleep) · [What wakes it](#what-wakes-a-project) · [How fast](#how-fast) · [docker commands](#docker-commands) · [Settings](#settings) · [Limits](#limits)

A small server often keeps ten projects up, and people visit two of them. geckon puts the other eight to sleep: it freezes them and moves nearly all of their memory to swap. The first request wakes a project, and the same programs go on from the same place. Nothing is started again.

There is no virtual machine here. geckon is one small program next to the Docker that the server already has. Your images, volumes and compose files stay as they are. If you remove geckon, everything works as before.

> **This is not the whole of it yet.** It does sleep, waking and sites by name, over `http` and over [`https`](#https). There is no command yet that sends a project from your Mac to the server. We have checked it in virtual machines on a Mac, on Debian 12 with Docker 29 and, all but `https`, with the kernel of Ubuntu 22.04. GitHub repeats the [check](../tests/server.sh) after every change on its own machines: Ubuntu 24.04 with Docker 28, with ARM and with Intel or AMD processors. But no real site has lived with geckon yet, and our certificates came from [an authority of our own](../tests/authority.js) and from [Pebble](https://github.com/letsencrypt/pebble), the trial server that Let's Encrypt gives to those who write such programs, not from the real one. Try it first on a server that you can do without.

## What it needs

- Linux with cgroup v2 and the usual Docker, not a rootless one. Debian 11, Ubuntu 22.04 and everything newer have cgroup v2.
- The rights of root: only root can freeze containers and move their memory.
- **Swap.** Memory of sleeping projects goes there. Many cheap servers come without any. Then projects sleep too and take no processor time, but their memory stays where it is, and `geckon status` says so.

Make the swap as large as the memory of all your projects together, for example 4 GB:

```sh
sudo fallocate -l 4G /swapfile && sudo chmod 600 /swapfile
sudo mkswap /swapfile && sudo swapon /swapfile
echo '/swapfile none swap sw 0 0' | sudo tee -a /etc/fstab
```

geckon leaves the last tenth of the swap to the programs that work. Swap in `zram` is memory as well, only compressed: with it a sleeping project gives back a part of its memory, not nearly all of it.

## Install

There is no ready program for Linux yet, so build it from the source. It takes [Rust](https://rustup.rs) 1.91 or newer, a C compiler (on Debian and Ubuntu `sudo apt install gcc`) and about 650 MB of memory. A Mac does it in 23 seconds, a small server needs more:

```sh
cargo build --release --locked --manifest-path server/Cargo.toml
sudo install server/target/release/geckon /usr/local/bin/geckon
sudo install -m 644 server/geckon.service /etc/systemd/system/geckon.service
sudo systemctl enable --now geckon
sudo geckon status
```

To update it, build and `install` the new one in the same way and then `sudo systemctl restart geckon`: this wakes everyone, and they fall asleep again later. To remove it: `sudo systemctl disable --now geckon`, then delete these two files and `/var/lib/geckon`. geckon wakes everyone before it ends. If it was killed, the next start wakes them.

## Sites by name

Give the site its name in the compose file. geckon lets visitors in only to containers with this label, and they do not have to publish a port:

```yaml
services:
  web:
    image: my-shop
    labels:
      geckon.site: shop.example.com, www.shop.example.com
      geckon.port: "3000" # only if the container has no port or several, and 80 is not one of them
```

Point the name to the server in your DNS, and `http://shop.example.com` works. One record for `*.example.com` is enough for all of them. geckon listens on port 80 as soon as there is at least one such site. `sudo geckon status` shows the sites and what is wrong with those that do not work.

If the server has a firewall such as `ufw`, let the visitors in: `sudo ufw allow 80,443/tcp`. Docker opens its published ports itself, geckon does not touch the firewall.

If several running containers have the same name, visitors go to the oldest one. So you can start a new version next to the old one, and it takes over when you stop the old one. While a site is stopped or is being updated, visitors get the error 502.

Robots knock at every server day and night, but most of them know only its address. geckon answers them with 404 itself and wakes nobody. A robot that knows the real name of a site wakes it like any other visitor.

### https

geckon gets free certificates for your sites from [Let's Encrypt](https://letsencrypt.org) and renews them in time. This is off until you agree to [the terms of Let's Encrypt](https://letsencrypt.org/repository/) and tell your e-mail address, which goes to them. Add two lines to the file `/var/lib/geckon/config` and run `sudo systemctl restart geckon`:

```
https_terms=agree
https_email=you@example.com
```

Now geckon listens on port 443 too, asks for a certificate for every name from the labels, one after another, and sends visitors from `http` to `https`. A name takes a few seconds. `sudo geckon status` says until when there is a certificate, or why there is none:

```
site    https://shop.example.com shop-web-1, certificate until 2027-03-28
site    http://blog.example.com blog-web-1, no certificate: this name leads to 203.0.113.9, and geckon does not answer there. We try again in 12 min
```

- **What it needs.** The name leads to this server, and the ports 80 and 443 are open to the whole internet, also in the firewall that many providers have outside the server. Let's Encrypt comes to port 80 to see that the name is yours, geckon answers it itself and wakes nobody. Then visitors are sent to port 443, and if it is closed, geckon cannot see that from inside. The server also needs the package `ca-certificates`, nearly every one has it.
- **When it does not work out**, the site goes on over `http`. While a name leads somewhere else, geckon sees that itself and looks again every minute, and later every hour. If Let's Encrypt refuses, geckon waits for 1, 10 and 100 minutes and then for a day, or as long as it is told to: it gives only five certificates a week for the same name. `sudo geckon https blog.example.com` tries right away and does not look itself first. This also helps behind a router that answers with a page of its own when the server opens its own name.
- **When it ends.** geckon takes a new certificate when a third of the time is left, for example a month before the end. If there is none until the last day, the site stays on `https`, browsers warn about it, and geckon does not send anybody there from `http` any more.
- **Where it is.** The keys and the certificates are in `/var/lib/geckon/https`, only root can read them. A restart of geckon or of the server does not ask for new ones.
- **Every name becomes public.** All certificates in the world get into [public lists](https://certificate.transparency.dev), and robots read them. So they learn the name of a new site within minutes, come by it and wake the site like any other visitor. Without `https` only those whom you tell it know a name.
- **Robots without a name** or with a wrong one get no certificate and no answer. A connection on which nothing is asked wakes nobody either.
- **The site learns** from the header `X-Forwarded-Proto` that its visitor has come over `https`. WebSockets work over it too, also through a sleep.
- **The way from `http` to `https`** is the answer 308, and browsers remember it for an hour. `https_redirect=off` turns it off. Those who say that they have come over `https` already, for example to Cloudflare, are not sent there. Neither is anybody from this server who comes to `127.0.0.1` or from a container: it may be another web server in front of geckon.

To try it without spending those five certificates, take the trial authority of Let's Encrypt, `https_authority=https://acme-staging-v02.api.letsencrypt.org/directory`. Browsers do not trust what it gives. Without this line geckon asks the real one again: it keeps the certificates of each authority apart.

### Next to another web server

If port 80 is taken, give geckon another one that is not visible from outside, `names_port=127.0.0.1:8080`, and let your web server pass requests there. Then `https` is its work, leave it off in geckon. For nginx:

```nginx
location / {
    proxy_pass http://127.0.0.1:8080;
    proxy_http_version 1.1;
    proxy_set_header Host $host;
    proxy_set_header Upgrade $http_upgrade;
    proxy_set_header Connection $http_connection;
    # Who the visitor is. Without these lines anybody could write another address there.
    proxy_set_header X-Forwarded-For $remote_addr;
    proxy_set_header X-Forwarded-Proto $scheme;
    proxy_set_header X-Forwarded-Host $host;
    proxy_set_header X-Real-IP $remote_addr;
    proxy_set_header Forwarded "";
}
```

For Caddy, which writes the headers `X-Forwarded` itself:

```
reverse_proxy 127.0.0.1:8080 {
    header_up X-Real-IP {remote_host}
    header_up -Forwarded
}
```

You can also leave your web server as it is. It may pass requests to a published port or straight to the address of a container, from the server itself or from a container of its own: geckon notices that somebody has come and wakes the project.

A site learns the address of its visitor from the header `X-Forwarded-For`. geckon writes it itself and believes only the one that comes from this server, to `127.0.0.1` or from a container. If visitors come through Cloudflare or a load balancer, that is the address of theirs. The visitor's own one is in a header that they add, for example `CF-Connecting-IP`. geckon passes it on as it is, and whoever reaches the server past Cloudflare can write anything there: let only Cloudflare through to the port.

`X-Forwarded-Proto` tells how that one has come to geckon, not the visitor. If the visitor has `https` as far as Cloudflare and Cloudflare comes over `http`, it is `http`, and a site that sends everybody to `https` would do that again and again. So turn [https](#https) on here too and tell Cloudflare to use it, the mode is called Full (strict).

## What falls asleep

The rules are [the same as on the Mac](sleep.md#when-a-project-falls-asleep): a project that nobody has used for 15 minutes and that is not busy on its own. Bots, workers with a queue outside the project, open downloads and WebSockets, schedules and an open `docker exec` keep it awake. `sudo geckon status` names the reason:

```
geckon  running
site    https://shop.example.com shop-web-1, certificate until 2027-03-28
project blog - running, sleeps in 12 min
project bot - running, stays awake: bot-app-1 is connected to 203.0.113.7:443
project shop - asleep for 42 min, 512 MB of its memory is in swap
sleep   1 of 3 projects asleep, 512 MB of their memory is in swap
```

The [labels](sleep.md#labels) `geckon.sleep: "off"` and `"on"` work here too. What is different on a server:

- **Containers with a common network sleep together**, because one that is asleep could not answer the others. If one of them publishes port 80 or 443, it is the web server for the others: such a network does not count, and those in it may sleep without a published port of their own. In the default network of Docker only those that declare a port may, because everybody gets there without asking.
- **A container on the host network** does not keep the other projects awake.
- **Traefik with access to the Docker socket** keeps projects with a healthcheck awake: Docker calls them unhealthy after a sleep, and Traefik would not let visitors in. The label `geckon.sleep: "on"` on Traefik lifts the ban, if this does not matter to you.

## What wakes a project

- A request to the name of its site.
- A connection to its published port or to its own address, from outside, from this server or from another container. **A port that is open to the whole internet is woken by any robot** that scans addresses. Publish it for this server only, `127.0.0.1:8080:80`, and let visitors come by name.
- A message on a WebSocket that is already open, within a second.
- `docker exec`, `docker compose` and the like, if they go [through geckon](#docker-commands).
- `sudo geckon wake shop`.

If a project is woken soon after it fell asleep, geckon waits twice as long before its next sleep, at most 16 hours. So a site that somebody checks every few minutes simply stays awake.

When a sleeping container is stopped, by whatever command, geckon wakes its project and brings the memory of this container back from swap at once, so a database has time to save its data. The same happens before the server shuts down and when Docker itself is restarted. Docker waits ten seconds and then kills whoever has not finished. For a big Redis on a slow disk this may be too few: 300 MB took 3-5 seconds on [the second disk below](#how-fast), so for 1 GB ten are not enough. Give such a service a longer `stop_grace_period` in the compose file, or stop it [through geckon](#docker-commands), which brings the memory back first and only then passes the command on.

## How fast

A site with 300 MB of its own data and a database took 390 MB together. Asleep they keep 15 MB in memory. How long the first visitor waits after that depends on the disk with the swap:

| Disk | A small page | A page that needs all 300 MB |
|---|---|---|
| a quick one | 0.02 s | 0.3 s |
| 3,000 requests and 125 MB a second | 0.1-0.2 s | 2.8 s |
| 1 ms away over the network | 0.7-1.1 s | 1.2 s |
| 8 ms for each read, like a busy hard disk | 2 s | 2-2.3 s |

We measured this in virtual machines on a Mac, mostly with Debian 12, and imitated the three slow disks. `sudo sh tests/server.sh server/target/release/geckon` measures it on your server, if there are no other containers on it yet. After a small page the rest of the memory stays in swap. If a program does nothing but wait for its memory for a whole second, geckon brings all of it at once, if twice as much memory is free. If not, it comes back piece by piece, and on the slowest of these disks a small page took 10 s.

Over `https` the first answer took 2-3 ms longer on the same computer, 9-11 ms instead of 7-8. The rest depends on how far away the visitor is: a new connection needs two more trips there and back than over `http`. With 50 ms for each a small page of a site that was awake took 160 ms instead of 55. One of these two trips is the price of [the key exchange](../SECURITY.md#on-a-linux-server) that geckon takes. The next requests on the same connection do without them.

geckon itself takes about 4 MB of memory at first, 12 MB after thousands of sleeps, and no more later. With seven containers asleep it uses 0.4 % of one core. A new connection over `https` costs it 1 ms of the processor instead of 0.1, and 100 MB of answers 50-70 ms instead of 20-25. An open connection usually takes 40 KB of memory, over `https` 60. geckon does not accept more than 2,000 at once, and when each of them did its worst, they took 265 MB together, over `https` 355. A few seconds after they had left, geckon was down to 9-15 MB.

## docker commands

A sleeping container is paused, and Docker refuses to work with it: `docker exec` and `docker compose up` end with "container is paused". So geckon has a Docker socket of its own, `/run/geckon/docker.sock`. It passes everything on to Docker and wakes the project first. Tell the `docker` command to use it, once for every user who needs it:

```sh
docker context create geckon --docker host=unix:///run/geckon/docker.sock
docker context use geckon      # docker context use default brings the old way back
```

Whoever may use Docker may use this socket too, and nobody else. geckon stops and starts together with Docker, so `sudo systemctl stop docker` works as before.

Programs that keep the usual socket, such as a control panel or a script of your CI, get that refusal. `sudo geckon wake shop` before their work helps. For a while after a wake-up Docker calls a container with a healthcheck unhealthy, until the next check has passed. Past the socket of geckon `docker compose up` may refuse to start those that depend on it, so wait for that check.

## Settings

Lines `name=value` in the file `/var/lib/geckon/config`. After a change run `sudo systemctl restart geckon`. A new `sleep_after` works at once.

| Setting | What it does | If you do not set it |
|---|---|---|
| `sleep_after` | after how many seconds without use a project falls asleep, `0`: only by hand | `900` |
| `names_port` | the port for sites by name, with an address if you need one: `127.0.0.1:8080`. `0` turns them off, over `https` too | `80` |
| `https_terms` | `agree`: you agree to the terms of the authority, for Let's Encrypt [these](https://letsencrypt.org/repository/) | `https` is off |
| `https_email` | your e-mail address, the authority gets it | `https` is off |
| `https_port` | the port for `https`, with an address if another program has this port on some other address of the server: `203.0.113.5:443`. `0` turns it off | `443` |
| `https_redirect` | `off`: do not send visitors from `http` to `https` | `on` |
| `https_authority` | another authority that speaks ACME and comes over `http` to look: the address of its directory. If this server does not trust it, name its certificate in `SSL_CERT_FILE` for the service. That file must not lie in `/root` or `/home`, the service does not see them | Let's Encrypt |

If your Docker listens somewhere else, set `DOCKER_HOST=unix:///path` for the service.

## Limits

- No HTTP/2 to the browser, a browser opens up to six connections to a site instead of one. HTTP/2 would add 21 crates and 365 KB to a program that is open to the internet, and a translator on top of them, because containers speak HTTP/1.1.
- No certificates for `*.example.com`, they need access to your DNS. Every name gets one of its own.
- At most 2,000 connections at once. When there are more, those on which nothing happens give their place away.
- One project is one group: containers with a common network sleep and wake only together.
- Docker commands past the socket of geckon do not wake anybody, see [above](#docker-commands).
- An answer that is not HTTP or has two lengths does not get to the visitor. `sudo journalctl -u geckon` names the site.
- A program that saves on a timer does not save in its sleep, and its last changes are lost if the server loses its power meanwhile. Redis is one of them: unless told otherwise, it saves a few changes only after an hour. With `redis-server --appendonly yes` it writes each one down within a second. PostgreSQL and MySQL save at once.
- Rootless Docker, Docker from snap, Podman, Docker Swarm and Kubernetes: no.
- On Linux older than 5.19, for example Ubuntu 22.04, the memory goes out in another way: geckon lowers the limit `memory.high` of a sleeping container for a moment and puts it back.
- While memory is coming back, two settings of Linux are different for these seconds: `vm.page-cluster` and `/sys/kernel/mm/swap/vma_ra_enabled`. With the usual ones it would read the swap page by page on any disk but a hard one.
- geckon runs as root, and its port is open to the internet. It refuses requests that two programs could understand differently, but nobody except us has looked for holes in it yet.
