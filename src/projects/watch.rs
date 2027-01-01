//! The watch: finds projects that have not been used for a while and are not busy themselves, and puts them to sleep.

use std::{
    io::Read,
    net::{Ipv4Addr, SocketAddr},
};

use super::*;

/// We look at projects at least this often, and when the time until sleep is short, ten times during it.
const PERIOD: Duration = Duration::from_secs(30);
/// A CPU measurement older than this (ms) will not do: the project could have been used since then.
const STALE: u64 = 3 * PERIOD.as_millis() as u64;
/// The memory of a sleeping project goes to disk after this fraction of `sleep_after`. Not sooner: it may be needed.
const LINGER: u32 = 15;
/// The share of one core above which we think that a project is busy.
const BUSY: f64 = 0.05;
/// How long a project must do nothing, so that rare work is not taken for idleness.
const QUIET: Duration = Duration::from_secs(300);

impl Projects {
    /// Puts to sleep the projects that nobody has used for a long time.
    pub fn watch_idle(self: &Arc<Self>) {
        loop {
            sleep(self.limit().map_or(PERIOD, |limit| (limit / 10).clamp(Duration::from_secs(1), PERIOD)));
            let Some(limit) = self.limit() else { continue };
            if full(&self.home).is_some() {
                // Docker waits for the disk together with the containers and cannot pause anybody.
                self.all().iter().for_each(|project| project.busy_with(self.now(), "this Mac ran out of disk space".into()));
                continue;
            }
            let mut idle = Vec::new();
            for project in self.all() {
                if project.asleep.load(SeqCst) {
                    self.notice_manual_wake(&project);
                } else if self.never(&project).is_some() {
                    project.unwatched.store(self.now(), SeqCst);
                } else if self.left(&project, limit) <= limit.min(QUIET) {
                    idle.push(project);
                }
            }
            let pairs = lock(&self.pairs).len();
            if let Some(look) = (!idle.is_empty()).then(|| self.look("look", &idle)).and_then(Result::ok) {
                idle.iter().for_each(|project| self.consider(project, &look));
            }
            if lock(&self.pairs).len() > pairs {
                self.regroup(&lock(&self.list));
            }
        }
    }

    /// Why the project must not fall asleep even if it is not busy with anything.
    pub(super) fn never(&self, project: &Project) -> Option<String> {
        project.never().or_else(|| {
            let meddlers = lock(&self.meddlers);
            let victim = |m: &Meddler| project.containers.iter().find(|c| (m.host || c.checked) && !c.willing && c.id != m.id);
            let (Meddler { name, host, .. }, victim) = meddlers.iter().find_map(|meddler| Some((meddler, &victim(meddler)?.name)))?;
            Some(if *host {
                format!("{name} uses the host network and could not wake {victim}, label geckon.sleep=on lets it sleep")
            } else {
                format!("{name} watches Docker and would take {victim} for unhealthy after sleep, label geckon.sleep=on lets it sleep")
            })
        })
    }

    /// Why a running project does not fall asleep on its own. None: it will in due time, or it sleeps only on command.
    pub(super) fn awake(&self, project: &Project) -> Option<String> {
        let quiet = self.limit()?.min(QUIET).as_millis() as u64;
        let busy = lock(&project.busy).clone().filter(|(at, _)| self.now() - at < quiet).map(|(_, reason)| reason);
        self.never(project).or(busy)
    }

    /// How much longer to wait before sleep if nobody uses the project and it does nothing on its own.
    pub(super) fn left(&self, project: &Project, limit: Duration) -> Duration {
        let unused = (limit * (1 << project.restless.load(SeqCst))).saturating_sub(self.past(&project.used));
        // A project that was allowed to sleep only just now is watched for all of QUIET from the start: otherwise one
        // that works once in a few minutes would fall asleep right after the first look.
        let busy = lock(&project.busy).as_ref().map_or(0, |(at, _)| *at).max(project.unwatched.load(SeqCst));
        let quiet = limit.min(QUIET).saturating_sub(Duration::from_millis(self.now().saturating_sub(busy)));
        if busy > 0 { unused.max(quiet) } else { unused }
    }

    /// What happens in containers of these projects. usage asks only for memory and CPU, sleeping ones stay untouched.
    pub(super) fn look(&self, command: &str, projects: &[Arc<Project>]) -> Result<Look> {
        let ids: Vec<&str> = projects.iter().flat_map(|p| &p.containers).map(|c| c.id.as_str()).collect();
        let answer = control(&self.home, &format!("{command} {}", ids.join(" ")))?;
        Look::parse(&answer).ok_or_else(|| "geckon-ctl look".into())
    }

    fn consider(self: &Arc<Self>, project: &Arc<Project>, look: &Look) {
        let used = project.used.load(SeqCst);
        let ticks = project.containers.iter().filter(|c| !c.willing).filter_map(|c| look.usage.get(&c.id)).map(|usage| usage[0]).sum();
        let before = lock(&project.cpu).replace((self.now(), ticks));
        let mut reason = self.occupation(project, look);
        let Some((at, before)) = before.filter(|(at, _)| self.now() - at < STALE) else {
            return if let Some(reason) = reason {
                project.busy_with(self.now(), reason)
            };
        };
        let load = ticks.saturating_sub(before) as f64 * 10.0 / (self.now() - at).max(1) as f64;
        if reason.is_none() && load > BUSY {
            let percent = (load * 100.0).round();
            reason = Some(format!("busy, CPU {percent}%"));
        }
        let due = || self.limit().filter(|&limit| self.left(project, limit).is_zero());
        if reason.is_none() && due().is_some() {
            match self.opened(project).map(|opened| opened.or_else(|| self.planned(project, look))) {
                Ok(None) => {
                    // Docker could think for seconds, and meanwhile the user could put the sleep off or forbid it.
                    if let Some(limit) = due() {
                        self.sleep_unless_used(project, used, limit / LINGER);
                    }
                    return;
                }
                Ok(opened) => reason = opened,
                Err(_) => {} // the container has just stopped or Docker is busy
            }
        }
        if let Some(reason) = reason {
            project.busy_with(self.now(), reason);
        }
    }

    /// What the project is busy with on its own.
    fn occupation(&self, project: &Project, look: &Look) -> Option<String> {
        for container in project.containers.iter().filter(|c| !c.willing) {
            let mut commands = look.commands.iter().filter(|(id, _)| *id == container.id);
            if container.scheduled || commands.any(|(_, command)| on_schedule(command)) {
                return Some(format!("{} runs jobs on a schedule", container.name));
            }
            if look.commands.iter().any(|(id, command)| *id == container.id && kills_sleepers(command)) {
                return Some(format!("Puma in {} kills workers that slept, with workers 0 it can sleep", container.name));
            }
        }
        let inside = |address: IpAddr| {
            let near = |(own, bits): &(IpAddr, u32)| match (own, address) {
                (IpAddr::V4(own), IpAddr::V4(other)) => (own.to_bits() ^ other.to_bits()).checked_shr(32 - bits).unwrap_or(0) == 0,
                (IpAddr::V6(own), IpAddr::V6(other)) => (own.to_bits() ^ other.to_bits()).checked_shr(128 - bits).unwrap_or(0) == 0,
                _ => false,
            };
            project.containers.iter().flat_map(|c| &c.addresses).any(near)
        };
        let owner = |address: IpAddr| move |c: &&Container| c.addresses.iter().any(|(own, _)| *own == address);
        // A client that has left is no reason to stay awake, but a program that asks somebody else every few minutes is.
        let asked = look.closed.iter().filter(|(from, ..)| project.containers.iter().any(|c| owner(*from)(&c)));
        for &(from, to, port) in look.flows.iter().chain(asked).filter(|(from, ..)| *from != GATEWAY) {
            if let Some(container) = project.containers.iter().find(owner(from)) {
                // Container ports are also reached through the Mac, and such a project will wake up on its own.
                let host = container.host.contains(&to);
                let ours = host && self.map.read().unwrap_or_else(PoisonError::into_inner).ports.contains_key(&port);
                let outside = host || !inside(to) && to != GATEWAY && !to.is_multicast() && to != Ipv4Addr::BROADCAST;
                if !container.willing && !ours && outside {
                    return Some(format!("{} is connected to {}", container.name, SocketAddr::new(to, port)));
                }
            } else if let Some(container) = project.containers.iter().find(owner(to)) {
                let others = self.all();
                let other = others.iter().flat_map(|other| &other.containers).find(owner(from));
                // On a server clients do not come through us, and whoever comes wakes the project (see src/server/knock.rs).
                if cfg!(target_os = "linux") {
                    if !container.willing {
                        let who = other.map_or_else(|| from.to_string(), |other| other.name.clone());
                        return Some(format!("{who} is connected to {}", container.name));
                    }
                } else if let Some(other) = other {
                    lock(&self.pairs).insert([container.id.clone(), other.id.clone()]);
                    return Some(format!("{} is connected to it", other.name));
                }
            }
        }
        None
    }

    /// Whether the user has stopped a container, or docker exec or geckon debug is open in it.
    pub(super) fn opened(&self, project: &Project) -> Result<Option<String>> {
        if !self.inform(project) {
            return Err("docker unpause".into());
        }
        let line = |list: &[Value]| list.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ");
        for container in &project.containers {
            let (info, name) = (self.inspect(container)?, &container.name);
            if lock(&self.debugged).contains(&container.id) {
                return Ok(Some(format!("geckon debug is open in {name}")));
            }
            if info["State"]["Paused"] == true {
                return Ok(Some(format!("{name} was paused by hand")));
            }
            // Docker runs healthcheck the same way, but nobody cares about those.
            let check = info["Config"]["Healthcheck"]["Test"].as_array().and_then(|test| test.get(1..)).map(line).unwrap_or_default();
            for id in info["ExecIDs"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                let Ok(exec) = http::json(&self.home.vm_docker(), &format!("/exec/{id}/json")) else { continue };
                let process = &exec["ProcessConfig"];
                let command = format!(
                    "{} {}",
                    process["entrypoint"].as_str().unwrap_or_default(),
                    process["arguments"].as_array().map_or(String::new(), |list| line(list))
                );
                // Nobody sits in one started with docker exec -d. This is a program of the container like all others, and we look
                // at what it does: DDEV starts its web server this way. Mutagen, which carries files for DDEV, never leaves, but it
                // works only when a file changes, and after a sleep it goes on from the same place.
                let attached = ["OpenStdin", "OpenStdout", "OpenStderr"].iter().any(|end| exec[*end] != false);
                let person = attached && !command.contains("/mutagen-agent ");
                if exec["Running"] == true && person && (check.is_empty() || !command.trim_end().ends_with(&check)) {
                    return Ok(Some(format!("docker exec is open in {name}")));
                }
            }
        }
        Ok(None)
    }

    /// Whether there are jobs for the scheduler inside PostgreSQL (see pg_cron in src/idle.rs). We ask the database itself. If
    /// it does not answer, because it wants a password or there is no psql, there may be some.
    pub(super) fn planned(&self, project: &Project, look: &Look) -> Option<String> {
        const ASK: &str = r#"PGCONNECT_TIMEOUT=2 PGOPTIONS='-c statement_timeout=2s' psql -wqXAt -v ON_ERROR_STOP=1 \
-U "${POSTGRES_USER:-postgres}" -d postgres <<'END'
select current_setting('cron.database_name') as base \gset
\c :"base"
set row_security = off;
select to_regclass('cron.job') is null as none \gset
\if :none
\echo 0
\else
select count(*) from cron.job where active;
\endif
END"#;
        let cron = |c: &&Container| !c.willing && look.commands.iter().any(|(id, command)| *id == c.id && pg_cron(command));
        let idle = |c: &Container| self.run(c, ASK).is_ok_and(|answer| answer.trim() == "0");
        let busy = project.containers.iter().filter(cron).find(|c| !idle(c))?;
        Some(format!("{} runs jobs on a schedule", busy.name))
    }

    /// Runs a command in a container, past our own count of docker exec. Returns what it has printed.
    fn run(&self, container: &Container, command: &str) -> Result<String> {
        let docker = self.home.vm_docker();
        let exec = json!({"AttachStdout": true, "Tty": true, "Cmd": ["sh", "-c", command]}).to_string();
        let exec: Value = serde_json::from_reader(http::open(&docker, "POST", &format!("/containers/{}/exec", container.id), &exec)?)?;
        let start = format!("/exec/{}/start", exec["Id"].as_str().unwrap_or_default());
        let mut answer = String::new();
        http::open(&docker, "POST", &start, r#"{"Tty": true}"#)?.read_to_string(&mut answer)?;
        Ok(answer)
    }

    /// The containers could have been woken without us, by docker unpause.
    pub(super) fn notice_manual_wake(&self, project: &Project) {
        // Docker can be silent for seconds, and a request to a sleeping project must not wait for it. So
        // we ask without taking the turn and believe the answer only if this is still the same sleep.
        let slept = project.slept.load(SeqCst);
        let paused = |c: &Container| self.inspect(c).map_or(true, |info| info["State"]["Paused"] == true);
        if project.ours().any(paused) {
            return;
        }
        let _turn = lock(&project.turn);
        if project.asleep.load(SeqCst) && project.slept.load(SeqCst) == slept {
            project.used.store(self.now(), SeqCst);
            project.asleep.store(false, SeqCst);
            self.let_in(project);
        }
    }
}
