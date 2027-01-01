# Moving from another Docker

[geckon](../README.md) · [All pages](README.md)

You can try geckon next to the Docker you have now: it keeps its own data and only reads from the old one. When you are sure that everything is here, remove the old Docker. Until then you can [go back](#going-back) with two commands.

```sh
docker --context orbstack compose stop   # in the folder of each project that runs there
geckon import --list                     # show what can be copied
geckon import                            # copy images and volumes
geckon use                               # only now switch to geckon
docker compose up -d                     # and start the projects here
```

`docker context ls` shows the name of your old Docker, here it is `orbstack`.

<p><picture>
  <source media="(prefers-color-scheme: dark)" srcset="img/move.dark.svg">
  <img alt="Images and named volumes are copied. Containers, volumes without a name and files that a program wrote inside its container are not." src="img/move.light.svg" width="600">
</picture></p>

- **Stop the old projects first.** A volume that a running container has open is skipped, and two projects cannot have the same port.
- **Copy before you start a project in geckon.** A volume that already has data here is left as it is. If you started it too early, run `docker --context geckon compose down -v` in its folder. That deletes the volumes of this project, only in geckon, and you can copy again.
- **The command is safe to repeat.** A volume shows up in geckon only when all of it has arrived.
- **To copy only a part,** name where from and what: `geckon import orbstack postgres:17 shop_pgdata`.

Not copied:

- containers. At the end geckon prints what to do: the `docker compose up` command for each project, the containers made without Compose, and the commands for networks made by hand;
- volumes without a name;
- files that a program wrote inside its container and not to a volume;
- settings of the old Docker itself, such as registry mirrors. OrbStack keeps them in `~/.orbstack/config/docker.json`. Copy what you need to [`~/.geckon/daemon.json`](settings.md#settings-of-docker-itself), the format is the same.

All `geckon import` needs is the ordinary Docker API. We have tested it with OrbStack 2.2.4 (Docker Engine 29.8.2, overlay2 storage): 17 images and 18 volumes arrived in 56 seconds, one more volume separately. Then we compared all 19 volumes, which is 23,103 files: contents, permissions and times were the same. Docker Desktop and Colima should do too, but we have not tried it with them yet. Volumes can only be copied from a Docker for Apple silicon. geckon only reads from that Docker; while a volume is being copied, a temporary container appears in it. Keep the old Docker until you have checked that everything is here.

## Going back

```sh
geckon stop       # so that the ports are free
geckon use off    # point the docker command to where it was
```

Then start your project in the old Docker. What the project wrote while it was in geckon stays in geckon.

## What works as usual

- Compose, builds, volumes;
- folders of the Mac at the same paths: [files on your Mac](files.md);
- TCP and UDP ports, TCP ports below 1024;
- `host.docker.internal` (and the names other Dockers use for the Mac, like `host.orb.internal`);
- containers with `network_mode: host`;
- your SSH agent, at the same path as in Docker Desktop: `/run/host-services/ssh-auth.sock`.

What does not work, or works differently, is in the [limits](limits.md).

**Old programs can connect too.** Docker 29 by itself refuses anything older than API 1.40, geckon accepts 1.24 and later, and that is enough for Traefik 2 and older Testcontainers. If a tool looks for Docker on its own and does not find it, tell it where:

```sh
export DOCKER_HOST=unix://$HOME/.geckon/docker.sock
```

## If you come from OrbStack

- **There are no `*.orb.local` addresses here.** Sites open at [`*.localhost`](addresses.md#addresses-without-ports), a database needs a published port.
- **Every time OrbStack starts, it points Docker to itself:** that is its setting `docker.set_context`. If `docker ps` suddenly shows the old containers, run `geckon use`.
- **You can remove OrbStack and keep the `docker` command.** Often `docker`, Compose and buildx are a part of OrbStack.app and would be gone together with it. `geckon use` sees that and [brings its own](install.md#the-docker-command). To make sure before you remove OrbStack:

  ```sh
  ls -l $(which docker) ~/.docker/cli-plugins
  ```

  If the answer mentions `OrbStack.app`, run `geckon use` once more and open a new window.

## Tools that start containers themselves

On 2 January 2027 we went through a day of work with three of them, on small projects of our own:

| Tool | What we did with it |
|---|---|
| Supabase CLI 3.8.0 | tables with access rules, sign-up, live updates, files, an Edge Function, Studio and mail; then migrations, `db reset`, `db diff`, types and database tests |
| DDEV 1.25.6 | two WordPress sites, one with Mutagen and one without: `ddev exec`, `mysql` and `wp`, edits on both sides, export and import, snapshots, mail, Xdebug |
| Testcontainers 12.2.4 for Node.js | PostgreSQL, Redis, networks, builds, Compose, a port of the Mac, ten databases at once, containers that wait for the next run |

All of this works, and after `geckon use` all three find geckon by themselves. What is different:

- **DDEV: all sites sleep and wake together,** because they stand behind one router. While they sleep, `ddev` commands work as usual.
- **DDEV after `geckon stop`:** its containers stay stopped, they have no `restart` rule. Run `ddev start`.
- **DDEV without Mutagen** (`ddev config --performance-mode=none`) was as quick here as with it: 21-22 ms for the main page of WordPress against 22-24 ms. An edit is then on the other side at once. With Mutagen, an edit does not wake a sleeping site, but the next request or command does, and brings the edit with it.
- **Supabase after `geckon stop`:** everything comes back by itself except Edge Functions. Run `supabase stop && supabase start`.
- **Supabase with jobs in `pg_cron`** does not fall asleep: nobody would run them. Without jobs it does.

geckon 0.3.0 runs all three too, but there Supabase and DDEV fall asleep only after `geckon sleep`, and Testcontainers needs the line with `DOCKER_HOST` [from above](#what-works-as-usual). The next version changes that.

## What we have tried

Besides the automatic checks, we worked with 11 small projects that we put together ourselves from real tools: Next.js, Vite, webpack, nodemon, tsx, Vitest, Jest, nginx, PostgreSQL, git and a Compose file with nine services. This work turned up 13 bugs and incompatibilities. With them fixed, nine of the projects run without any problems. The other two:

- After a sleep, the webpack project shows an edit later than usual, because its memory has to come back from disk: usually after 1.1 s, 1.4 s at worst, and after up to 11 s while the Mac is busy. All 38 edits arrived.
- A restart of the nine services while the Mac's disk is busy can take several seconds.
