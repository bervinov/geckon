# How sleep works

[geckon](../README.md) · [All pages](README.md)

A project is a Compose project or a single container. When nobody uses it for 15 minutes, geckon freezes it and moves nearly all of its memory to disk. The next request wakes it, and the same programs go on from the same place.

<p><picture>
  <source media="(prefers-color-scheme: dark)" srcset="img/wake.dark.svg">
  <img alt="A request comes to a sleeping project. geckon holds it while memory comes back from disk. The same programs answer it and go on from the same place." src="img/wake.light.svg" width="600">
</picture></p>

Sleep is `docker pause` for all containers of the project at once. After that Linux moves the project's memory to a swap file, and the freed pages go back to macOS. Each container keeps the last 8 MB it used: its programs need them first when they wake up, and reading them back from disk took most of the wait.

geckon listens on the project's ports itself. When a connection comes in, it thaws the containers, hands the connection over as soon as their programs are ready, and only then tells Docker. Containers that share a network sleep and wake together, so an app does not wait for a database that is still frozen. Projects behind one common web server do so too: all sites of [DDEV](moving.md#tools-that-start-containers-themselves) sleep and wake at once.

## When a project falls asleep

When **all** of this is true:

- it has a published TCP port or somebody has opened it by its [address](addresses.md), and nobody has used it for 15 minutes (`sleep_after` in the [settings](settings.md#settings));
- for the last 5 minutes it has not been busy on its own: it used less than 5 % of one core, nobody had a `docker exec` open in it, and it had no connections to the internet, to another project or to programs on your Mac;
- nothing in it looks like it works on a schedule: `cron`, Celery beat, `schedule:work`, or a program like n8n, Jenkins or Uptime Kuma. PostgreSQL with `pg_cron` counts only if it has jobs to run: geckon asks the database itself;
- it does not run [Puma with several workers](#puma-with-several-workers).

A program started with `docker exec -d` is not an open `docker exec`. It is work like any other in that container, and geckon looks at how busy it is.

If a project is woken within a minute and a half after it fell asleep, geckon waits twice as long before its next sleep: 30 minutes, then an hour, at most 16 hours. After a longer sleep the 15 minutes are back.

<p><picture>
  <source media="(prefers-color-scheme: dark)" srcset="img/day.dark.svg">
  <img alt="One day of a project. While requests come, its memory is taken. After 15 minutes without a request it falls asleep and the memory goes to disk. The next request wakes it." src="img/day.light.svg" width="600">
</picture></p>

| What it is | Does it sleep? |
|---|---|
| a site with its database, a queue and a worker in one project | yes, all together. The jobs of the worker come from the same project, and the first request wakes them all |
| a bot, a tunnel, a worker that takes jobs from a queue outside the project | no, it keeps running |
| a project with a published UDP port or with the host network | no |
| a project that no request could wake: it has no published TCP port and nobody has opened it by its address | no |
| a project with a container that you have paused yourself with `docker pause` | not on its own while the container is paused. That container stays paused when the project wakes up |

A browser tab left open does not keep a project awake. Live reload in such a tab sends the same short message again and again to check its connection, and geckon does not count that as use. A program that asks a port of the project every few minutes does count.

## Who is asleep, and why the others are not

`geckon status` tells you:

```
project blog - running, sleeps in 12 min
project bot - running, stays awake: bot is connected to 203.0.113.7:443
project shop - asleep for 42 min, 512 MB of its memory is on disk
sleep   1 of 3 projects asleep, 512 MB of their memory is on disk
```

`geckon sleep shop` puts a project to sleep now, `geckon wake shop` wakes it.

## What wakes a project

- A connection to any of its ports, or a request to its address. geckon holds a new connection until the programs inside are fully awake: without that, Meilisearch and gunicorn could answer the first request with an error. On a busy disk it waits for them up to 3 seconds and then hands the connection over anyway.
- `docker exec` and `docker compose`.
- An edit of its files on the Mac, so a page left open in the browser still reloads when you save.

A request from another container straight to its internal address does not wake a sleeping project.

The clock keeps going while a project sleeps, so timers that were due fire right after it wakes.

`docker ps` marks a sleeping container as `(Paused)`. Programs are told that it is running, and healthy if it fell asleep healthy: DDEV and the Supabase CLI ask about that before they do anything, and to Docker itself every paused container is unhealthy. After a wake-up this stays so until its healthcheck has passed again.

## How long the first answer takes

| When | First answer |
|---|---|
| after a long sleep, the Mac is idle | 0.15-0.5 s |
| after a long sleep, the Mac is very busy | usually 2 s, 6 s at worst |
| the project has just fallen asleep | 59-163 ms, 4 ms if it is only Redis |

We did not wait for hours in the first two tests: we emptied the file caches of Linux and macOS, so all of the project's memory had to come back from disk. The last line is the median of 9 tries, a few seconds after a project fell asleep, from the fastest of the four sample projects to the slowest. Measured on 24 and 25 December 2026 with an earlier build.

## How much memory it gives back

<p><picture>
  <source media="(prefers-color-scheme: dark)" srcset="img/memory.dark.svg">
  <img alt="Memory of the whole virtual machine: 2,704 MB with four projects awake, 795 MB with all of them asleep, 954 MB with one in use again." src="img/memory.light.svg" width="600">
</picture></p>

| Memory of the whole VM | |
|---|---|
| 4 projects up, all awake | 2,704 MB |
| the same projects, all asleep | 795 MB |
| one of them in use again | 954 MB |

These are sample projects of ours: Django, WordPress, Laravel and Next.js, 10 containers with their databases. The memory is what `geckon status` shows. The project had slept for five minutes, and its first answer took 0.25 s. Measured on 26 December 2026 on one Mac: M4 Pro, 24 GB, macOS 27.0.1.

Here is that run:

![Recording in Terminal: four projects are up, fall asleep, and one of them wakes on a request](demo.svg)

Keep more than 5 GB free on the Mac's disk: with less, projects still fall asleep, but their memory is not moved to disk.

The memory of a sleeping project is stored in `~/.geckon` and is not encrypted by geckon. FileVault covers it if you have it on.

## If you stop a sleeping project

`docker stop`, `docker compose restart` and `geckon stop` are safe for a sleeping project: geckon first brings its memory back from disk and only then asks the containers to exit, so Redis and databases have time to save their data.

`geckon stop` gives each container its own `stop_grace_period`, 10 seconds by default, and tells you which ones it is waiting for. Projects that slept and do not fit into memory together wake up and finish in turns. If Redis or a database is still writing its data when its time is up, geckon waits for it, up to a minute more. If yours takes longer, raise its `stop_grace_period`.

One exception: when a container such as Portainer stops a sleeping project through the Docker socket, geckon is not asked, and the project gets only the usual 10 seconds.

## Containers that keep other projects awake

- **On the `host` network.** Projects stay awake while such a container is running: it can reach them inside Linux, where geckon does not see it and could not wake them.
- **Traefik, autoheal, deunhealth or sablier** with access to the Docker socket. While one of them is running, projects with a healthcheck stay awake too: for a while after a sleep these programs would take them for unhealthy.

Each start of such a container counts as use: projects that were asleep wake up, and if it starts more often than every 15 minutes, they do not fall asleep at all. `geckon status` names the reason, and the label `geckon.sleep: "on"` on that container lifts the ban. Without it nothing falls asleep on its own for as long as you keep a container like node_exporter, Home Assistant or a buildx builder with `network=host` running. To let only one project sleep, put the label on every container of that project instead.

## Labels

What geckon cannot recognize is a timer hidden inside your own program, or a job that a queue should start an hour from now. Tell it to leave that project alone:

```yaml
labels:
  geckon.sleep: "off"
```

The label `geckon.sleep: "on"` does the opposite: the container may be frozen whatever it is busy with. It works for one container, so put it on each one that keeps the project awake. It does not help a project that has a UDP port, the host network or nothing to wake it by, or while a `docker exec` is open in it. When you close the Terminal window of such a shell, Docker leaves it running, so leave it with `exit`.

### Puma with several workers

After a sleep, Puma's main process would decide that its workers are stuck and kill them. geckon notices this and keeps such a project awake, so you do not have to turn sleep off yourself. If you want it to sleep, run Puma in a single process (`workers 0`), as a plain `bin/rails server` does.

Do not put Puma with several workers to sleep, neither with the label nor with `geckon sleep`: when it wakes up, it kills its own workers, and the first request can be lost. That happened to 16 of 48 in our test, and a second request went through every time.

## What we have tried

So far we have tried sleep only on projects that we put together ourselves. The last eight: WordPress with MariaDB, Django with Celery and Redis, Node with RabbitMQ, Next.js with PostgreSQL, Node with MongoDB, Vite, Laravel with MySQL and Redis, Rails with Sidekiq and Redis. We cut the wait from 15 minutes to 45 seconds, and all eight fell asleep on their own. Then we put them to sleep by command, 70 times in all, waited until their memory was on disk and sent a request: all 70 answers were right.

On 2 January 2027 we left a [Supabase and a DDEV](moving.md#tools-that-start-containers-themselves) project alone with the usual 15 minutes: 13 containers and two WordPress sites. Both fell asleep on their own, and the whole virtual machine went from 2,957 MB to 1,258 MB. The first answers took 0.33 and 0.36 s. The router of DDEV looks for a new version of itself ten minutes after its start and then once a day: while it is connected, the sites stay awake, a few minutes longer than usual.

If yours does not fall asleep, or does not wake up the way it was, please [tell us](troubleshooting.md#how-to-report-a-bug).
