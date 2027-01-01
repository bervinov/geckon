// In tests, unsafe fakes the answers of macOS and the virtual machine, there is no need to explain each one.
#![cfg_attr(test, allow(clippy::undocumented_unsafe_blocks))]

// Common.
mod carry;
mod der;
mod home;
mod memory;
mod socket;
mod text;
mod threads;

// The service, `geckon daemon`: the Docker socket, ports of the Mac, the sleep of projects.
mod clock;
mod daemon;
mod docker;
mod helper;
mod http;
mod https;
mod idle;
mod lan;
mod list;
mod listen;
mod logs;
mod names;
mod ports;
mod pressure;
mod projects;
mod running;
mod shortcuts;
mod sites;
mod stats;
mod talk;

// The virtual machine, `geckon vm`: Linux and everything that is "hardware" to it.
mod apple;
mod disk;
mod dns;
mod folders;
mod intel;
mod net;
mod proxy;
mod roots;
mod share;
mod vm;
mod witness;

// Commands in the terminal.
mod autostart;
mod bundle;
mod client;
mod context;
mod debug;
mod import;
mod settings;
mod shell;
mod status;
mod system;
mod uninstall;
mod update;
mod usage;

use std::{
    error::Error,
    io::Read,
    path::PathBuf,
    process::exit,
    thread::sleep,
    time::{Duration, Instant},
};

use home::Home;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const HELP: &str = "geckon runs Docker containers on your Mac

geckon start            turn it on
geckon stop             turn it off and free the memory
geckon status           memory, CPU, ports and projects, --json for programs
geckon sleep PROJECT    put a project to sleep now
geckon wake PROJECT     wake it up
geckon debug CONTAINER  a shell with tools inside any container, or one command
geckon autostart on|off start at login
geckon https on|off     https://NAME.localhost for the sites of containers
geckon use              point the docker command to geckon in every window
geckon use off          point it back to where it was
geckon import [FROM]    copy images and volumes from another Docker, --list only shows them
geckon update           download the latest Docker now, the next start switches to it
geckon uninstall        remove geckon from this Mac
geckon version          show the version

To begin: geckon start, then geckon use";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    // In `geckon status | head -1` the command ends silently, as other programs do.
    // This does not harm sockets: on macOS std opens them with SO_NOSIGPIPE.
    if !matches!(args[..], ["daemon"] | ["vm", ..]) {
        // SAFETY: there are no threads yet, and we set no handler of our own.
        unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    }
    if matches!(args[..], ["version" | "--version" | "-V"]) {
        return println!("geckon {}", env!("CARGO_PKG_VERSION"));
    }
    let result = Home::open().and_then(|home| match args[..] {
        // The geckon folder and the docker settings would belong to root, and nothing would work without sudo any more.
        // SAFETY: only returns a number.
        _ if unsafe { libc::geteuid() } == 0 => Err("run geckon as yourself, without sudo".into()),
        ["start"] => {
            let first = !home.disk().exists();
            start(&home)?;
            context::hint(&home);
            if first {
                import::suggest(&home);
            }
            Ok(())
        }
        ["stop"] => stop(&home),
        ["status"] => status(&home),
        ["status", "--json"] => {
            println!("{}", status::json(&home));
            if home.running() { Ok(()) } else { exit(1) }
        }
        [action @ ("sleep" | "wake"), project] => command(&home, &format!("{action}/{project}")),
        ["debug", name, ref command @ ..] => ready(&home).and_then(|()| exit(debug::run(&home, name, command)?)),
        ["autostart", "on"] => autostart::enable(&home),
        ["autostart", "off"] => autostart::disable(&home),
        ["https", "on"] => https::on(&home),
        ["https", "off"] => https::off(&home),
        ["use"] => context::on(&home, false),
        ["use", "--path"] => context::on(&home, true),
        ["use", "off"] => context::off(&home),
        ["import", ref rest @ ..] => import::run(&home, rest),
        ["update"] => update::run(&home, "asked"),
        ["update", docker] if docker.parse::<u32>().is_ok() => update::run(&home, docker),
        ["uninstall"] => uninstall::run(&home),
        // Internal commands: the background process and the virtual machine itself.
        ["daemon"] => daemon::run(&home),
        ["vm", disk, mode] => vm::run(&home::guest()?, &home, &PathBuf::from(disk), mode == "setup"),
        _ => {
            if matches!(args[..], [] | ["help" | "--help" | "-h"]) {
                println!("{HELP}");
                return Ok(());
            }
            eprintln!("{HELP}");
            exit(2);
        }
    });
    if let Err(error) = result {
        eprintln!("geckon: {error}");
        exit(1);
    }
}

fn start(home: &Home) -> Result {
    if docker_ready(home) {
        home.link_ssh_agent();
        println!("geckon is already running");
        return Ok(());
    }
    if home.running() && home.attended() {
        println!("geckon is already starting, waiting for it");
    }
    let (begin, mut daemon) = (Instant::now(), None::<std::process::Child>);
    let (mut stage, mut since, mut told) = ((false, 0), begin, false);
    let mut attended = begin;
    while !docker_ready(home) {
        if !home.running() || home.attended() {
            attended = Instant::now();
        }
        if home.running() {
            // Another process may be starting it: a second start nearby or the first start in a closed window.
            // It writes its number a little later than it takes the lock.
            if attended.elapsed() > Duration::from_secs(2) && home.orphaned() {
                return Err(unattended());
            }
        } else if let Some(child) = &mut daemon {
            if let Some(status) = child.try_wait()?
                && !home.running()
            {
                // A killed process has no time to write down the reason, and the last line of the log would be about
                // something else. And if the Mac is out of space, that is what matters, not where Linux has stumbled.
                let reason = home.refused().unwrap_or_else(|| match status.code() {
                    Some(_) => home.last_message("geckon: ").unwrap_or_default(),
                    None => "the background process was killed".to_string(),
                });
                let log = home.log();
                let log = log.display();
                return Err(format!("could not start: {reason}\nLog: {log}").into());
            }
        } else {
            bundle::follow(home);
            system::check(home)?;
            home.create()?;
            home.link_ssh_agent();
            daemon = Some(daemon::spawn(home)?);
            if !home.disk().exists() {
                println!("First start: downloading Docker Engine and Linux packages, usually under a minute...");
            }
        }
        // While the disk of the first start grows, this is not a hang but a slow connection.
        let now = (home.disk().exists(), home.prepared());
        if now != stage {
            (stage, since) = (now, Instant::now());
        }
        if since.elapsed() > Duration::from_secs(5) {
            // The background process erases the log of the last start, so we do not look there without it.
            if let Some(trouble) = home.refused().filter(|_| home.running()) {
                return Err(trouble.into());
            }
            // dockerd starts containers with restart: always before it begins to answer.
            if stage.0 && !told {
                println!("Docker is still starting, many containers take longer...");
                told = true;
            }
        }
        if since.elapsed() > Duration::from_secs(120) {
            let log = home.log();
            let log = log.display();
            return Err(if stage.0 {
                format!("Docker has not answered for 2 minutes. geckon keeps starting it, see geckon status\nLog: {log}")
            } else {
                format!("the download has been stuck for 2 minutes. Check the internet connection, VPN and proxy. geckon keeps trying\nLog: {log}")
            }.into());
        }
        sleep(Duration::from_millis(50));
    }
    let seconds = begin.elapsed().as_secs_f32();
    println!("geckon is running, started in {seconds:.1} s");
    for news in [home.disk_trouble(), update::news(home)].into_iter().flatten().chain(settings::ignored(home)) {
        println!("{news}");
    }
    Ok(())
}

fn stop(home: &Home) -> Result {
    if !home.running() {
        println!("geckon is not running");
        return Ok(());
    }
    let begin = Instant::now();
    update::leaving(home); // the new Docker may have just failed, then Linux will start again
    // Linux answers how much longer it may shut down and whom it waits for. If it has hung, 45 seconds are enough.
    let (mut limit, mut shown, poweroff) = (Duration::ZERO, String::new(), projects::poweroff(home));
    // Without space on the Mac nobody can save anything, and Linux would wait for some for ever. This is the time to free it.
    const PATIENCE: Duration = Duration::from_secs(20);
    let mut full = None;
    while home.running() {
        // While the first start prepares the disk there is nothing to lose, and Linux cannot shut down on request yet.
        let preparing = !home.disk().exists();
        match system::full(home).filter(|_| !preparing) {
            Some(reason) if full.is_none() => {
                let seconds = PATIENCE.as_secs();
                eprintln!("geckon: {reason}. If the Mac stays full, Linux is turned off in {seconds} s, as by a power cut");
                full = Some(Instant::now());
            }
            Some(_) => {}
            None => full = None,
        }
        let late = begin.elapsed() > limit + Duration::from_secs(45);
        if preparing || full.map_or(late, |since| since.elapsed() > PATIENCE) {
            if !preparing {
                eprintln!("geckon: Linux did not shut down by itself, killing it");
            }
            home.kill_vm();
            let killed = Instant::now();
            while home.running() {
                // While the process is alive the disk must not be touched, and uninstall deletes it.
                if killed.elapsed() > Duration::from_secs(10) {
                    return Err("could not turn it off, its process does not end".into());
                }
                sleep(Duration::from_millis(50));
            }
            break;
        }
        // On a full Mac Linux may be unable even to answer.
        let wait = Duration::from_secs(if full.is_some() { 5 } else { 60 });
        let answer = helper::control_within(home, &poweroff, wait).unwrap_or_default();
        if let Some((left, names)) = answer.split_once('\n') {
            limit = limit.max(begin.elapsed() + Duration::from_secs(left.parse().unwrap_or(0)));
            let names: Vec<String> = names
                .lines()
                .map(|name| match name.strip_prefix('*') {
                    Some(name) => format!("{name} (asleep)"), // woken when there is enough memory
                    None => name.to_string(),
                })
                .collect();
            let names = names.join(", ");
            if begin.elapsed() > Duration::from_secs(3) && !names.is_empty() && names != shown {
                println!("waiting for {names} to stop");
                shown = names;
            }
        }
        for _ in 0..20 {
            if !home.running() {
                break;
            }
            sleep(Duration::from_millis(50));
        }
    }
    let seconds = begin.elapsed().as_secs_f32();
    println!("geckon is off, it took {seconds:.1} s");
    Ok(())
}

fn status(home: &Home) -> Result {
    if !home.running() {
        println!("geckon is not running");
        exit(1);
    }
    let (_, before) = status::spent(home);
    let begin = Instant::now();
    sleep(Duration::from_millis(500));
    let (memory, after) = status::spent(home);
    let cpu = after.saturating_sub(before).as_secs_f64() / begin.elapsed().as_secs_f64();

    let ready = docker_ready(home);
    println!(
        "geckon  {}",
        if ready {
            "running".to_string()
        } else if home.disk().exists() {
            "docker does not answer".to_string()
        } else {
            "preparing the first start".to_string()
        }
    );
    println!("memory  {} MB", memory >> 20);
    println!("CPU     {:.1}%", cpu * 100.0);
    println!("docker  unix://{}", home.docker().display());
    if let Some(versions) = ready.then(|| update::versions(home)).flatten() {
        println!("engine  {versions}");
    }
    for news in [home.disk_trouble(), home.engine_trouble(), witness::trouble(home), update::news(home)]
        .into_iter()
        .flatten()
        .chain(settings::ignored(home))
    {
        println!("{news}");
    }
    // While Docker is starting there is nobody to ask. If the background process was killed, command says what to do.
    if ready || home.orphaned() { command(home, "status") } else { Ok(()) }
}

/// Asks the background process and prints its answer.
fn command(home: &Home, command: &str) -> Result {
    ready(home)?;
    let mut answer = String::new();
    // On a busy Mac a big project does not fall asleep or wake up in an instant.
    http::wait(&home.docker(), "POST", &format!("/geckon/{command}"), "", Duration::from_secs(60))?.read_to_string(&mut answer)?;
    print!("{answer}");
    Ok(())
}

/// If Docker does not answer, tells why and what to do.
fn ready(home: &Home) -> Result {
    if !home.running() {
        return Err("it is not running, start it: geckon start".into());
    }
    if home.orphaned() {
        return Err(unattended());
    }
    if !docker_ready(home) {
        return Err("Docker does not answer, see geckon status".into());
    }
    Ok(())
}

/// The background process was killed, and the virtual machine is still there.
fn unattended() -> Box<dyn Error> {
    "it is running, but Docker does not answer. Run geckon stop, then geckon start".into()
}

/// The socket appears before dockerd, so we check for a real answer.
fn docker_ready(home: &Home) -> bool {
    let ping = || -> Result<String> {
        let mut answer = String::new();
        http::open(&home.docker(), "GET", "/_ping", "")?.read_to_string(&mut answer)?;
        Ok(answer)
    };
    // After a crash the socket is left without an owner, and http::connect would knock on it for 5 seconds.
    home.running() && home.attended() && ping().is_ok_and(|answer| answer == "OK")
}
