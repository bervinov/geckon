//! What still keeps a project busy when nobody has used its ports for a long time: may it be put to sleep?
//!
//! Leaving a project awake does no harm. But if we put to sleep one that works on its own, then a bot, a mailing or
//! a scheduled backup silently stops, and nobody will understand why. So every doubt counts as work.

use std::{collections::HashMap, net::IpAddr};

/// The answer to the command look of guest/initrd/rootfs/geckon-ctl.
#[derive(Default)]
pub struct Look {
    /// By container id: processor time in hundredths of a second, memory and swap in bytes.
    pub usage: HashMap<String, [u64; 3]>,
    /// The id of the container and the command that started the process.
    pub commands: Vec<(String, String)>,
    /// Who has connected to whom and on which port.
    pub flows: Vec<(IpAddr, IpAddr, u16)>,
    /// The same about connections that have already closed. Only a server tells them apart.
    pub closed: Vec<(IpAddr, IpAddr, u16)>,
}

impl Look {
    /// None: the answer has not come whole.
    pub fn parse(text: &str) -> Option<Self> {
        let mut look = Look::default();
        for line in text.strip_suffix("ok\n")?.lines() {
            let Some((kind, (first, rest))) = line.split_once(' ').and_then(|(kind, rest)| Some((kind, rest.split_once(' ')?))) else {
                continue;
            };
            let mut words = rest.split(' ');
            match kind {
                "cpu" => {
                    let numbers = [(); 3].map(|_| words.next().and_then(|word| word.parse().ok()).unwrap_or(0));
                    look.usage.insert(first.into(), numbers);
                }
                "run" => look.commands.push((first.into(), rest.into())),
                _ => {
                    if let (Ok(from), Some(Ok(to))) = (first.parse(), words.next().map(str::parse)) {
                        let flow = (from, to, words.next().and_then(|port| port.parse().ok()).unwrap_or(0));
                        if kind == "was" { &mut look.closed } else { &mut look.flows }.push(flow);
                    }
                }
            }
        }
        Some(look)
    }
}

/// Whether the program works on a schedule: crond, celery beat, artisan schedule:work, airflow scheduler.
/// Good for container names too: app-scheduler-1. About PostgreSQL see pg_cron.
pub fn on_schedule(command: &str) -> bool {
    const WORDS: [&str; 14] = [
        "cron", "crond", "crontab", "anacron", "supercronic", "ofelia", "dkron", "beat", "celerybeat", "clockwork", "schedule",
        "scheduler", "rqscheduler", "qcluster",
    ];
    let known = |word: &str| {
        let name = word.rsplit('/').next().unwrap_or(word);
        name.split(|c: char| !c.is_ascii_alphanumeric()).any(|part| WORDS.contains(&part))
    };
    let celery = || command.contains("celery") && command.split_whitespace().any(|word| word == "-B");
    !postgres(command) && (command.split_whitespace().any(known) || celery())
}

/// PostgreSQL or one of its processes: "/usr/lib/postgresql/17/bin/postgres -D /data", "postgres: main: walwriter".
fn postgres(command: &str) -> bool {
    let program = command.split_whitespace().next().unwrap_or_default();
    program.rsplit('/').next() == Some("postgres") || program == "postgres:"
}

/// The scheduler inside PostgreSQL. Supabase starts it in every project, and most have no jobs for it. Only the database
/// knows that (see planned in src/projects/watch.rs).
pub fn pg_cron(command: &str) -> bool {
    postgres(command) && command.contains("pg_cron")
}

/// Puma with several workers kills those that gave no sign for a minute, even if they gave it right after waking:
/// it checks the time limit before it reads the signs. The request of a killed worker would be lost too.
pub fn kills_sleepers(command: &str) -> bool {
    command.starts_with("puma: cluster worker")
}

/// Programs for which time matters even without use: automation, monitoring, news readers.
pub fn works_alone(image: &str) -> Option<&'static str> {
    const NAMES: [&str; 24] = [
        "n8n", "node-red", "home-assistant", "uptime-kuma", "huginn", "kestra", "airflow", "jenkins", "changedetection", "cronicle",
        "healthchecks", "gatus", "watchtower", "activepieces", "windmill", "rundeck", "miniflux", "freshrss", "sonarr", "radarr",
        "prowlarr", "temporal", "cloudflared", "tailscale",
    ];
    let name = image.split('@').next()?.rsplit('/').next()?;
    NAMES.into_iter().find(|known| name.contains(known))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn look() {
        let text = "cpu abc 1500 1048576 4096\ncpu gone 0  \nrun abc nginx: master process nginx -g daemon off;\n\
                    net 172.18.0.3 1.1.1.1 443\nnet 192.168.127.1 172.18.0.4 80\n\
                    was fd00::3 2606:4700::1111 53\nok\n";
        let look = Look::parse(text).unwrap();
        assert_eq!(look.usage["abc"], [1500, 1 << 20, 4096]);
        assert_eq!(look.usage["gone"], [0; 3]);
        assert_eq!(look.commands, [("abc".to_string(), "nginx: master process nginx -g daemon off;".to_string())]);
        assert_eq!(look.flows[0], ("172.18.0.3".parse().unwrap(), "1.1.1.1".parse().unwrap(), 443));
        assert_eq!(look.flows.len(), 2);
        assert_eq!(look.closed, [("fd00::3".parse().unwrap(), "2606:4700::1111".parse().unwrap(), 53)]);
        assert!(Look::parse("cpu abc 1500 1048576 4096\n").is_none(), "the answer is cut short");
    }

    /// The script itself on a fake /proc and /sys: whose CPU time it sees.
    #[test]
    fn time_is_counted_even_where_proc_does_not_show_it() {
        let root = std::env::temp_dir().join(format!("geckon-usage-{}", std::process::id()));
        let put = |path: &str, text: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let group = |id: &str, programs: &str, spent: u32| {
            let files =
                [("cgroup.procs", programs), ("cpu.stat", &format!("usage_usec {spent}\nuser_usec 5\n")), ("memory.current", "9000\n")];
            files.iter().for_each(|(name, text)| put(&format!("sys/fs/cgroup/docker/{id}/{name}"), text));
            put(&format!("sys/fs/cgroup/docker/{id}/memory.stat"), "anon 1\ninactive_file 1000\n");
            put(&format!("sys/fs/cgroup/docker/{id}/memory.swap.current"), "4096\n");
        };
        // The time of a program is four numbers, the 14th to the 17th, and the 22nd is when it was started.
        let program = |pid: u32, parent: u32, spent: u32, born: u32| {
            put(
                &format!("proc/{pid}/stat"),
                &format!("{pid} (a b) c) S {parent} 3 4 5 6 7 8 9 10 11 {spent} 1 1 1 16 17 18 19 {born} 0 0\n"),
            );
        };
        put("proc/uptime", "200.05 90.00\n");
        group("plain", "10\n11\n12\n13\n14\n", 990_000_000);
        program(10, 1, 100, 5);
        program(11, 10, 20, 6);
        program(12, 1, 5000, 19_000); // a healthcheck: Docker has just started it next to the main program
        program(13, 1, 300, 7); // started the same way long ago, with docker exec
        program(14, 13, 40, 19_500);
        group("docker-inside", "", 12_345_678); // the programs are in groups further down

        let script = include_str!("../guest/initrd/rootfs/geckon-ctl");
        let script = ["proc", "sys"]
            .iter()
            .fold(script.to_string(), |text, name| text.replace(&format!("/{name}/"), &format!("{}/{name}/", root.display())));
        put("ask", "usage plain docker-inside gone\n");
        let ask = fs::File::open(root.join("ask")).unwrap();
        let answer = std::process::Command::new("/bin/sh").args(["-c", &script]).stdin(ask).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&answer.stderr), "");
        let usage = Look::parse(&String::from_utf8(answer.stdout).unwrap()).unwrap().usage;
        // A healthcheck does not count as work, and docker exec only since its third minute: 138 is 2/5 of 303 + 43.
        assert_eq!(usage["plain"], [103 + 23 + 138, 8000, 4096]);
        assert_eq!(usage["docker-inside"], [1234, 8000, 4096]);
        assert_eq!(usage["gone"], [0; 3]);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn schedule() {
        for command in [
            "crond -f -l 2",
            "/usr/sbin/cron -f",
            "busybox crond -f -L /dev/stdout",
            "/usr/local/bin/python /usr/local/bin/celery -A tasks beat -l info",
            "/usr/local/bin/python /usr/local/bin/celery -A tasks worker -B",
            "php artisan schedule:work",
            "/usr/bin/python3 /usr/local/bin/airflow scheduler",
            "/usr/local/bin/supercronic /etc/crontab",
            "solid-queue-scheduler(1.1.0): scheduling clear_finished_jobs",
            "node dist/scheduler.js",
            "shop-scheduler-1",
            "app-cron-1",
        ] {
            assert!(on_schedule(command), "{command}");
        }
        for command in [
            "nginx: master process nginx -g daemon off;",
            "postgres: TimescaleDB Background Worker Scheduler",
            "postgres: autovacuum launcher ",
            "postgres: pg_cron launcher ",
            "/usr/local/bin/postgres -c shared_preload_libraries=pg_cron",
            "/usr/local/bin/python /usr/local/bin/celery -A tasks worker -l info",
            "sidekiq 7.3.0 app [0 of 5 busy]",
            "php artisan queue:work --tries=3",
            "node /app/node_modules/.bin/vite --host",
            "/usr/lib/erlang/erts-15.2/bin/beam.smp -W w -MBas ageffcbf -s rabbit boot -noshell -noinput",
            "mariadbd",
            "redis-server *:6379",
            "shop-web-1",
            "heartbeat",
        ] {
            assert!(!on_schedule(command), "{command}");
        }
        assert!(pg_cron("postgres: main: pg_cron launcher "));
        assert!(pg_cron("/usr/local/bin/postgres -c shared_preload_libraries=pg_cron"));
        assert!(!pg_cron("postgres: main: walwriter ") && !pg_cron("vim pg_cron.sql"));
    }

    #[test]
    fn alone() {
        assert!(kills_sleepers("puma: cluster worker 0: 7 [shop]"));
        assert!(!kills_sleepers("puma 6.6.0 (tcp://0.0.0.0:3000) [shop]"));
        assert_eq!(works_alone("docker.n8n.io/n8nio/n8n:1.80"), Some("n8n"));
        assert_eq!(works_alone("louislam/uptime-kuma:1"), Some("uptime-kuma"));
        assert_eq!(works_alone("jenkins/jenkins:lts@sha256:abc"), Some("jenkins"));
        assert_eq!(works_alone("grafana/grafana"), None);
        assert_eq!(works_alone("postgres:17-alpine"), None);
    }
}
