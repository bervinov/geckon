//! Clients that come to a project past our port: to a published port, from another web server here, from another project.
//!
//! Docker opens those ports itself, so we cannot hold such a client as on the Mac. We need not: Linux accepts the connection
//! for the frozen program, and the program answers when it wakes up. We only have to learn that somebody has come.

use std::{
    net::IpAddr,
    sync::{Arc, Mutex},
    thread::sleep,
    time::Duration,
};

use crate::{
    connections::{Conntrack, waits},
    projects::Projects,
    text::note,
    threads::{lock, spawn, try_spawn},
    visits,
};

/// How often we look into sleeping projects ourselves: Linux does not tell about data on an old connection, and it may lose
/// some news in a rush. This is how long a client waits then.
const PERIOD: Duration = Duration::from_secs(1);

pub fn watch(projects: &Arc<Projects>) {
    let news = projects.clone();
    spawn(move || {
        let mut told = false;
        loop {
            let Err(error) = listen(&news);
            // There was more news than the socket could hold. We look at everyone and go on.
            if error.raw_os_error() == Some(libc::ENOBUFS) {
                news.look_around(waits);
                continue;
            }
            if !told {
                note(&format!(
                    "Linux does not report new connections: {error}. A client of a sleeping project waits up to a second longer"
                ));
                told = true;
            }
            sleep(Duration::from_secs(60));
        }
    });
    loop {
        sleep(PERIOD);
        projects.look_around(waits);
        visits::tidy();
    }
}

/// Waits for news about new connections.
fn listen(projects: &Arc<Projects>) -> std::io::Result<std::convert::Infallible> {
    let mut news = Conntrack::open(1)?;
    loop {
        news.next(&mut |track| {
            let to = track.to.ip();
            if track.tcp && projects.visit(track.from.ip(), to) {
                wake(projects, to);
            }
        })?;
    }
}

/// The others must not wait until this one wakes. Thousands may come meanwhile, one thread is enough for all of them.
fn wake(projects: &Arc<Projects>, address: IpAddr) {
    static CALLED: Mutex<Vec<IpAddr>> = Mutex::new(Vec::new());
    let done = move || lock(&CALLED).retain(|one| *one != address);
    let mut called = lock(&CALLED);
    if !called.contains(&address) {
        called.push(address);
        drop(called);
        let projects = projects.clone();
        let begun = try_spawn(move || {
            projects.touch_address(address);
            done();
        });
        if begun.is_err() {
            done();
        }
    }
}
