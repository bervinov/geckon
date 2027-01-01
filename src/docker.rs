//! The Docker socket of geckon. Passes everything to dockerd as it is, but notices when a sleeping project is needed. On the
//! Mac there is no other one, on a server it is next to the one of Docker itself.

use std::{
    io::Write,
    mem::replace,
    net::Shutdown,
    os::unix::net::UnixListener,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    thread::sleep,
    time::Duration,
};

use crate::{
    home::Home,
    http::{self, Socket, copy, read},
    projects::{Leaving, Project, Projects},
    shortcuts::Shortcuts,
    text::note,
    threads::{lock, spawn, try_spawn},
};

pub fn serve(home: &Home, projects: Arc<Projects>, ports: impl Fn() -> String + Send + Sync + 'static) -> std::io::Result<()> {
    let listener = UnixListener::bind(home.docker())?;
    let (guest, ports, shortcuts) = (home.vm_docker(), Arc::new(ports), Arc::new(Shortcuts::new(home)));
    spawn(move || {
        let mut told = false;
        loop {
            let client = match listener.accept() {
                Ok((client, _)) => client,
                Err(error) => {
                    // Out of descriptors, for example. Meanwhile the system keeps new connections in the queue.
                    if !replace(&mut told, true) {
                        note(&format!("cannot accept a docker connection: {error}"));
                    }
                    sleep(Duration::from_millis(50));
                    continue;
                }
            };
            let (guest, projects, ports, shortcuts) = (guest.clone(), projects.clone(), ports.clone(), shortcuts.clone());
            spawn(move || {
                // Until Docker has started, the connection is simply closed.
                if let Ok(guest) = http::connect(&guest) {
                    let _ = handle(Socket(client), Socket(guest), &projects, &*ports, &shortcuts);
                }
            });
        }
    });
    Ok(())
}

/// One connection of a client: answers the commands of geckon itself and passes everything else on to Docker.
pub fn handle(
    mut client: Socket,
    mut guest: Socket,
    projects: &Arc<Projects>,
    ports: &dyn Fn() -> String,
    shortcuts: &Shortcuts,
) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    [&client, &guest].iter().for_each(|socket| socket.widen());
    let mut buffer = vec![0; 64 * 1024];
    let length = receive(&mut client, &mut buffer, false)?;
    let first = target(&buffer[..length]);
    if let Some(command) = first.and_then(|(_, path)| path.strip_prefix("/geckon/")) {
        #[cfg(target_os = "macos")]
        if let Some(id) = command.strip_prefix("debug/") {
            let _open = projects.debug(id);
            client.write_all(b"HTTP/1.0 200 OK\r\n\r\n")?;
            while read(&mut client, &mut buffer)? > 0 {} // it closes together with the terminal
            return Ok(());
        }
        let answer = own_command(command, projects, ports);
        return client.write_all(answer.as_bytes());
    }
    #[cfg(target_os = "macos")]
    if let Some(request) = first.filter(|(_, path)| talks(path) && wholly(&buffer[..length])) {
        return step_aside(client, guest, &buffer[..length], request, projects);
    }

    let (from, to) = (Socket(guest.try_clone()?), Socket(client.try_clone()?));
    let conversation = Arc::new(Conversation::new(projects));
    let own = conversation.clone();
    try_spawn(move || own.carry_answers(to, from))?; // without this thread the client would wait for an answer forever
    conversation.carry_requests(&mut client, &mut guest, &mut buffer, length, shortcuts)
}

/// A client's conversation with Docker. Two threads carry requests and answers, and this is what they share.
struct Conversation {
    projects: Arc<Projects>,
    /// The last request asks about containers: the answer may need a correction of their health (see mend).
    describes: AtomicBool,
    /// Where the last request and everything after it leads (see leads_in).
    entry: Mutex<Option<String>>,
    /// The container that the last request told to finish. While it is here, its project does not fall asleep.
    leaving: Mutex<Option<Leaving>>,
}

impl Conversation {
    fn new(projects: &Arc<Projects>) -> Self {
        Conversation { projects: projects.clone(), describes: AtomicBool::new(false), entry: Mutex::default(), leaving: Mutex::default() }
    }

    /// Carries answers to the client until Docker finishes sending or the client leaves.
    fn carry_answers(&self, mut client: Socket, mut guest: Socket) {
        let mut container = String::new();
        let heard = copy(&mut guest, &mut client, |chunk| {
            lock(&self.leaving).take(); // Docker answers when the container has already finished
            if self.describes.load(SeqCst) && self.projects.recovering() {
                mend(chunk, &mut container, |id| self.projects.rested(id));
            }
        });
        if !heard {
            // The client left in the middle of the output, like docker run -i ... | head. While nobody reads the
            // output, the container does not read the input. They would hang forever, docker rm and docker inspect with
            // them. One at a time: if Docker has finished sending, macOS answers Both with ENOTCONN and closes nothing.
            let _ = guest.shutdown(Shutdown::Write);
            let _ = guest.shutdown(Shutdown::Read);
        }
        // The command that docker exec was running has just ended, and it could have done anything.
        if let Some(entry) = lock(&self.entry).as_ref().filter(|entry| entry.starts_with("exec/")) {
            self.projects.enter(entry);
        }
        let _ = client.shutdown(Shutdown::Write);
    }

    /// Carries requests to Docker while the client sends them. The first one is already read: `buffer[..length]`.
    fn carry_requests(
        &self,
        client: &mut Socket,
        guest: &mut Socket,
        buffer: &mut [u8],
        mut length: usize,
        shortcuts: &Shortcuts,
    ) -> std::io::Result<()> {
        // A client sends its next request once it has the answer to the last one, so a request always starts a
        // chunk. Taking something else for a request is not dangerous: at worst a project wakes up for nothing.
        let (mut project, mut talk, mut raw) = (None, false, false);
        while length > 0 {
            // After attach and exec these are not for us: a container can have its own Docker, and they are for it.
            let chunk = &buffer[..length];
            match (!raw).then(|| shortcuts.answer(chunk, client, &self.projects).or_else(|| self.describe(chunk, client))).flatten() {
                Some(true) => {
                    length = receive(client, buffer, false)?;
                    continue;
                }
                Some(false) => break,
                None => {}
            }
            // Everything else is the rest of a request or keys pressed in docker run -it.
            let request = target(chunk);
            if let Some((method, path)) = request {
                project = mentioned(method, path, &self.projects);
                // On the Mac this does not come here (see step_aside), and there a key wakes the project in its own way.
                #[cfg(target_os = "linux")]
                (project = project.or_else(|| self.projects.sleeper(leads_in(path).as_deref()?)));
                talk = talks(path);
                raw |= talk;
                self.begin(path);
            }
            self.enter();
            if let Some(project) = &project {
                self.prepare(project, request);
            }
            if request.is_some_and(|(method, path)| copies_out(method, path)) {
                plain(&mut buffer[..length]);
            }
            guest.write_all(&buffer[..length])?;
            length = receive(client, buffer, talk)?;
        }
        guest.shutdown(Shutdown::Write)
    }

    /// Answers what a sleeping container is like (see src/projects/portrait.rs). None: this is for Docker, or the request is
    /// going to wake somebody first. Some(false): the client has left or has nothing more to ask.
    fn describe(&self, request: &[u8], client: &mut Socket) -> Option<bool> {
        let (method, path) = target(request).filter(|_| request.ends_with(b"\r\n\r\n"))?;
        let text = mentioned(method, path, &self.projects).map_or_else(|| self.projects.portrait(method, path), |_| None)?;
        let answer = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{text}", text.len());
        let mut lines = request.split(|&byte| byte == b'\n').map(|line| line.trim_ascii());
        let last = lines.any(|line| line.ends_with(b" HTTP/1.0") || line.eq_ignore_ascii_case(b"connection: close"));
        Some(client.write_all(answer.as_bytes()).is_ok() && !last)
    }

    /// A new request has begun. Remembers what the answer will have and where everything after the request goes.
    fn begin(&self, path: &str) {
        self.describes.store(describes(path), SeqCst);
        *lock(&self.entry) = leads_in(path);
        if describes(path) {
            self.projects.inform_all();
        }
    }

    /// Each piece goes where the last request leads.
    fn enter(&self) {
        if let Some(entry) = &*lock(&self.entry) {
            self.projects.enter(entry);
        }
    }

    /// Wakes the project the request is for. If a container is asked to stop, helps it finish in time: brings back
    /// its memory from swap, writes files to the disk early, and ends at once one that would not hear the request.
    fn prepare(&self, project: &Arc<Project>, request: Option<(&str, &str)>) {
        let container = request.and_then(|(method, path)| stopped(method, path)).and_then(|name| self.projects.leave(name));
        self.projects.ready(project);
        let Some((method, path)) = request else { return };
        if unmounts(method, path) {
            self.projects.flush();
        }
        let Some(mut container) = container else { return };
        let told = leaves(path) && container.tell();
        container.fill();
        if told && unhurried(path) {
            container.hurry();
        }
        *lock(&self.leaving) = Some(container);
    }
}

/// Whether the client asks for the whole connection. If it does not, Docker may just answer (docker exec -d), and the next
/// request on this connection would pass us by. A long one would not reach Linux in one piece, and take_over needs that.
#[cfg(target_os = "macos")]
fn wholly(request: &[u8]) -> bool {
    let mut lines = request.split(|&byte| byte == b'\n').take_while(|line| line != b"\r");
    request.len() <= 2048 && lines.any(|line| line.len() > 8 && line[..8].eq_ignore_ascii_case(b"upgrade:"))
}

/// A conversation with a program in a container: docker run, docker exec and docker attach. Through us each word and answer
/// would wake two more threads, so the client's socket goes to Linux with the request, and they talk directly (see
/// take_over in vendor/krun-devices). We only hear that typing goes on (see Relay::tell), and then that it is over.
#[cfg(target_os = "macos")]
fn step_aside(
    client: Socket,
    mut guest: Socket,
    request: &[u8],
    (method, path): (&str, &str),
    projects: &Arc<Projects>,
) -> std::io::Result<()> {
    let entry = leads_in(path);
    let enter = || {
        entry.iter().for_each(|entry| projects.enter(entry));
        // We look for the project anew each time: docker run attaches to a container that has not started
        // yet, and later a neighbor may be started next to it, and then the project is a different one.
        mentioned(method, path, projects).iter().for_each(|project| projects.ready(project));
    };
    enter();
    guest.write_with(request, &client)?;
    // We keep our copy while the socket is on its way: old versions of macOS lost what the sender had closed too early.
    let mut client = Some(client);
    while let Ok(1..) = read(&mut guest, &mut [0; 16]) {
        client.take();
        enter();
        entry.iter().filter_map(|entry| projects.sleeper(entry)).for_each(|project| projects.ready(&project));
    }
    // The command that docker exec was running has just ended, and it could have done anything.
    entry.iter().filter(|entry| entry.starts_with("exec/")).for_each(|entry| projects.enter(entry));
    Ok(())
}

/// The next chunk from the client. What a request concerns is decided from whole headers, but they may come in pieces: a
/// Rust program with `write!` sends several, the docker command two if the filter is long. Judged by the first one, docker
/// exec would wait in a sleeping container forever. While it talks to the container (`talk`), no waiting: these are keys.
fn receive(client: &mut Socket, buffer: &mut [u8], talk: bool) -> std::io::Result<usize> {
    const METHODS: [&[u8]; 5] = [b"GET ", b"POST ", b"PUT ", b"DELETE ", b"HEAD "];
    let part = |chunk: &[u8]| {
        METHODS.iter().any(|method| chunk.starts_with(method) || method.starts_with(chunk))
            && !chunk.windows(4).any(|end| end == b"\r\n\r\n")
    };
    let mut length = read(client, buffer)?;
    #[cfg(target_os = "macos")]
    (length = gather(client, buffer, length));
    if talk || length == 0 || !part(&buffer[..length]) {
        return Ok(length);
    }
    // The client may have sent everything and gone. Then macOS answers EINVAL, but the request must still be passed on.
    let _ = client.set_read_timeout(Some(Duration::from_secs(5)));
    while length < buffer.len() && part(&buffer[..length]) {
        match read(client, &mut buffer[length..]) {
            Ok(more @ 1..) => length += more,
            _ => break,
        }
    }
    let _ = client.set_read_timeout(None);
    Ok(length)
}

/// The docker command writes to a socket that holds 8 KB in macOS, and we cannot enlarge it from here. If that much came, more
/// is on its way. We gather a larger chunk and wait without sleeping, or every 8 KB would wake us, Linux and dockerd.
#[cfg(target_os = "macos")]
fn gather(client: &Socket, buffer: &mut [u8], mut length: usize) -> usize {
    use std::{hint::spin_loop, os::fd::AsRawFd, time::Instant};
    const PATIENCE: Duration = Duration::from_micros(100);
    let mut begin = Instant::now();
    while (8192..buffer.len()).contains(&length) && begin.elapsed() < PATIENCE {
        let room = &mut buffer[length..];
        // SAFETY: the socket is open while `client` lives, nothing is written past the end of `room`.
        match unsafe { libc::recv(client.as_raw_fd(), room.as_mut_ptr().cast(), room.len(), libc::MSG_DONTWAIT) } {
            more @ 1.. => (length, begin) = (length + more as usize, Instant::now()),
            0 => break,
            _ => spin_loop(),
        }
    }
    length
}

/// Method and path, if the chunk begins with an HTTP request.
fn target(chunk: &[u8]) -> Option<(&str, &str)> {
    let line = chunk.split(|&byte| byte == b'\r').next()?;
    let mut words = std::str::from_utf8(line).ok()?.split(' ');
    let (method, path, version) = (words.next()?, words.next()?, words.next()?);
    (version.starts_with("HTTP/1") && path.starts_with('/')).then_some((method, path))
}

/// The project the request is going to work with. Looking at lists and logs does not wake anybody.
fn mentioned(method: &str, path: &str, projects: &Projects) -> Option<Arc<Project>> {
    // Any compose command starts by searching for containers by the project label.
    if let Some((_, rest)) = path.split_once("com.docker.compose.project%3D") {
        return projects.find(rest.split(['%', '&']).next()?);
    }
    let (_, rest) = path.split_once("/containers/")?;
    let (container, action) = rest.split('?').next()?.split_once('/').unwrap_or((rest.split('?').next()?, ""));
    // unpause wakes the container itself, and if we get ahead of it, Docker answers with an error.
    let works = method != "GET" && method != "HEAD" && action != "unpause" || action == "archive";
    works.then(|| projects.find(container))?
}

/// The answer to such a request describes containers. Logs and files take the same connection and must stay as is.
fn describes(path: &str) -> bool {
    path.contains("/containers/") && path.split('?').next().is_some_and(|path| path.ends_with("/json"))
}

/// Asks for files from a container: docker cp.
fn copies_out(method: &str, path: &str) -> bool {
    method == "GET" && path.split('?').next().is_some_and(|path| path.ends_with("/archive"))
}

/// Docker compresses files from a container (docker cp) in a single thread if the client agrees, and the docker client
/// always does. Within one Mac this is only a delay. An empty value asks for no compression, the length stays the same.
fn plain(request: &mut [u8]) {
    const NAME: &[u8] = b"accept-encoding:";
    for line in request.split_inclusive_mut(|&byte| byte == b'\n').take_while(|line| !line.starts_with(b"\r")) {
        if line.len() > NAME.len() && line[..NAME.len()].eq_ignore_ascii_case(NAME) {
            line[NAME.len()..].iter_mut().filter(|byte| !byte.is_ascii_control()).for_each(|byte| *byte = b' ');
        }
    }
}

/// After a pause Docker considers a container unhealthy until the next healthcheck has passed, and compose up refuses
/// to start those that depend on it. The container fell asleep healthy, so we answer that until this check. The length
/// of the answer does not change: spaces take the extra room. `container` is the one the previous chunk was about.
fn mend(data: &mut [u8], container: &mut String, rested: impl Fn(&str) -> bool) {
    const SICK: [(&[u8], &[u8]); 2] = [(br#""Status":"unhealthy""#, br#""Status":"healthy"  "#), (br#"(unhealthy)""#, br#"(healthy)"  "#)];
    for at in 0..data.len() {
        if data[at..].starts_with(b"\"Id\":\"") {
            *container = String::from_utf8_lossy(&data[at + 6..data.len().min(at + 70)]).into_owned();
        } else if let Some((sick, well)) = SICK.iter().find(|(sick, _)| data[at..].starts_with(sick))
            && rested(container)
        {
            data[at..at + sick.len()].copy_from_slice(well);
        }
    }
}

/// The container that the request tells to finish. SIGKILL lets nothing be saved, so it does not count.
fn stopped<'a>(method: &str, path: &'a str) -> Option<&'a str> {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let (container, action) = path.split_once("/containers/")?.1.split_once('/')?;
    let signal = query.split('&').find_map(|pair| pair.strip_prefix("signal=")).unwrap_or(if action == "kill" { "KILL" } else { "" });
    let asks = matches!(action, "stop" | "restart" | "kill") && !["KILL", "SIGKILL", "9"].contains(&signal);
    (method == "POST" && asks).then_some(container)
}

/// Docker stops the container and unmounts its files: docker stop, restart and rm -f. docker kill may be only a signal.
fn unmounts(method: &str, path: &str) -> bool {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let forced = || query.split('&').any(|pair| matches!(pair.to_lowercase().as_str(), "force=1" | "force=true"));
    path.contains("/containers/")
        && (method == "POST" && (path.ends_with("/stop") || path.ends_with("/restart")) || method == "DELETE" && forced())
}

/// Where this request and everything after it goes: into a docker exec ("exec/ID") or into the container itself
/// ("containers/NAME"), that is, the keys of docker attach, the files of docker cp and the signals of docker kill.
fn leads_in(path: &str) -> Option<String> {
    let mut parts = path.split('?').next()?.split('/').skip(1).peekable();
    parts.next_if(|part| part.starts_with("v1."));
    match (parts.next()?, parts.next()?, parts.next()) {
        ("exec", id, _) => Some(format!("exec/{id}")),
        ("containers", name, Some("attach" | "archive" | "kill")) => Some(format!("containers/{name}")),
        _ => None,
    }
}

/// After this the connection carries keys, not requests: docker attach, docker run -it and docker exec.
fn talks(path: &str) -> bool {
    let path = path.split('?').next().unwrap_or(path);
    path.contains("/containers/") && path.ends_with("/attach") || path.contains("/exec/") && path.ends_with("/start")
}

/// The request to stop names neither a time nor a signal. With a signal other than the container's own, Docker blocks
/// the restart only when it does the killing, so a container with `--restart always` killed by us would start again.
fn unhurried(path: &str) -> bool {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let said = |name| query.split('&').any(|pair| pair.strip_prefix(name).is_some_and(|value| !value.is_empty()));
    !path.ends_with("/kill") && !said("t=") && !said("signal=")
}

/// Whether the container is asked to end. After a kill with another signal it may work on, so nobody waits for its end.
fn leaves(path: &str) -> bool {
    !path.split('?').next().unwrap_or_default().ends_with("/kill")
}

/// The commands of geckon itself: farewells, refresh and those in src/projects/command.rs. For debug see handle.
fn own_command(command: &str, projects: &Arc<Projects>, ports: &dyn Fn() -> String) -> String {
    let result = match command {
        #[cfg(target_os = "macos")]
        "farewells" => Ok(projects.farewells()),
        #[cfg(target_os = "macos")]
        "refresh" => Ok(projects.refresh()),
        _ => projects.command(command, ports),
    };
    match result {
        Ok(text) => format!("HTTP/1.0 200 OK\r\n\r\n{text}"),
        Err(text) => format!("HTTP/1.0 409 Conflict\r\n\r\n{text}"),
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::{
        fs,
        io::Read,
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::net::UnixStream,
        },
    };

    use super::*;

    #[test]
    fn health() {
        let (well, sick) = ("a".repeat(64), "b".repeat(64));
        let list = |state: &str| {
            format!(r#"[{{"Id":"{well}","Status":"Up 2 minutes ({state}}},{{"Id":"{sick}","Status":"Up 2 minutes (unhealthy)"}}]"#)
        };
        let info = |state: &str| format!(r#"{{"Id":"{well}","State":{{"Health":{{"Status":"{state},"FailingStreak":0}}}}}}"#);
        for (before, after) in [(list("unhealthy)\""), list("healthy)\"  ")), (info("unhealthy\""), info("healthy\"  "))] {
            let (mut data, mut container) = (before.into_bytes(), String::new());
            mend(&mut data, &mut container, |id| id == well);
            assert_eq!(String::from_utf8(data).unwrap(), after);
        }
        // The id of the container came in the previous chunk.
        let (mut data, mut container) = (br#""Status":"unhealthy","FailingStreak":0"#.to_vec(), well.clone());
        mend(&mut data, &mut container, |id| id == well);
        assert_eq!(data, br#""Status":"healthy"  ,"FailingStreak":0"#);
    }

    /// The project web, already asleep. Docker here answers everything with a healthy container.
    fn asleep(name: &str) -> (std::path::PathBuf, Shortcuts, Arc<Projects>, String) {
        let folder = std::env::temp_dir().join(format!("geckon-{name}-{}", std::process::id()));
        let (home, id) = (Home(folder.clone()), "a".repeat(64));
        home.create().unwrap();
        let _ = fs::remove_file(home.vm_docker());
        let dockerd = UnixListener::bind(home.vm_docker()).unwrap();
        spawn(move || {
            for mut client in dockerd.incoming().flatten() {
                let _ = client.read(&mut [0; 4096]);
                let _ = write!(
                    client,
                    "HTTP/1.0 200 -\r\n\r\n{{\"ContainerID\":\"{}\",\"State\":{{\"Health\":{{\"Status\":\"healthy\"}}}}}}",
                    "a".repeat(64)
                );
            }
        });
        let (shortcuts, projects) = (Shortcuts::new(&home), Arc::new(Projects::new(home)));
        projects.update(&serde_json::json!([{"Id": id, "Names": ["/web"]}]));
        assert!(projects.sleep(&projects.find("web").unwrap()));
        (folder, shortcuts, projects, id)
    }

    fn sleeps(projects: &Projects) -> bool {
        projects.report().contains("asleep for")
    }

    #[test]
    fn a_request_in_pieces_wakes_the_project() {
        let (folder, shortcuts, projects, _) = asleep("pieces");
        let ((mut client, near), (far, mut guest)) = (UnixStream::pair().unwrap(), UnixStream::pair().unwrap());
        let known = projects.clone();
        spawn(move || _ = handle(Socket(near), Socket(far), &known, &String::new, &shortcuts));
        // It is the same connection: the first request does not wake, the second does.
        for (method, path, wakes) in [("GET", "/v1.47/containers/web/top", false), ("POST", "/v1.47/containers/web/exec", true)] {
            for piece in [method, " ", path, " HTTP/1.1\r\nHost: docker\r\n", "\r\n"] {
                client.write_all(piece.as_bytes()).unwrap();
                sleep(Duration::from_millis(20));
            }
            let mut got = [0; 4096];
            let length = guest.read(&mut got).unwrap();
            assert_eq!(String::from_utf8_lossy(&got[..length]), format!("{method} {path} HTTP/1.1\r\nHost: docker\r\n\r\n"));
            assert_eq!(projects.recovering(), wakes, "{path}");
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn docker_inspect_does_not_wake_the_project() {
        let (folder, shortcuts, projects, id) = asleep("inspect");
        let ((mut client, near), (far, guest)) = (UnixStream::pair().unwrap(), UnixStream::pair().unwrap());
        let known = projects.clone();
        spawn(move || _ = handle(Socket(near), Socket(far), &known, &String::new, &shortcuts));
        let info = format!(r#"{{"ContainerID":"{id}","State":{{"Health":{{"Status":"healthy"}}}}}}"#);
        let answer = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{info}", info.len());
        for header in ["", "", "Connection: close\r\n"] {
            write!(client, "GET /v1.47/containers/web/json HTTP/1.1\r\nHost: docker\r\n{header}\r\n").unwrap();
            let mut got = vec![0; answer.len()];
            client.read_exact(&mut got).unwrap();
            assert_eq!(String::from_utf8(got).unwrap(), answer);
        }
        assert_eq!((&guest).read(&mut [0; 9]).unwrap(), 0, "the client has asked to close the connection");
        assert!(sleeps(&projects));
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn logs_stay_as_they_are() {
        let (folder, shortcuts, projects, id) = asleep("logs");
        projects.touch(&projects.find("web").unwrap());
        assert!(projects.recovering() && projects.rested(&id), "it woke up, but the healthcheck has not passed yet");

        let ((mut client, near), (far, mut guest)) = (UnixStream::pair().unwrap(), UnixStream::pair().unwrap());
        spawn(move || _ = handle(Socket(near), Socket(far), &projects, &String::new, &shortcuts));
        let mut ask = |path: &str, answer: &str| {
            write!(client, "GET /v1.47/containers/{path} HTTP/1.1\r\n\r\n").unwrap();
            assert!(guest.read(&mut [0; 4096]).unwrap() > 0);
            guest.write_all(answer.as_bytes()).unwrap();
            let mut got = vec![0; answer.len()];
            client.read_exact(&mut got).unwrap();
            String::from_utf8(got).unwrap()
        };
        // One word has to be corrected, and the command and its output left alone.
        let info =
            |state: &str| format!(r#"{{"Id":"{id}","Health":{{"Status":"{state},"Log":["it is unhealthy"]}},"Cmd":["echo","unhealthy"]}}"#);
        for path in ["web/json", "json?all=1"] {
            assert_eq!(ask(path, &info("unhealthy\"")), info("healthy\"  "), "{path}");
        }
        // The Docker client goes on in the same connection, and it has already seen the Id.
        let line = r#"{"msg":"upstream is unhealthy"}"#;
        for path in ["web/logs?stdout=1", "web/archive?path=/app.json"] {
            assert_eq!(ask(path, line), line, "{path}");
        }
        fs::remove_dir_all(folder).unwrap();
    }

    /// Like the virtual machine: the first piece and the socket that came with it.
    fn take(guest: &UnixStream) -> (String, UnixStream) {
        let (mut data, mut control) = ([0u8; 4096], [0u32; 8]);
        let mut part = libc::iovec { iov_base: data.as_mut_ptr().cast(), iov_len: data.len() };
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        (message.msg_iov, message.msg_iovlen) = (&raw mut part, 1);
        (message.msg_control, message.msg_controllen) = (control.as_mut_ptr().cast(), 32);
        let length = unsafe { libc::recvmsg(guest.as_raw_fd(), &mut message, 0) };
        let fd = unsafe {
            let header = libc::CMSG_FIRSTHDR(&message);
            assert_eq!(((*header).cmsg_level, (*header).cmsg_type), (libc::SOL_SOCKET, libc::SCM_RIGHTS));
            libc::CMSG_DATA(header).cast::<i32>().read_unaligned()
        };
        (String::from_utf8_lossy(&data[..length as usize]).into(), unsafe { UnixStream::from_raw_fd(fd) })
    }

    #[test]
    fn who_wants_the_whole_connection() {
        let start = |rest: &str| format!("POST /exec/12ab/start HTTP/1.1\r\nHost: docker\r\n{rest}");
        assert!(wholly(start("Connection: Upgrade\r\nupgrade: tcp\r\n\r\n{}").as_bytes()));
        assert!(!wholly(start("Content-Length: 40\r\n\r\n{\"Detach\":true}\nUpgrade: tcp\r\n").as_bytes()));
        assert!(!wholly(start(&format!("Upgrade: tcp\r\nX-Token: {}\r\n\r\n{{}}", "x".repeat(2048))).as_bytes()));
    }

    #[test]
    fn a_talk_goes_past_us() {
        let (folder, shortcuts, projects, _) = asleep("talk");
        let (shortcuts, web) = (Arc::new(shortcuts), projects.find("web").unwrap());
        for (path, wakes) in [("/exec/12ab/start", false), ("/v1.51/containers/web/attach?stdin=1", true)] {
            let ((mut client, near), (far, mut guest)) = (UnixStream::pair().unwrap(), UnixStream::pair().unwrap());
            let ((sender, done), known, shortcuts) = (std::sync::mpsc::channel(), projects.clone(), shortcuts.clone());
            spawn(move || {
                let _ = handle(Socket(near), Socket(far), &known, &String::new, &shortcuts);
                let _ = sender.send(());
            });
            let request = format!("POST {path} HTTP/1.1\r\nUpgrade: tcp\r\n\r\n{{}}");
            client.write_all(request.as_bytes()).unwrap();
            let (heard, mut program) = take(&guest);
            assert_eq!(heard, request);
            assert_eq!(projects.recovering(), wakes, "{path}");
            guest.write_all(b"\n").unwrap();
            let mut got = [0; 99];
            program.write_all(b"answer").unwrap();
            assert_eq!(client.read(&mut got).unwrap(), 6);
            client.write_all(b"typed").unwrap();
            assert_eq!(program.read(&mut got).unwrap(), 5);
            // A key press wakes a container already put to sleep. We may not have heard of the last one yet, then try again.
            assert!((0..100).any(|_| projects.sleep(&web) && sleeps(&projects) || {
                sleep(Duration::from_millis(20));
                false
            }));
            guest.write_all(b"\n").unwrap();
            assert!((0..100).any(|_| !sleeps(&projects) || {
                sleep(Duration::from_millis(20));
                false
            }));
            // The client sees the end at once: we no longer have a copy of its socket.
            drop(program);
            assert_eq!(client.read(&mut got).unwrap(), 0);
            assert!(done.try_recv().is_err());
            drop(guest);
            assert!(done.recv_timeout(Duration::from_secs(5)).is_ok(), "{path}");
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_key_wakes_whoever_has_started_since() {
        // docker run -it attaches to the container before it starts, and later the container gets a neighbor.
        let (folder, shortcuts, projects, _) = asleep("later");
        let (known, id) = (projects.clone(), "b".repeat(64));
        let ((mut client, near), (far, mut guest)) = (UnixStream::pair().unwrap(), UnixStream::pair().unwrap());
        spawn(move || _ = handle(Socket(near), Socket(far), &known, &String::new, &shortcuts));
        client.write_all(format!("POST /v1.51/containers/{id}/attach?stdin=1 HTTP/1.1\r\nUpgrade: tcp\r\n\r\n").as_bytes()).unwrap();
        let _program = take(&guest);
        guest.write_all(b"\n").unwrap();
        let team = |name: &str, id: &str| serde_json::json!({"Id": id, "Names": [name], "Labels": {"com.docker.compose.project": "team"}});
        for list in [serde_json::json!([team("/new", &id)]), serde_json::json!([team("/new", &id), team("/mate", &"c".repeat(64))])] {
            projects.update(&list);
            assert!((0..50).any(|_| projects.sleep(&projects.find("new").unwrap()) || {
                sleep(Duration::from_millis(20));
                false
            }));
            guest.write_all(b"\n").unwrap();
            assert!(
                (0..100).any(|_| !sleeps(&projects) || {
                    sleep(Duration::from_millis(20));
                    false
                }),
                "{list}"
            );
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_client_that_left_does_not_hold_the_container() {
        let home = Home(std::env::temp_dir().join(format!("geckon-left-{}", std::process::id())));
        let (shortcuts, projects) = (Arc::new(Shortcuts::new(&home)), Arc::new(Projects::new(home)));
        for over in [false, true] {
            let ((mut client, near), (far, guest)) = (UnixStream::pair().unwrap(), UnixStream::pair().unwrap());
            let ((sender, done), folder, shortcuts) = (std::sync::mpsc::channel(), projects.clone(), shortcuts.clone());
            spawn(move || {
                let _ = handle(Socket(near), Socket(far), &folder, &String::new, &shortcuts);
                let _ = sender.send(());
            });
            client.write_all(b"POST /v1.47/containers/web/attach HTTP/1.1\r\n\r\n").unwrap();
            // More output than fits at the client. Either it is still coming, or Linux has already finished it.
            let mut output = guest.try_clone().unwrap();
            spawn(move || {
                while output.write_all(&[0; 288 << 10]).is_ok() && !over {}
                let _ = output.shutdown(Shutdown::Write);
            });
            // More input too, and the container does not read it until its output is read. Then the client leaves. It
            // has to be close(): shutdown() on macOS does not wake the one who is stuck in write() at the other end.
            client.set_write_timeout(Some(Duration::from_millis(500))).unwrap();
            while client.write_all(&[0; 65536]).is_ok() {}
            assert!(done.try_recv().is_err());
            drop(client);
            assert!(done.recv_timeout(Duration::from_secs(5)).is_ok(), "the client is gone, but the connection to Linux stays, {over}");
            drop(guest);
        }
    }

    #[test]
    fn archives_come_plain() {
        let before = "GET /v1.47/containers/web/archive?path=%2Fx HTTP/1.1\r\nHost: api.moby.localhost\r\naccept-encoding: gzip, deflate\r\nUser-Agent: gzip\r\n\r\nAccept-Encoding: gzip\r\n";
        let mut request = before.as_bytes().to_vec();
        plain(&mut request);
        let after = before.replacen("gzip, deflate", &" ".repeat("gzip, deflate".len()), 1);
        assert_eq!(String::from_utf8(request).unwrap(), after);
    }

    #[test]
    fn stop_requests() {
        for path in [
            "/v1.47/containers/web/stop", "/v1.47/containers/web/restart?t=5", "/containers/web/kill?signal=SIGTERM",
            "/containers/web/stop?signal=INT&t=3",
        ] {
            assert_eq!(stopped("POST", path), Some("web"), "{path}");
        }
        for path in [
            "/containers/web/kill", "/containers/web/kill?signal=KILL", "/containers/web/start", "/containers/web",
            "/containers/json?all=1",
        ] {
            assert_eq!(stopped("POST", path), None, "{path}");
        }
        for path in ["/v1.51/containers/web/attach?stdin=1&stream=1", "/exec/12ab/start"] {
            assert!(talks(path), "{path}");
        }
        for path in [
            "/v1.51/exec/12ab/json", "/containers/web/start", "/containers/web/kill?signal=HUP", "/containers/web/archive?path=/",
            "/containers/attach/json",
        ] {
            assert!(!talks(path), "{path}");
        }
        // There is no need to flush to the disk early when nobody unmounts the files of the container.
        for (method, path) in [
            ("POST", "/v1.51/containers/web/stop"),
            ("POST", "/containers/web/restart?t=3"),
            ("DELETE", "/containers/web?force=1&v=1"),
            ("DELETE", "/containers/web?v=False&force=True"),
        ] {
            assert!(unmounts(method, path), "{method} {path}");
        }
        for (method, path) in [
            ("POST", "/containers/web/kill?signal=HUP"),
            ("DELETE", "/containers/web?v=1"),
            ("DELETE", "/containers/web?force=False"),
            ("DELETE", "/images/web?force=1"),
            ("GET", "/containers/web/stop"),
            ("POST", "/containers/stop/start"),
        ] {
            assert!(!unmounts(method, path), "{method} {path}");
        }
    }

    #[test]
    fn what_comes_into_a_container() {
        for (path, entry) in [
            ("/v1.51/containers/web/attach?stream=1&stdin=1", Some("containers/web")),
            ("/containers/web/archive?path=%2F", Some("containers/web")),
            ("/containers/web/kill?signal=TERM", Some("containers/web")),
            ("/v1.51/exec/0a1b/start", Some("exec/0a1b")),
            ("/exec/0a1b/json", Some("exec/0a1b")),
            ("/v1.51/containers/exec/attach", Some("containers/exec")),
            ("/v1.51/containers/exec/stop", None),
            ("/containers/exec/json", None),
            ("/images/exec/json", None),
            ("/containers/web/exec", None),
            ("/containers/web/stop", None),
            ("/containers/web/json", None),
            ("/containers/json?all=1", None),
            ("/_ping", None),
        ] {
            assert_eq!(leads_in(path).as_deref(), entry, "{path}");
        }
    }

    #[test]
    fn unhurried_requests() {
        for (path, expected) in [
            ("/v1.51/containers/web/stop", true),
            ("/containers/web/restart?t=", true),
            ("/containers/web/stop?signal=&t=", true),
            ("/containers/web/stop?t=0", false),
            ("/containers/web/restart?signal=HUP&t=5", false),
            ("/containers/web/stop?t=-1", false),
            ("/containers/web/stop?signal=INT", false),
            ("/containers/web/kill?signal=TERM", false),
            ("/containers/web/kill", false),
        ] {
            assert_eq!(unhurried(path), expected, "{path}");
        }
        assert!(leaves("/v1.51/containers/kill/stop?t=5") && leaves("/containers/web/restart"));
        assert!(!leaves("/v1.51/containers/web/kill?signal=TERM") && !leaves("/containers/web/kill"));
    }
}
