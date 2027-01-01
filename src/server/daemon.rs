//! The service: follows the containers of Docker, puts projects to sleep and wakes them.

use std::{
    fs,
    io::BufRead,
    mem::take,
    sync::Arc,
    thread::{self, sleep},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::{
    Result,
    certificates::{self, Certificates},
    cgroup::Group,
    docker,
    fill::{self, fill},
    helper,
    home::Home,
    http::{self, each, encode},
    intake::Intake,
    knock,
    projects::{Projects, container_name},
    running::Running,
    settings,
    system::{check, keep_less, tight},
    text::note,
    threads::{lock, spawn},
    visits,
};

/// The mark on a container that we have put to sleep.
const ASLEEP: &str = "asleep";
/// How long after the last event we check the full list. Docker reports docker network connect before it records it itself.
const CHECK: Duration = Duration::from_secs(1);
/// After how long to try again: a port that another program holds, a container that Docker could not wake.
const RETRY: Duration = Duration::from_secs(5);

pub fn run(home: &Home) -> Result {
    check(home)?;
    home.create()?;
    let lock_file = home.lock()?;
    if lock_file.try_lock().is_err() {
        return Err("it is already running".into());
    }
    let signals = hold_signals();
    let _ = fs::write("/proc/self/oom_score_adj", "-900"); // who would wake the projects?
    raise_limit();
    keep_less();
    recover(home)?;

    let projects = Arc::new(Projects::new(home.clone()));
    let _ = projects.herald.set(Box::new(|asleep, project, _| {
        for group in project.ids().split(' ').filter_map(Group::find) {
            if asleep { group.mark(ASLEEP, "1") } else { group.unmark(ASLEEP) }
        }
        if asleep {
            visits::dismiss(&project.addresses());
        }
    }));
    let certificates = Arc::new(Certificates::new(home));
    let intake = Arc::new(Intake::new(home, projects.clone(), certificates.clone()));
    let (settings, sites, socket) = (home.clone(), intake.clone(), home.docker());
    let _ = fs::remove_file(&socket);
    docker::serve(home, projects.clone(), move || head(&settings, &sites))
        .and_then(|()| home.admit())
        .map_err(|error| format!("cannot listen on {}: {error}", socket.display()))?;

    if certificates.off().is_none() {
        let _ = certificates::OURS.set(certificates.clone());
        let (own, sites) = (projects.clone(), intake.clone());
        thread::spawn(move || certificates.work(|| *lock(&own.links) = sites.json()));
    }
    // An error means that Docker is restarting.
    let (own, docker) = (projects.clone(), home.clone());
    again(move || follow(&docker, &own, &intake));
    let (own, docker) = (projects.clone(), home.clone());
    again(move || hear_stops(&docker, &own));
    let own = projects.clone();
    spawn(move || own.watch_idle());
    let own = projects.clone();
    spawn(move || knock::watch(&own));
    settings::ignored(home).iter().for_each(|line| note(line));
    note("running");

    wait(&signals);
    // If Docker is gone already, systemd starts it again only after we have ended, and the next geckon wakes them.
    if http::wait(&home.vm_docker(), "GET", "/_ping", "", Duration::from_secs(3)).is_ok() {
        note("leaving, waking everyone");
        helper::leave(&projects.wake_all());
    }
    fill::leave();
    let _ = fs::remove_file(home.docker());
    Ok(())
}

/// Does this in a thread of its own, and begins anew whenever it ends.
fn again(work: impl Fn() -> Result + Send + 'static) {
    spawn(move || {
        loop {
            let _ = work();
            sleep(Duration::from_millis(500));
        }
    });
}

/// A geckon that was killed could leave containers asleep, and nobody would wake them. Those paused by a person have no mark.
fn recover(home: &Home) -> Result {
    fill::mend();
    for container in each(&http::json(&home.vm_docker(), "/containers/json")?) {
        let id = container["Id"].as_str().unwrap_or_default();
        let Some(group) = Group::find(id) else { continue };
        helper::mend(&group);
        if group.marked(ASLEEP).is_none() {
            continue;
        }
        let (docker, path) = (home.vm_docker(), format!("/containers/{id}/unpause"));
        let wake = move || http::open(&docker, "POST", &path, "").map(drop);
        if container["State"] == "paused"
            && let Err(error) = wake()
        {
            note(&format!("could not wake {}: {error}", container_name(container)));
            // The others must not wait for this one.
            spawn(move || {
                while group.frozen() {
                    sleep(RETRY);
                    let _ = wake();
                }
                group.unmark(ASLEEP);
            });
            continue;
        }
        group.unmark(ASLEEP);
    }
    Ok(())
}

/// Keeps the projects and the sites in line with the containers.
fn follow(home: &Home, projects: &Arc<Projects>, intake: &Arc<Intake>) -> Result {
    let mut running = Running::new(home.vm_docker(), true)?;
    let (mut last, mut checked) = (Instant::now(), false);
    loop {
        let shown = |one: &&Value| !matches!(one["State"].as_str(), Some("created" | "exited" | "removing" | "dead"));
        projects.update(&each(&running.list).filter(shown).cloned().collect());
        let taken = intake.update(&running.list);
        *lock(&projects.links) = intake.json();
        loop {
            let limit = if checked { taken.then_some(RETRY) } else { Some(CHECK) };
            if running.wait(limit)? {
                (last, checked) = (Instant::now(), false);
                break;
            }
            if !checked && last.elapsed() >= CHECK {
                running.renew()?;
                checked = true;
                break;
            }
            if checked {
                break; // the port may have become free
            }
        }
    }
}

/// Docker resumes a paused container itself to stop it, and then waits for ten seconds. Whatever stops it past our socket, we
/// hurry to bring its memory back from swap: a database may have something to save. We wake the rest of its project too: a site
/// may need its database to finish.
fn hear_stops(home: &Home, projects: &Arc<Projects>) -> Result {
    let filter = json!({ "type": ["container"], "event": ["kill"] });
    let mut events = http::open(&home.vm_docker(), "GET", &format!("/events?filters={}", encode(&filter.to_string())), "")?;
    events.get_ref().set_read_timeout(None)?; // hours may pass between two stops
    let mut line = String::new();
    while events.read_line(&mut line)? > 0 {
        let event: Value = serde_json::from_str(&take(&mut line))?;
        // SIGHUP, SIGUSR1 and SIGUSR2 ask programs to read their settings or logs anew, nobody ends because of them.
        if matches!(event["Actor"]["Attributes"]["signal"].as_str(), Some("1" | "10" | "12")) {
            continue;
        }
        let id = event["Actor"]["ID"].as_str().unwrap_or_default();
        if let Some(group) = Group::find(id) {
            spawn(move || fill(&group));
        }
        if let Some(project) = projects.find(id).filter(|_| !id.is_empty()) {
            let projects = projects.clone();
            spawn(move || projects.touch(&project));
        }
    }
    Ok(())
}

/// What `geckon status` says before the projects.
fn head(home: &Home, intake: &Intake) -> String {
    let mut text = "geckon  running\n".to_string();
    if let Some(why) = tight(home) {
        text += &format!("memory  of sleeping projects stays where it is: {why}\n");
    }
    settings::ignored(home).iter().for_each(|line| text += &format!("{line}\n"));
    text + &intake.report()
}

/// The signals that ask to leave. From now on they wait until `wait` takes them, in all threads.
fn hold_signals() -> libc::sigset_t {
    // SAFETY: a set of numbers, sigemptyset makes it valid, and the others only add to it.
    unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        [libc::SIGTERM, libc::SIGINT, libc::SIGHUP].iter().for_each(|&signal| _ = libc::sigaddset(&mut set, signal));
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        set
    }
}

fn wait(signals: &libc::sigset_t) {
    let mut signal = 0;
    // SAFETY: the set is valid, and the number goes into `signal`.
    while unsafe { libc::sigwait(signals, &mut signal) } != 0 {}
}

/// Every visitor takes four files, and by default Linux gives a program only a thousand.
fn raise_limit() {
    let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: Linux writes into `limit` and then reads it.
    unsafe {
        libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit);
        limit.rlim_cur = limit.rlim_max;
        libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
    }
}
