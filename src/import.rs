//! Moving images and volumes from another Docker: OrbStack, Docker Desktop, Colima.
//!
//! We only read from the source: while a volume is being copied, a container appears there that sees this
//! volume without the right to write. An unfinished copy does not look like a finished one: it is assembled in a
//! temporary volume and takes the place of the real one in a single step, once it is on the disk (guest/copier).

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, BufWriter, ErrorKind, IsTerminal, Read, Write},
    net::Shutdown,
    os::unix::{ffi::OsStrExt, net::UnixStream},
    path::{Path, PathBuf},
    process::exit,
    sync::{Mutex, MutexGuard},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::{
    Result,
    home::Home,
    http::{self, Socket, each, encode},
    projects::container_name,
    threads::lock,
};

/// Prints while there is somebody to read it: `| head` must not break the copying off halfway.
macro_rules! say {
    ($($text:tt)*) => { _ = writeln!(io::stdout(), $($text)*) };
}

// After `say!`: a macro is visible only to the modules that stand below it.
mod copy;
mod docker;
mod plan;
mod progress;
mod source;
mod temporary;

pub use copy::frame;
pub use source::suggest;
use {copy::*, docker::*, plan::*, progress::*, source::*, temporary::*};

pub fn run(home: &Home, arguments: &[&str]) -> Result {
    // A dead Docker must give a write error and not kill us silently: we have to clean up after ourselves.
    // SAFETY: changes only what happens on this signal, we do not set a function of our own.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    let (mut list, mut names) = (false, Vec::new());
    for &argument in arguments {
        match argument {
            "--list" => list = true,
            "--help" | "-h" => {
                println!(
                    "geckon import [FROM [NAME...]]  copy images and volumes from another Docker, all or only the named ones
geckon import --list            only show them"
                );
                return Ok(());
            }
            _ if argument.starts_with('-') => {
                return Err(format!("unknown option {argument}, there is only --list").into());
            }
            _ => names.push(argument),
        }
    }
    let (name, socket) = find_source(home, names.first().copied())?;
    let only: BTreeSet<&str> = names.into_iter().skip(1).collect();
    let (from, version) = Docker::connect(&socket).map_err(|error| {
        let place = place(&name, &socket.to_string_lossy());
        format!("Docker at {place} does not answer: {error}. Start it and try again")
    })?;
    let number = text(&version["Version"]);
    say!("From: {name}, Docker {number}");

    if !list && !crate::docker_ready(home) {
        crate::start(home)?;
    }
    let to = if crate::docker_ready(home) { Some(Docker::connect(&home.vm_docker())?.0) } else { None };
    let plan = Plan::new(&from, to.as_ref(), &only)?;
    if let Some(missing) = only.iter().find(|name| !plan.has(name)) {
        return Err(format!("{name} has no volume or image {missing}").into());
    }
    plan.show(&name, to.is_some());
    // Not a refusal: shared layers and holes in files are counted but take no space. Progress notices a real shortage.
    let (need, free) = (plan.size(), free_space(home).map_or(u64::MAX, |free| free.saturating_sub(RESERVE)));
    if need > free {
        let (need, free) = (human(need), human(free));
        say!("Space may run out: up to {need} to copy, {free} may be used on this Mac.");
    }
    let Some(to) = to.filter(|_| !list) else {
        plan.ask_to_stop(&name, &socket);
        say!("To copy: geckon import {name}");
        return Ok(());
    };

    // A second import nearby would delete the temporary things of the first.
    let lock = OpenOptions::new().create(true).append(true).open(home.0.join("import.lock"))?;
    lock.try_lock().map_err(|_| "another import is already running")?;
    clean_on_signal();
    from.remove_leftovers(false)?;
    to.remove_leftovers(true)?;
    let arch = text(&version["Arch"]).to_string();
    Import { home, from, to, arch, carrier: None, own_image: None, count: 0 }.perform(&name, &socket, &plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_things() {
        assert_eq!(encode("a/b:1 é"), "a%2Fb%3A1%20%C3%A9");
        assert_eq!([1, 12, 23].map(|count| plural(count, "volume")), ["1 volume", "12 volumes", "23 volumes"]);
        assert_eq!([1, 2_400_000, 1_300_000_000].map(human), ["1 KB", "2 MB", "1.3 GB"]);
        assert!(check_messages("{\"stream\":\"Loaded\"}\r\n").is_ok());
        assert_eq!(check_messages("{\"stream\":\"x\"}\r\n{\"error\":\"no space\"}\r\n").unwrap_err().to_string(), "no space");
        assert_eq!(explain("28 write base/1\n"), "the disk of geckon is full, the setting disk_gb makes it larger");
        assert!(explain("0 changed été/a b\n").contains(" été/a b "));
        assert_eq!(quote("/Users/a b/it's"), r"'/Users/a b/it'\''s'");
        for (image, name, called) in
            [("redis:7", "redis", true), ("redis:7", "redis:7", true), ("redis:7", "red", false), ("host:5000/redis:7", "host", false)]
        {
            assert_eq!(is_called(image, name), called, "{image} {name}");
        }
    }

    #[test]
    fn compose_commands() {
        let command = |name: &str, files: &str| {
            compose_command(&json!({
                "com.docker.compose.project": name,
                "com.docker.compose.project.working_dir": "/usr/bin",
                "com.docker.compose.project.config_files": files,
            }))
        };
        assert_eq!(
            command("bin", "/usr/bin/docker-compose.yml,/usr/bin/docker-compose.override.yml").unwrap(),
            "cd /usr/bin && docker compose up -d"
        );
        assert_eq!(
            command("shop", "/usr/bin/dev.yml,/etc/compose.yml").unwrap(),
            "cd /usr/bin && docker compose -p shop -f dev.yml -f /etc/compose.yml up -d"
        );
        assert_eq!(
            compose_command(&json!({ "com.docker.compose.project": "x", "com.docker.compose.project.working_dir": "/no/such" })),
            None
        );
        let command = |environment: &str| {
            compose_command(&json!({
                "com.docker.compose.project": "bin",
                "com.docker.compose.project.working_dir": "/usr/bin",
                "com.docker.compose.project.environment_file": environment,
            }))
        };
        assert_eq!(command("/usr/bin/.env").unwrap(), "cd /usr/bin && docker compose up -d");
        assert_eq!(
            command("/usr/bin/.env,/etc/prod.env").unwrap(),
            "cd /usr/bin && docker compose --env-file .env --env-file /etc/prod.env up -d"
        );
    }

    #[test]
    fn networks() {
        let network = |internal: bool| json!({ "Name": "lan", "Internal": internal, "IPAM": { "Config": [{ "Subnet": "172.30.5.0/24", "Gateway": "172.30.5.1" }] } });
        let containers = |address: &str| json!([{ "NetworkSettings": { "Networks": { "lan": { "IPAMConfig": { "IPv4Address": address } } } } }, { "NetworkSettings": { "Networks": { "lan": { "IPAMConfig": null } } } }]);
        assert_eq!(network_options(&network(false), &containers("172.30.5.7")), "--subnet 172.30.5.0/24 --gateway 172.30.5.1 ");
        assert_eq!(network_options(&network(true), &containers("")), "--internal ");
    }

    /// The connection stays open, as with the go-between of OrbStack: an extra read would hang.
    fn answer(text: &str) -> Result<String> {
        let (stream, mut docker) = UnixStream::pair()?;
        stream.set_read_timeout(Some(Duration::from_millis(100)))?;
        docker.write_all(text.as_bytes())?;
        let mut body = String::new();
        Answer::new(stream)?.read_to_string(&mut body)?;
        Ok(body)
    }

    #[test]
    fn answers() {
        assert_eq!(answer("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}extra").unwrap(), "{}");
        assert_eq!(answer("HTTP/1.1 204 No Content\r\nServer: x\r\n\r\n").unwrap(), "");
        assert_eq!(
            answer("HTTP/1.1 200 OK\r\ntransfer-encoding:chunked\r\n\r\n3\r\nabc\r\nA;x=1\r\n0123456789\r\n0\r\n\r\n").unwrap(),
            "abc0123456789"
        );
        assert_eq!(
            answer("HTTP/1.1 404 Not Found\r\nContent-Length: 22\r\n\r\n{\"message\":\"no such\"}\n").unwrap_err().to_string(),
            "no such"
        );
        for broken in
            ["HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nab", "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n"]
        {
            assert!(answer(broken).is_err());
        }
    }

    /// Docker has refused and stopped reading but has not closed the connection: writing must break off, not hang.
    #[test]
    fn refusal_stops_the_writer() {
        let (mut stream, mut docker) = UnixStream::pair().unwrap();
        stream.set_write_timeout(Some(Duration::from_secs(10))).unwrap();
        docker.write_all(&[&[2, 0, 0, 0, 0, 0, 0, 9][..], b"28 write "].concat()).unwrap();
        docker.shutdown(Shutdown::Write).unwrap();
        let mut answer = Answer { stream: BufReader::new(Socket(stream.try_clone().unwrap())), left: FOREVER, chunked: false };
        let listener = listen(&stream, move || reply(&mut answer)).unwrap();
        assert_eq!(stream.write_all(&vec![0; 1 << 24]).unwrap_err().kind(), ErrorKind::BrokenPipe);
        assert_eq!(hear(listener).unwrap_err().to_string(), "the disk of geckon is full, the setting disk_gb makes it larger");
    }

    /// Docker answers a removal only after sending all the output, and the main thread holds the connection too.
    #[test]
    fn removal_reads_the_output() {
        let socket = std::env::temp_dir().join(format!("geckon-import-{}", std::process::id()));
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let (stream, mut output) = UnixStream::pair().unwrap();
        output.set_write_timeout(Some(Duration::from_secs(10))).unwrap();
        let output = thread::spawn(move || output.write_all(&vec![0; 1 << 24]));
        thread::sleep(Duration::from_millis(100)); // by the time of the removal the writer is stuck: nobody reads
        let docker = thread::spawn(move || {
            let mut request = listener.accept().unwrap().0;
            let written = output.join().unwrap();
            request.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap();
            written
        });
        let docker_here = Docker { socket: socket.clone(), api: String::new(), enough: 0 };
        Leftover { docker: docker_here, path: "/x".into(), stream: stream.try_clone().ok() }.remove();
        std::fs::remove_file(socket).unwrap();
        docker.join().unwrap().unwrap();
        drop(stream);
    }

    /// What was read must not push everything else out of memory, neither there nor here.
    #[test]
    fn temporary_containers_have_a_limit() {
        let socket = std::env::temp_dir().join(format!("geckon-limit-{}", std::process::id()));
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let asked = |memory: Value| {
            let docker = thread::scope(|scope| {
                scope.spawn(|| {
                    for body in [json!({ "ApiVersion": "1.51", "MinAPIVersion": "1.24" }), json!({ "MemTotal": memory })] {
                        let mut client = listener.accept().unwrap().0;
                        _ = client.read(&mut [0; 1024]).unwrap();
                        write!(client, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.to_string().len()).unwrap();
                    }
                });
                Docker::connect(&socket).unwrap().0
            });
            let home = Home(std::env::temp_dir());
            let mut import =
                Import { home: &home, from: docker.clone(), to: docker, arch: "arm64".into(), carrier: None, own_image: None, count: 0 };
            thread::scope(|scope| {
                let request = scope.spawn(|| {
                    let mut client = BufReader::new(listener.accept().unwrap().0);
                    while client.by_ref().lines().next().unwrap().unwrap() != "" {} // the headers
                    let request: Value = serde_json::Deserializer::from_reader(&mut client).into_iter().next().unwrap().unwrap();
                    client.get_mut().write_all(b"HTTP/1.1 500 No\r\nContent-Length: 0\r\n\r\n").unwrap();
                    drop(client);
                    drop(listener.accept().unwrap()); // a request to remove the container that never was
                    request["HostConfig"].clone()
                });
                assert!(import.start(true, "x", json!(["pack"]), "a:/from:ro").is_err());
                let host = request.join().unwrap();
                [host["Memory"].as_u64().unwrap(), host["MemorySwap"].as_u64().unwrap()]
            })
        };
        assert_eq!(asked(json!(25_u64 << 30)), [3 << 30; 2]);
        assert_eq!(asked(json!(2_u64 << 30)), [512 << 20; 2]);
        assert_eq!(asked(Value::Null), [0; 2], "Docker did not say how much memory it has");
        fs::remove_file(&socket).unwrap();
    }

    /// Docker has died in the middle of sending an image.
    #[test]
    fn dead_docker_is_reported() {
        let (stream, docker) = UnixStream::pair().unwrap();
        let answer = stream.try_clone().unwrap();
        let listener = listen(&stream, move || Answer::new(answer).map(|_| ())).unwrap();
        drop(docker);
        assert_eq!(hear(listener).unwrap_err().to_string(), "Docker broke off the connection");
    }

    #[test]
    fn archive_is_readable() {
        use std::process::{Command, Stdio};
        // Until its exec, tar holds copies of all our sockets: a port closed by another test is still taken.
        let _alone = crate::net::tests::ALONE.lock();
        let mut tar =
            Command::new("tar").args(["-xOf", "-", "geckon-copier"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        tar.stdin.take().unwrap().write_all(&copier_archive()).unwrap();
        assert!(tar.wait_with_output().unwrap().stdout == COPIER);
    }
}
