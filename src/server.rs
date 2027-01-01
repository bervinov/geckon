//! geckon for a server: puts idle Docker projects to sleep and wakes them by the first request.
//!
//! The same rules as on the Mac and no virtual machine: the server is Linux itself. Docker stays the one that is there, geckon
//! only asks it to pause and to go on. The files in src/server do what on the Mac Linux inside the virtual machine does.

// Common with the Mac, see src/main.rs. A server does not need all of it.
#[allow(dead_code)]
mod carry;
#[allow(dead_code)]
mod der;
mod docker;
#[allow(dead_code)]
mod http;
mod idle;
#[allow(dead_code)]
mod projects;
#[allow(dead_code)]
mod running;
mod settings;
#[allow(dead_code)]
mod sites;
#[allow(dead_code)]
mod talk;
mod text;
#[allow(dead_code)]
mod threads;

// Their namesakes in src are for the Mac.
#[path = "server/clock.rs"]
mod clock;
#[path = "server/helper.rs"]
mod helper;
#[path = "server/home.rs"]
mod home;
#[path = "server/net.rs"]
mod net;
#[path = "server/shortcuts.rs"]
mod shortcuts;
#[path = "server/socket.rs"]
mod socket;
#[path = "server/system.rs"]
mod system;

// Only here.
#[path = "server/acme.rs"]
mod acme;
#[path = "server/certificates.rs"]
mod certificates;
#[path = "server/cgroup.rs"]
mod cgroup;
#[path = "server/connections.rs"]
mod connections;
#[path = "server/daemon.rs"]
mod daemon;
#[path = "server/fill.rs"]
mod fill;
#[path = "server/intake.rs"]
mod intake;
#[path = "server/knock.rs"]
mod knock;
#[path = "server/process.rs"]
mod process;
#[path = "server/secure.rs"]
mod secure;
#[path = "server/visits.rs"]
mod visits;
#[path = "server/web.rs"]
mod web;

use std::{
    error::Error,
    io::{ErrorKind, Read},
    process::exit,
    time::Duration,
};

use home::Home;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

const HELP: &str = "geckon puts idle Docker projects of this server to sleep and wakes them by the first request

geckon status           who is asleep, and why the others are not, --json for programs
geckon sleep PROJECT    put a project to sleep now
geckon wake PROJECT     wake it up
geckon https SITE       ask for a certificate now, without waiting for the next try
geckon daemon           the service itself: it works until it is stopped, and then wakes everyone
geckon version          show the version";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = Home::open().and_then(|home| match args[..] {
        ["daemon"] => daemon::run(&home),
        ["status"] => command(&home, "status"),
        ["status", "--json"] => command(&home, "status/json"),
        [action @ ("sleep" | "wake" | "https"), project] => command(&home, &format!("{action}/{project}")),
        ["version" | "--version" | "-V"] => {
            println!("geckon {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        [] | ["help" | "--help" | "-h"] => {
            println!("{HELP}");
            Ok(())
        }
        _ => {
            eprintln!("{HELP}");
            exit(2);
        }
    });
    if let Err(error) = result {
        eprintln!("geckon: {error}");
        exit(1);
    }
}

/// Asks the service and prints its answer.
fn command(home: &Home, command: &str) -> Result {
    let path = format!("/geckon/{command}");
    let answer = http::wait(&home.docker(), "POST", &path, "", Duration::from_secs(60)).map_err(|error| {
        match error.downcast_ref::<std::io::Error>().map(std::io::Error::kind) {
            Some(ErrorKind::PermissionDenied) => "only those who may use Docker can do this. Add sudo before the command".into(),
            Some(ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
                "geckon is not running. Start it: systemctl start docker geckon".into()
            }
            // It closes the connection while there is no Docker (see src/docker.rs).
            Some(_) => "Docker does not answer. geckon goes on as soon as it is back, look at it: systemctl status docker".into(),
            None => error,
        }
    });
    let mut text = String::new();
    answer?.read_to_string(&mut text)?;
    println!("{}", text.trim_end());
    Ok(())
}
