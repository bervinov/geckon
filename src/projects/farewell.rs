//! A container that will not hear the request to stop is ended at once. Only on the Mac: there Linux tells us who hears.

use std::io::Read;

use super::{leaving::LIFE, *};

impl Leaving {
    /// Containers that cannot hear a request to stop are not hurried while this one finishes its work: it may be working
    /// for them (see others in guest/modules/geckon-helper.c). If the helper has not answered, nobody may be hurried.
    pub fn tell(&self) -> bool {
        self.projects.helper.ask(&format!("leave {}\n", self.id), Duration::from_secs(1)).unwrap_or(false)
    }

    /// Python, sh and Node never hear the request to stop, and after 10 seconds Docker kills them. The helper learns it
    /// from the kernel and kills them at once (see stop in guest/modules/geckon-helper.c). It is the same as pressing
    /// stop 10 seconds earlier, if nothing has come into the container from outside since then.
    pub fn hurry(&mut self) {
        let until = Instant::now() + Duration::from_secs(1); // one limit for all questions: the request itself waits
        let question = self.projects.farewell(&self.id, 1, until);
        self._watch = question.and_then(|question| {
            self.projects.helper.open(&format!("stop {question}\n"), until.saturating_duration_since(Instant::now())).ok()?
        });
    }
}

impl Projects {
    /// The container is about to be stopped. Unmounting its files later, the kernel waits until everything unwritten is
    /// on the disk. Let it start at once, while the program is ending (see write_out in guest/modules/geckon-helper.c).
    pub fn flush(&self) {
        let _ = self.helper.ask("flush\n", Duration::from_millis(100));
    }

    /// Which container the helper should end if it does not hear the request, after which signal and how many milliseconds at
    /// the earliest. `known` is how many requests to stop this container we know about. None means to wait like Docker.
    fn farewell(&self, id: &str, known: usize, until: Instant) -> Option<String> {
        let all = self.all();
        let (project, container) = container(&all, id)?;
        let ask = |path: String| -> Option<Value> {
            let left = until.saturating_duration_since(Instant::now());
            serde_json::from_reader(http::wait(&self.home.vm_docker(), "GET", &path, "", left).ok()?).ok()
        };
        let info = ask(format!("/containers/{}/json", container.id))?;
        let config = &info["Config"];
        let file = std::fs::read_to_string(self.home.0.join("daemon.json")).unwrap_or_default();
        // A pause that we made is ended by Linux itself before shutting down, and the time under it does not count.
        let (now, resting) = match project.asleep.load(SeqCst) {
            true => (project.slept.load(SeqCst), !container.by_hand.load(SeqCst)),
            false => (self.now(), false),
        };
        // The user has decided how long to wait, or this is the second stop of the same container. And a container
        // on the host network reaches the others right inside Linux, so we cannot see when.
        let paused = info["State"]["Paused"] != false && !resting;
        // Without its own address it lives in another container's network, as behind a VPN: who talks to it is unknown.
        let own = container.addresses.iter().filter(|(own, _)| own.is_ipv4()); // geckon-ctl compares only these
        let addresses: String = own.map(|(own, bits)| format!(" {own}/{bits}")).collect();
        let foreign = addresses.is_empty() && info["HostConfig"]["NetworkMode"] != "none";
        let decided = paused || foreign || !config["StopTimeout"].is_null() || file.contains("default-stop-timeout");
        let again = lock(&self.leaving).iter().filter(|leaving| **leaving == container.id).count() > known;
        if decided || again || info["HostConfig"]["PidMode"] != "" || lock(&self.meddlers).iter().any(|meddler| meddler.host) {
            return None;
        }
        let signal = number(config["StopSignal"].as_str().unwrap_or("TERM"))?;
        // Jobs also come through neighbors in the project: docker compose exec redis redis-cli lpush. If Docker
        // has not said whose exec it is, we take it for ours.
        let execs = lock(&self.execs).clone().into_iter().filter(|(id, _)| {
            ask(format!("/exec/{id}/json")).is_none_or(|exec| project.containers.iter().any(|own| exec["ContainerID"] == *own.id))
        });
        let entered = execs.map(|(_, at)| at).max().unwrap_or(0).max(project.entered.load(SeqCst));
        let rest = (entered + LIFE).saturating_sub(now);
        Some(format!("{} {} {signal} {rest}{addresses}", container.id, info["State"]["Pid"]))
    }

    /// The same for all running ones, separated by ";": geckon itself shuts down, and Linux stops them (see geckon-stop).
    pub fn farewells(&self) -> String {
        let (all, until) = (self.all(), Instant::now() + Duration::from_secs(1));
        let each = all.iter().flat_map(|project| &project.containers);
        each.filter_map(|container| self.farewell(&container.id, 0, until)).collect::<Vec<_>>().join(";")
    }
}

/// The number of a Linux signal by its name or number, the way Docker understands them.
pub(super) fn number(signal: &str) -> Option<usize> {
    const NAMES: &str = "HUP INT QUIT ILL TRAP ABRT BUS FPE KILL USR1 SEGV USR2 PIPE ALRM TERM STKFLT CHLD CONT STOP TSTP TTIN TTOU URG XCPU XFSZ VTALRM PROF WINCH IO PWR SYS";
    let name = signal.to_uppercase();
    let name = name.strip_prefix("SIG").unwrap_or(&name);
    if let Some(more) = name.strip_prefix("RTMIN") {
        return if more.is_empty() { Some(34) } else { Some(34 + more.strip_prefix('+')?.parse::<usize>().ok()?) };
    }
    let known = || NAMES.split(' ').position(|known| known == name).map(|at| at + 1);
    name.parse().ok().or_else(known).filter(|number| (1..=64).contains(number))
}

/// The command that shuts Linux down: it says which ones not to wait for (see farewells). Without an answer we wait for all.
pub fn poweroff(home: &Home) -> String {
    let mut farewells = String::new();
    let asked = http::wait(&home.docker(), "POST", "/geckon/farewells", "", Duration::from_secs(2));
    let whole = asked.is_ok_and(|mut answer| answer.read_to_string(&mut farewells).is_ok());
    if whole { format!("poweroff {farewells}") } else { "poweroff".into() }
}
