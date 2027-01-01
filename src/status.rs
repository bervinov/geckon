//! `geckon status --json`: the same as geckon status, but for programs. geckon.app (the folder app) lives on this answer.
//!
//! One line of JSON. When geckon is off, the exit code is 1, as without the option, but the answer is still there.
//!
//! - `state`: off; preparing, the first start is downloading Docker; starting, Docker does not answer yet, or any more;
//!   running; lost, the background process was killed, geckon stop and geckon start help
//! - `version` of what is running, after an update this may still be the previous one; `docker`, the path of the Docker socket;
//!   `autostart`, whether it starts at login; `sleep_after`, after how many seconds without requests to fall asleep, 0 is only
//!   by hand
//! - `fresh`: there has been no first start yet; `used`: the docker command works with geckon, see geckon use
//! - `memory`: the memory of both processes in bytes, as in Activity Monitor
//! - `cpu_ms`: how much CPU time they have used since the start; `at_ms`: what time it was. Two answers give the load:
//!   the difference of `cpu_ms` divided by the difference of `at_ms` is a share of one core. The same for containers
//! - `prepared`: how many bytes the disk of the first start takes already, null at other times
//! - `troubles`: what is wrong with the disk, Docker, the https certificate, the settings and the macOS service that
//!   tells about edited files, and what to do, as ready phrases
//! - `sites_trouble`: why *.localhost addresses do not work, null if they do or are not needed
//! - `projects`: running projects, and Docker knows the stopped ones (`docker ps -a`). Each has:
//!   - `name`, as in geckon status, and `compose`: whether it is a Compose project or a single container
//!   - `asleep_for`: how many seconds it has been asleep, null if it is not
//!   - `sleeps_in`: in how many seconds it falls asleep if nobody uses it; `stays_awake`: why it does not. Both null:
//!     it is asleep, or goes to sleep only by hand
//!   - `containers`: `id`, `name`, `memory` in bytes without the file cache, `on_disk`: how much memory is on the disk
//!     while the project sleeps, `cpu_ms`, `sites`: *.localhost addresses
//!   - `containers[].ports`: `port` on the Mac, `inner` in the container, `type` tcp or udp, `url` if it looks like
//!     a site, `trouble`: why the port is not open
//!
//! Fields may be added, and the present ones do not change. This question does not wake projects.

use std::{
    io::Read,
    time::{Duration, SystemTime},
};

use serde_json::{Value, json};

use crate::{Result, autostart, context, docker_ready, home::Home, http, https, settings, usage, witness};

/// Memory and CPU time of the background process and the virtual machine together.
pub fn spent(home: &Home) -> (u64, Duration) {
    home.pids().iter().filter_map(|&pid| usage::of(pid)).fold((0, Duration::ZERO), |sum, one| (sum.0 + one.0, sum.1 + one.1))
}

pub fn json(home: &Home) -> Value {
    let state = match () {
        _ if !home.running() => "off",
        _ if docker_ready(home) => "running",
        _ if home.orphaned() => "lost",
        _ if home.disk().exists() => "starting",
        _ => "preparing",
    };
    let on = state != "off"; // the numbers of processes and the log stay from the last run too
    let (memory, cpu) = if on { spent(home) } else { Default::default() };
    let mut troubles = if on { warnings(home) } else { Vec::new() };
    let mut answer = json!({
        "version": env!("CARGO_PKG_VERSION"), "state": state, "docker": home.docker(),
        "fresh": !home.disk().exists(), "used": context::used(),
        "autostart": autostart::enabled(home), "sleep_after": home.sleep_after(),
        "memory": memory, "cpu_ms": cpu.as_millis() as u64,
        "at_ms": SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis() as u64,
        "prepared": (state == "preparing").then(|| home.prepared() * 512),
        "sites_trouble": null, "projects": [],
    });
    if state == "running" {
        match projects(home) {
            Ok(Value::Object(known)) => answer.as_object_mut().into_iter().for_each(|answer| answer.extend(known.clone())),
            Ok(_) => {}
            Err(error) => troubles.push(error.to_string()),
        }
    }
    answer["troubles"] = json!(troubles);
    answer
}

/// What the ordinary geckon status warns about too.
fn warnings(home: &Home) -> Vec<String> {
    let certificate = https::trouble(home).map(|line| line.trim_start_matches("https").trim().into()); // a row of a table there
    let known = [home.disk_trouble(), home.engine_trouble(), witness::trouble(home), certificate];
    known.into_iter().flatten().chain(settings::ignored(home)).collect()
}

/// What the background process knows (see json in src/projects/report.rs).
fn projects(home: &Home) -> Result<Value> {
    let mut text = String::new();
    http::wait(&home.docker(), "POST", "/geckon/status/json", "", Duration::from_secs(10))?.read_to_string(&mut text)?;
    // After an update of geckon the background process is still the old one and answers in plain text.
    Ok(serde_json::from_str(&text).map_err(|_| "the previous version is still running, turn geckon off and on again")?)
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::Write,
        os::unix::net::UnixListener,
        process::Command,
        sync::atomic::{AtomicBool, Ordering::SeqCst},
        thread,
    };

    use super::*;

    #[test]
    fn the_answer_is_whole_whatever_the_state() {
        let home = Home(std::env::temp_dir().join(format!("geckon-json-{}", std::process::id())));
        home.create().unwrap();
        fs::write(home.log(), "geckon-disk: the disk has errors\n").unwrap();
        let off = json(&home);
        assert_eq!(
            (&off["state"], &off["memory"], &off["sleep_after"], &off["autostart"]),
            (&json!("off"), &json!(0), &json!(home.sleep_after()), &json!(false))
        );
        assert_eq!((&off["troubles"], &off["projects"]), (&json!([]), &json!([])), "the log of the last run says nothing any more");

        // The background process and the virtual machine hold the lock, the number of the background one is ours.
        let lock = fs::File::create(home.0.join("geckon.lock")).unwrap();
        lock.lock().unwrap();
        fs::write(home.0.join("pids"), std::process::id().to_string()).unwrap();
        fs::write(home.new_disk(), vec![1; 100_000]).unwrap();
        let first = json(&home);
        assert_eq!((&first["state"], &first["troubles"]), (&json!("preparing"), &json!(["the disk has errors"])));
        assert!(first["prepared"].as_u64().unwrap() >= 100_000 && first["memory"].as_u64().unwrap() > 1 << 20, "{first}");
        fs::write(home.disk(), "").unwrap();
        assert_eq!((&json(&home)["state"], &json(&home)["prepared"]), (&json!("starting"), &Value::Null));

        static OLD: AtomicBool = AtomicBool::new(false);
        let docker = UnixListener::bind(home.docker()).unwrap();
        thread::spawn(move || {
            for mut client in docker.incoming().flatten() {
                let mut request = [0; 1024];
                let length = client.read(&mut request).unwrap();
                let ping = String::from_utf8_lossy(&request[..length]).contains("/_ping");
                let known = if OLD.load(SeqCst) {
                    "project  shop - running\n"
                } else {
                    r#"{"projects": [{"name": "shop"}], "sites_trouble": "the port is taken"}"#
                };
                let body = if ping { "OK" } else { known };
                let _ = write!(client, "HTTP/1.0 200 OK\r\n\r\n{body}");
            }
        });
        let ready = json(&home);
        assert_eq!(
            (&ready["state"], &ready["projects"][0]["name"], &ready["sites_trouble"]),
            (&json!("running"), &json!("shop"), &json!("the port is taken"))
        );
        assert_eq!(ready["troubles"], json!(["the disk has errors"]), "the answer of the background process does not wipe out the rest");
        OLD.store(true, SeqCst);
        let updated = json(&home);
        assert_eq!((&updated["state"], &updated["projects"]), (&json!("running"), &json!([])));
        assert!(updated["troubles"][1].as_str().unwrap().contains("geckon"), "after an update it says what to do: {updated}");

        let expiring =
            ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "5", "-subj", "/CN=geckon", "-keyout", "/dev/null", "-out"];
        assert!(Command::new("/usr/bin/openssl").args(expiring).arg(home.https_certificate()).output().unwrap().status.success());
        fs::write(home.0.join("config"), "speed=9\n").unwrap();
        let warned = warnings(&home);
        let about = |word: &str| warned.iter().filter(|text| text.contains(word) && !text.starts_with("https")).count();
        assert_eq!((about("geckon https on"), about("speed")), (1, 1), "{warned:?}");
        fs::remove_dir_all(&home.0).unwrap();
    }
}
