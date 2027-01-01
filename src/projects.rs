//! Projects: groups of containers that fall asleep together when idle and wake up when used.

use std::{
    collections::{BTreeSet, HashMap},
    fmt::Write as _,
    net::{IpAddr, Shutdown},
    os::unix::net::UnixStream,
    sync::{
        Arc, Mutex, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst},
    },
    thread::sleep,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::{
    Result,
    clock::always,
    helper::{Helper, control},
    home::Home,
    http,
    idle::{Look, kills_sleepers, on_schedule, pg_cron, works_alone},
    net::GATEWAY,
    system::{PLACE, full, tight},
    text::note,
    threads::{lock, spawn, together},
};

mod command;
#[cfg_attr(target_os = "linux", path = "server/farewell.rs")]
mod farewell;
mod group;
mod leaving;
mod portrait;
pub mod report;
#[cfg(all(test, target_os = "macos"))]
mod tests;
mod watch;

#[cfg(target_os = "macos")]
pub use farewell::poweroff;
pub use group::container_name;
pub use leaving::Leaving;

/// The helper gives programs up to 3 seconds to come round, and we wait for it as long, with a margin.
const WAKE: Duration = Duration::from_millis(3500);
/// How often Docker checks health and how long it waits for an answer by default, in milliseconds.
const CHECKUP: u64 = 30_000;

pub struct Container {
    id: String,
    name: String,
    /// Addresses in Docker networks and how many bits of them belong to the network itself.
    addresses: Vec<(IpAddr, u32)>,
    /// The Mac or the server itself, as the container sees it.
    host: Vec<IpAddr>,
    /// The label geckon.sleep=on: sleep will not harm it, whatever it is busy with.
    willing: bool,
    /// Judging by the name, it runs something on a schedule.
    scheduled: bool,
    /// Docker checks its health: it has a healthcheck.
    checked: bool,
    /// If it fell asleep healthy: how many milliseconds after waking up healthcheck will confirm that.
    healthy: AtomicU64,
    /// A person paused it before the project fell asleep. It does not fall asleep or wake up with the others.
    by_hand: AtomicBool,
}

pub struct Project {
    pub name: String,
    /// A Compose project, not separate containers.
    compose: bool,
    containers: Vec<Container>,
    /// Why the project must not be put to sleep until its members change.
    never: Option<String>,
    /// It will wake when used: it has an open port or somebody has already come to it by name.
    wakeable: AtomicBool,
    /// When we last saw it busy with something, and with what.
    busy: Mutex<Option<(u64, String)>>,
    /// Until when nobody watched it: it was not allowed to sleep, whatever it did.
    unwatched: AtomicU64,
    asleep: AtomicBool,
    /// When it woke up. Here and below time is in milliseconds since the start of geckon.
    woke: AtomicU64,
    /// When it fell asleep.
    slept: AtomicU64,
    /// When it began to fall asleep, by a clock that keeps going while the Mac itself sleeps.
    dozed: AtomicU64,
    /// How many times in a row it was woken as soon as it fell asleep: that means some program keeps asking it.
    restless: AtomicU32,
    /// When the project was used.
    used: AtomicU64,
    /// When something last came into it from outside. The time it was asleep does not count.
    entered: AtomicU64,
    /// Falling asleep and waking up must not happen at the same time.
    turn: Mutex<()>,
    /// The containers already work, and Docker still thinks that they are asleep (see inform).
    behind: Mutex<bool>,
    /// The last measurement: when, and how much processor time had been spent by then.
    cpu: Mutex<Option<(u64, u64)>>,
    /// Ports whose new clients the network holds until the project wakes.
    held: Mutex<Vec<u16>>,
}

impl Project {
    /// All except those paused by hand.
    fn ours(&self) -> impl Iterator<Item = &Container> {
        self.containers.iter().filter(|c| !c.by_hand.load(SeqCst))
    }

    pub fn ids(&self) -> String {
        self.ours().map(|c| c.id.as_str()).collect::<Vec<_>>().join(" ")
    }

    #[cfg(target_os = "linux")]
    pub fn addresses(&self) -> Vec<IpAddr> {
        self.containers.iter().flat_map(|c| &c.addresses).map(|(address, _)| *address).collect()
    }

    /// Why it must not fall asleep, whatever the other projects are.
    fn never(&self) -> Option<String> {
        let nobody = || "no ports to wake it by".to_string();
        self.never.clone().or_else(|| (!self.wakeable.load(SeqCst)).then(nobody))
    }

    /// How long it has been asleep. The other clocks stand still while the Mac sleeps, a night with the lid closed would be a minute to them.
    fn rest(&self) -> Duration {
        always().saturating_sub(Duration::from_millis(self.dozed.load(SeqCst)))
    }

    fn busy_with(&self, now: u64, reason: String) {
        *lock(&self.busy) = Some((now, reason));
    }
}

#[derive(Default)]
struct Map {
    projects: Vec<Arc<Project>>,
    ports: HashMap<u16, Arc<Project>>,
}

/// Learns that a project is about to fall asleep (true) or has woken up (false), and its published ports.
type Herald = Box<dyn Fn(bool, &Project, &[u16]) + Send + Sync>;

/// A container because of which other projects stay awake too.
struct Meddler {
    id: String,
    name: String,
    /// It is on the host network: it talks to the rest right inside Linux, and we see only what goes through the Mac.
    host: bool,
}

/// The order of taking locks: `list`, `turn` of a project, its `behind`, then any other. Under the first three we
/// wait for Docker, this can take seconds. The others are held for one action, and no new ones are taken inside
/// them. One exception: while `held` is taken, its ports go to the network, and the link to it has its own lock.
pub struct Projects {
    home: Home,
    helper: Helper,
    began: Instant,
    map: RwLock<Map>,
    /// The last list of running containers.
    list: Mutex<Value>,
    /// Containers that talked to each other without a common network: they too should sleep together.
    pairs: Mutex<BTreeSet<[String; 2]>>,
    /// Networks of common web servers. They stay here while such a server is being restarted: that is no reason to wake everyone.
    lobbies: Mutex<BTreeSet<String>>,
    /// Until what time Docker may consider containers that have slept unhealthy.
    recovering: AtomicU64,
    /// Containers that are being stopped now.
    leaving: Mutex<Vec<String>>,
    /// Containers where geckon debug is open.
    debugged: Mutex<Vec<String>>,
    /// Recent docker execs: the ID and when it last got some input or ended.
    execs: Mutex<HashMap<String, u64>>,
    /// The containers that keep other projects awake too.
    meddlers: Mutex<Vec<Meddler>>,
    /// On the Mac the network of the VM holds new clients of these ports meanwhile. On a server containers get a mark.
    pub herald: OnceLock<Herald>,
    /// Ports of the Mac and *.localhost addresses for `geckon status --json` (see sync in src/ports.rs).
    pub links: Mutex<Value>,
    /// The subscription to Docker events, by which src/ports.rs follows the containers.
    pub events: Mutex<Option<UnixStream>>,
}

impl Projects {
    pub fn new(home: Home) -> Self {
        Projects {
            helper: Helper::new(&home),
            home,
            began: Instant::now(),
            map: RwLock::default(),
            list: Mutex::default(),
            pairs: Mutex::default(),
            lobbies: Mutex::default(),
            recovering: AtomicU64::default(),
            leaving: Mutex::default(),
            debugged: Mutex::default(),
            execs: Mutex::default(),
            meddlers: Mutex::default(),
            herald: OnceLock::new(),
            links: Mutex::default(),
            events: Mutex::default(),
        }
    }

    /// How long without use before sleep. None: only by hand. It can change at any time, so we read the settings each time.
    fn limit(&self) -> Option<Duration> {
        Some(self.home.sleep_after()).filter(|&limit| limit > 0).map(Duration::from_secs)
    }

    fn now(&self) -> u64 {
        self.began.elapsed().as_millis() as u64
    }

    /// How much time has passed since this moment.
    fn past(&self, moment: &AtomicU64) -> Duration {
        Duration::from_millis(self.now().saturating_sub(moment.load(SeqCst)))
    }

    fn all(&self) -> Vec<Arc<Project>> {
        self.map.read().unwrap_or_else(PoisonError::into_inner).projects.clone()
    }

    /// Searches by the project name, the container name or the beginning of its id.
    pub fn find(&self, name: &str) -> Option<Arc<Project>> {
        let all = self.all();
        let named = all.iter().find(|project| project.name == name || project.name.split('+').any(|part| part == name));
        named.or_else(|| Some(container(&all, name)?.0)).cloned()
    }

    /// A project put to sleep by command though this docker exec is open in it. We ask Docker only if something is asleep.
    pub fn sleeper(&self, entry: &str) -> Option<Arc<Project>> {
        let sleeps = |project: &Arc<Project>| project.asleep.load(SeqCst);
        let id = entry.strip_prefix("exec/").filter(|_| self.all().iter().any(sleeps))?;
        let exec = http::json(&self.home.vm_docker(), &format!("/exec/{id}/json")).ok()?;
        self.find(exec["ContainerID"].as_str()?).filter(sleeps)
    }

    /// Called on every use of a port. Returns when the project is certainly awake.
    pub fn touch_port(self: &Arc<Self>, port: u16) {
        let map = self.map.read().unwrap_or_else(PoisonError::into_inner);
        if let Some(project) = map.ports.get(&port).cloned() {
            drop(map);
            self.touch(&project);
            project.entered.store(self.now(), SeqCst);
        }
    }

    /// The same for use by name (see src/names.rs). The address is that of the container inside Linux.
    pub fn touch_address(self: &Arc<Self>, address: IpAddr) {
        if let Some(project) = self.owner(address) {
            project.wakeable.store(true, SeqCst);
            self.touch(&project);
            project.entered.store(self.now(), SeqCst);
        }
    }

    /// Whether this is the address of a container.
    #[cfg(target_os = "linux")]
    pub fn has(&self, address: IpAddr) -> bool {
        self.owner(address).is_some()
    }

    /// This container has a site, so a request may come to it by name at any time.
    #[cfg(target_os = "linux")]
    pub fn expect(&self, address: IpAddr) {
        if let Some(project) = self.owner(address) {
            project.wakeable.store(true, SeqCst);
        }
    }

    /// Somebody has come to a container past our port (see src/server/knock.rs). True: it is asleep and has to be woken.
    #[cfg(target_os = "linux")]
    pub fn visit(self: &Arc<Self>, from: IpAddr, to: IpAddr) -> bool {
        let Some(project) = self.owner(to) else { return false };
        if self.owner(from).is_some_and(|other| Arc::ptr_eq(&other, &project)) {
            return false; // its own containers talk to each other
        }
        let asleep = project.asleep.load(SeqCst);
        if !asleep {
            self.touch_address(to);
        }
        asleep
    }

    /// The same for those of whom Linux has not told us: `waits` looks whether anybody from outside waits for this container.
    #[cfg(target_os = "linux")]
    pub fn look_around(self: &Arc<Self>, waits: impl Fn(&str, &dyn Fn(IpAddr) -> bool) -> bool) {
        for project in self.all().into_iter().filter(|project| project.asleep.load(SeqCst)) {
            let own = |address| project.containers.iter().any(|c| c.addresses.iter().any(|(own, _)| *own == address));
            // If somebody is waking it already, and Docker cannot do it, threads would pile up here.
            let free = !matches!(project.turn.try_lock(), Err(std::sync::TryLockError::WouldBlock));
            if free && project.ours().any(|container| waits(&container.id, &own)) {
                let projects = self.clone();
                spawn(move || projects.touch(&project));
            }
        }
    }

    /// geckon is leaving: nobody falls asleep any more, and those who sleep wake up, or nobody would ever wake them. Returns
    /// all containers.
    #[cfg(target_os = "linux")]
    pub fn wake_all(self: &Arc<Self>) -> String {
        let all = self.all();
        lock(&self.leaving).extend(all.iter().flat_map(|project| &project.containers).map(|c| c.id.clone()));
        together(&all, |project| self.touch(project));
        all.iter().map(|project| project.ids()).collect::<Vec<_>>().join(" ")
    }

    /// Whose address inside Linux this is.
    fn owner(&self, address: IpAddr) -> Option<Arc<Project>> {
        let own = |project: &Arc<Project>| project.containers.iter().any(|c| c.addresses.iter().any(|(own, _)| *own == address));
        self.all().into_iter().find(own)
    }

    pub fn touch(self: &Arc<Self>, project: &Arc<Project>) {
        project.used.store(self.now(), SeqCst);
        if project.asleep.load(SeqCst) {
            let _turn = lock(&project.turn);
            if project.asleep.load(SeqCst) {
                let began = Instant::now();
                if !self.thaw(project) {
                    return;
                }
                let (name, took) = (&project.name, began.elapsed().as_millis());
                note(&format!("{name} woke up in {took} ms"));
                // Short sleep only wears out the disk, so we wait longer for the next one.
                let short = self.limit().is_some_and(|limit| project.rest() < limit / 10);
                project.restless.store(if short { (project.restless.load(SeqCst) + 1).min(6) } else { 0 }, SeqCst);
            }
        }
    }

    /// Before a Docker command it is not enough that the project is awake: Docker has to know about it.
    pub fn ready(self: &Arc<Self>, project: &Arc<Project>) {
        self.touch(project);
        self.inform(project);
    }

    /// Waits for all news of the last request. Otherwise it would wake a project put to sleep right after that request:
    /// the network sends the news up to two RETRY later (see src/net.rs).
    pub fn settle(&self, project: &Project) {
        sleep(Duration::from_millis(500).saturating_sub(self.past(&project.used)));
    }

    /// Puts to sleep on command. Returns false if the project was needed before it fell asleep.
    pub fn sleep(self: &Arc<Self>, project: &Arc<Project>) -> bool {
        self.sleep_unless_used(project, project.used.load(SeqCst), Duration::ZERO)
    }

    /// `used` is when the project was used, as seen by whoever decided to put it to sleep. The memory is moved out
    /// after `later`: maybe it will be needed right away.
    fn sleep_unless_used(self: &Arc<Self>, project: &Arc<Project>, used: u64, later: Duration) -> bool {
        let turn = lock(&project.turn);
        if project.asleep.load(SeqCst) {
            return true;
        }
        if full(&self.home).is_some() || !self.inform(project) || !self.remember(project) {
            return false; // Docker waits for the disk, is busy or no longer works
        }
        project.dozed.store(always().as_millis() as u64, SeqCst);
        // First the flag, then the pause: a use that comes at this moment will wait for its turn.
        project.asleep.store(true, SeqCst);
        let map = self.map.read().unwrap_or_else(PoisonError::into_inner);
        let ports: Vec<u16> = map.ports.iter().filter(|(_, owner)| Arc::ptr_eq(owner, project)).map(|(&port, _)| port).collect();
        drop(map);
        self.announce(true, project, &ports);
        *lock(&project.held) = ports;
        let leaving = lock(&self.leaving).iter().any(|id| project.containers.iter().any(|c| c.id == *id));
        // The project may be gone from the list: its containers have changed, and nobody would know that it is paused.
        let known = || self.all().iter().any(|p| Arc::ptr_eq(p, project));
        let wanted = || leaving || project.used.load(SeqCst) != used || !known();
        if wanted() || !self.each(project, "pause", 0) || wanted() {
            self.thaw(project);
            return false;
        }
        let _ = control(&self.home, &format!("guard {}", project.ids()));
        let slept = self.now();
        project.slept.store(slept, SeqCst);
        drop(turn);
        note(&format!("{} fell asleep", project.name));
        let (project, home) = (project.clone(), self.home.clone());
        spawn(move || {
            sleep(later);
            if project.asleep.load(SeqCst) && project.slept.load(SeqCst) == slept && tight(&home).is_none() {
                let _ = control(&home, &format!("reclaim {}", project.ids()));
            }
        });
        true
    }

    /// Wakes the containers. If it fails, the project stays asleep, and the next use will try again.
    fn thaw(self: &Arc<Self>, project: &Arc<Project>) -> bool {
        // For every container Docker runs a process and writes to the disk twice, seconds on a busy Mac.
        // So we thaw them ourselves and tell Docker right after. What the helper cannot do, Docker wakes.
        let wake = || self.helper.ask(&format!("wake {}\n", project.ids()), WAKE);
        let helped = wake();
        let ahead = matches!(helped, Ok(true));
        *lock(&project.behind) = ahead;
        let thawed = ahead || self.each(project, "unpause", 50);
        if thawed && matches!(helped, Ok(false)) {
            let _ = wake(); // now it only waits until the programs have come round
        }
        project.asleep.store(!thawed, SeqCst);
        if thawed {
            project.entered.fetch_add(self.past(&project.slept).as_millis() as u64, SeqCst);
            self.let_in(project);
        }
        self.woken(project);
        if ahead {
            let (projects, project) = (self.clone(), project.clone());
            spawn(move || {
                while !projects.inform(&project) {
                    sleep(Duration::from_secs(1))
                }
            });
        }
        if !thawed {
            note(&format!("could not wake {}", project.name));
        }
        thawed
    }

    /// Tells Docker that the containers work again. While it thinks they sleep, docker exec is refused and a new sleep
    /// fails, so those who need this call it directly and do not rely on the thread in thaw. True: Docker knows.
    pub fn inform(&self, project: &Project) -> bool {
        let mut behind = lock(&project.behind);
        if *behind && self.each(project, "unpause", 10) {
            *behind = false;
            self.woken(project); // only now has Docker begun to check their health
        }
        !*behind
    }

    /// The same about all of them at once: before an answer that shows who is paused. On a full Mac Docker waits for the
    /// disk itself, and an answer that takes a woken project for a paused one is better than none.
    pub fn inform_all(&self) {
        let knows = |project: &Arc<Project>| project.behind.try_lock().is_ok_and(|behind| !*behind);
        let news: Vec<_> = self.all().into_iter().filter(|project| !knows(project)).collect();
        if !news.is_empty() && full(&self.home).is_none() {
            news.iter().for_each(|project| _ = self.inform(project));
        }
    }

    fn woken(&self, project: &Project) {
        project.woke.store(self.now(), SeqCst);
        let longest = project.containers.iter().map(|c| c.healthy.load(SeqCst)).max().unwrap_or(0);
        self.recovering.fetch_max(self.now() + longest, SeqCst);
    }

    /// Hands over to a woken project those who connected while it slept.
    fn let_in(&self, project: &Project) {
        self.announce(false, project, &std::mem::take(&mut *lock(&project.held)));
    }

    fn announce(&self, asleep: bool, project: &Project, ports: &[u16]) {
        if let Some(herald) = self.herald.get() {
            herald(asleep, project, ports);
        }
    }

    /// Before sleep: we leave alone those that a person has already paused. Besides, after a pause Docker considers
    /// a container unhealthy until the next healthcheck has passed, so we remember who fell asleep healthy and when
    /// after waking up this check will be over.
    fn remember(&self, project: &Project) -> bool {
        for container in &project.containers {
            let Ok(info) = self.inspect(container) else { return false };
            container.by_hand.store(info["State"]["Paused"] == true, SeqCst);
            if info["State"]["Health"]["Status"] == "healthy" {
                let millis = |key: &str| {
                    info["Config"]["Healthcheck"][key].as_u64().filter(|&nanos| nanos > 0).map_or(CHECKUP, |nanos| nanos / 1_000_000)
                };
                container.healthy.store(millis("Interval") + millis("Timeout") + 5_000, SeqCst);
            } else if !self.rested(&container.id) {
                container.healthy.store(0, SeqCst);
            }
        }
        true
    }

    /// Are there containers whose health after sleep Docker does not know yet.
    pub fn recovering(&self) -> bool {
        self.now() < self.recovering.load(SeqCst)
    }

    /// Fell asleep healthy, woke up, and healthcheck has not confirmed it yet.
    pub fn rested(&self, id: &str) -> bool {
        self.rest(id).is_some()
    }

    /// For such a container: when it woke up and how many ms its healthcheck needs.
    fn rest(&self, id: &str) -> Option<(u64, u64)> {
        let projects = self.all();
        let (project, container) = projects.iter().find_map(|project| Some((project, project.containers.iter().find(|c| c.id == id)?)))?;
        let (woke, healthy) = (project.woke.load(SeqCst), container.healthy.load(SeqCst));
        (self.now().saturating_sub(woke) < healthy).then_some((woke, healthy))
    }

    /// geckon debug is being opened in a container. First the record, then the wake-up, or it could fall asleep between.
    pub fn debug(self: &Arc<Self>, id: &str) -> Debugged {
        lock(&self.debugged).push(id.into());
        let open = Debugged(self.clone(), id.into());
        if let Some(project) = self.find(id) {
            self.touch(&project);
        }
        open
    }

    /// Makes src/ports.rs look at everything anew, as after a restart of dockerd: the https settings have changed.
    pub fn refresh(&self) -> String {
        if let Some(events) = &*lock(&self.events) {
            let _ = events.shutdown(Shutdown::Both);
        }
        String::new()
    }

    /// Does something with all containers of the project at once. What has failed is repeated up to `more` times.
    fn each(&self, project: &Project, action: &str, more: u32) -> bool {
        let done = together(&project.ours().collect::<Vec<_>>(), |container| {
            let path = format!("/containers/{}/{action}", container.id);
            let done = || http::open(&self.home.vm_docker(), "POST", &path, "").is_ok();
            // Nobody would ever wake a container forgotten on pause, so we give up only if we know for
            // sure that it is not paused or is already removed. No answer means that we do not know.
            let frozen = || {
                self.inspect(container).map_or_else(|error| !error.to_string().contains(" 404 "), |info| info["State"]["Paused"] == true)
            };
            done()
                || (0..more).any(|_| {
                    !frozen() || {
                        sleep(Duration::from_millis(100));
                        done()
                    }
                })
        });
        done.iter().all(|done| *done == Some(true))
    }

    fn inspect(&self, container: &Container) -> Result<Value> {
        http::json(&self.home.vm_docker(), &format!("/containers/{}/json", container.id))
    }
}

/// An open geckon debug. While it is there, the project does not fall asleep.
pub struct Debugged(Arc<Projects>, String);

impl Drop for Debugged {
    fn drop(&mut self) {
        let mut open = lock(&self.0.debugged);
        if let Some(at) = open.iter().position(|id| *id == self.1) {
            open.swap_remove(at);
        }
        drop(open);
        // The time to sleep is counted from this minute.
        if let Some(project) = self.0.find(&self.1) {
            self.0.touch(&project);
        }
    }
}

/// Like Docker itself, compares names first: every 256th id begins with "db".
fn container<'a>(all: &'a [Arc<Project>], name: &str) -> Option<(&'a Arc<Project>, &'a Container)> {
    let each = || all.iter().flat_map(|project| project.containers.iter().map(move |c| (project, c)));
    each().find(|(_, c)| c.name == name).or_else(|| each().find(|(_, c)| c.id.starts_with(name)))
}
