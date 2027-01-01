//! docker logs of a big log. dockerd gives it out line by line, and the docker command prints it line by line too: more
//! than a second for 100 MB. So guest/modules/geckon-logs.c reads the whole log in Linux and sends it in large pieces.

use std::{
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    time::Duration,
};

use crate::{
    helper::Helper,
    home::Home,
    http::{Socket, connect, copy},
};

pub struct Logs {
    docker: PathBuf,
    helper: Helper,
}

impl Logs {
    pub fn new(home: &Home) -> Self {
        Logs { docker: home.vm_docker(), helper: Helper::new(home) }
    }

    /// Answers a client that asks for a log. None: the request has to go to Docker. Some(false): the answer broke off,
    /// and we must close the connection: then docker reports an error and does not take part of a log for all of it.
    pub fn answer(&self, request: &[u8], client: &mut Socket) -> Option<bool> {
        let (path, id, headers) = whole(request)?;
        let mut log = self.helper.open(&format!("logs {id}\n"), Duration::from_secs(5)).ok()??;
        // Headers and errors still come from Docker: we ask it for the same log, but without a single line.
        let mut docker = BufReader::new(Socket(connect(&self.docker).ok()?));
        let request = format!("GET {path}{id}/logs?stderr=1&stdout=1&tail=0 HTTP/1.1{headers}");
        docker.get_mut().write_all(request.as_bytes()).ok()?;
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            docker.read_line(&mut head).ok().filter(|&length| length > 0)?;
        }
        if !head.starts_with("HTTP/1.1 200 ") || !head.contains("\r\nTransfer-Encoding: chunked\r\n") {
            return None;
        }
        let mut end = Vec::new();
        let heard = client.write_all(head.as_bytes()).is_ok()
            && copy(&mut log, client, |chunk| {
                end.extend_from_slice(&chunk[chunk.len().saturating_sub(5)..]);
                end.drain(..end.len().saturating_sub(5));
            });
        Some(heard && end == b"0\r\n\r\n")
    }
}

/// The path up to the container id, the id and the headers, if this is docker logs NAME without flags. Lines of one
/// stream come in one frame. The docker command does not mind, but other programs may be used to one line per frame.
fn whole(request: &[u8]) -> Option<(&str, &str, &str)> {
    let (target, headers) = std::str::from_utf8(request.strip_prefix(b"GET ")?).ok()?.split_once(" HTTP/1.1")?;
    let (start, query) = target.split_once("/logs?")?;
    let (path, id) = start.split_at_checked(start.len().checked_sub(64)?)?;
    let plain = matches!(query, "stderr=1&stdout=1" | "stderr=1&stdout=1&tail=all") && path.ends_with("/containers/");
    // Nothing may follow the headers: the next request would go to Docker along with ours for the headers and get lost.
    let docker = headers.contains("\r\nUser-Agent: Docker-Client/") && headers.find("\r\n\r\n") == Some(headers.len().checked_sub(4)?);
    (plain && docker && id.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some((path, id, headers))
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::Read,
        os::unix::net::{UnixListener, UnixStream},
        sync::Arc,
    };

    use super::*;
    use crate::{docker::handle, projects::Projects, shortcuts::Shortcuts, threads::spawn};

    fn request(path: &str) -> String {
        format!("GET /v1.54/containers/{path} HTTP/1.1\r\nHost: api.moby.localhost\r\nUser-Agent: Docker-Client/29.8.2 (darwin)\r\n\r\n")
    }

    #[test]
    fn only_a_whole_log_for_the_docker_command() {
        let id = "a1".repeat(32);
        for path in [format!("{id}/logs?stderr=1&stdout=1"), format!("{id}/logs?stderr=1&stdout=1&tail=all")] {
            let request = request(&path);
            let (path, found, headers) = whole(request.as_bytes()).unwrap();
            assert_eq!((path, found), ("/v1.54/containers/", id.as_str()));
            assert!(headers.starts_with("\r\nHost: ") && headers.ends_with("(darwin)\r\n\r\n"));
        }
        let good = request(&format!("{id}/logs?stderr=1&stdout=1"));
        for query in [
            "stdout=1", "stderr=1", "follow=1&stderr=1&stdout=1", "stderr=1&stdout=1&tail=10", "stderr=1&stdout=1&timestamps=1",
            "since=5&stderr=1&stdout=1", "details=1&stderr=1&stdout=1",
        ] {
            assert!(whole(good.replace("stderr=1&stdout=1", query).as_bytes()).is_none(), "{query}");
        }
        for bad in [
            good.replace("Docker-Client/29.8.2", "docker-sdk-python/7"),
            good.replace("GET", "HEAD"),
            good.replace(&id, "web"),
            good.replace("a1a1", "x1a1"),
            good[..good.len() - 2].to_string(),
            good.repeat(2),
            format!("{good}{{}}"),
            good.replace("/logs?", "/json?"),
            good.replace("containers", "services"),
            String::new(),
        ] {
            assert!(whole(bad.as_bytes()).is_none(), "{bad}");
        }
    }

    /// The helper in Linux answers `log`, dockerd answers `docker`. Returns what the client got and dockerd was asked.
    fn ask(name: &str, log: &'static str, docker: &'static str, end: &str) -> (String, Vec<String>) {
        let home = Home(std::env::temp_dir().join(format!("geckon-log-{name}-{}", std::process::id())));
        home.create().unwrap();
        let (folder, asked) = (home.0.clone(), Arc::new(std::sync::Mutex::new(Vec::new())));
        for (socket, answer, list) in [(home.helper(), log, None), (home.vm_docker(), docker, Some(asked.clone()))] {
            let _ = fs::remove_file(&socket);
            let listener = UnixListener::bind(&socket).unwrap();
            spawn(move || {
                for mut client in listener.incoming().flatten() {
                    let (list, mut buffer) = (list.clone(), [0; 4096]);
                    spawn(move || {
                        while let Ok(length @ 1..) = client.read(&mut buffer) {
                            if let Some(list) = &list {
                                list.lock().unwrap().push(String::from_utf8_lossy(&buffer[..length]).into_owned());
                            }
                            let _ = client.write_all(answer.as_bytes());
                            if list.is_none() && answer != "no\n" {
                                return;
                            }
                        }
                    });
                }
            });
        }
        let ((mut client, near), guest) = (UnixStream::pair().unwrap(), UnixStream::connect(home.vm_docker()).unwrap());
        let (projects, shortcuts) = (Arc::new(Projects::new(Home(folder.clone()))), Shortcuts::new(&home));
        spawn(move || _ = handle(Socket(near), Socket(guest), &projects, &String::new, &shortcuts));
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        client.write_all(request(&format!("{}/logs?stderr=1&stdout=1", "a1".repeat(32))).as_bytes()).unwrap();
        let (mut got, mut buffer) = (Vec::new(), [0; 4096]);
        while !got.ends_with(end.as_bytes()) || end.is_empty() {
            match client.read(&mut buffer).unwrap() {
                0 => break,
                length => got.extend_from_slice(&buffer[..length]),
            }
        }
        if !end.is_empty() {
            // The connection still works: the next request gets an answer from Docker.
            client.write_all(b"GET /v1.54/info HTTP/1.1\r\n\r\n").unwrap();
            client.read_exact(&mut buffer[..docker.len()]).unwrap();
            assert_eq!(&buffer[..docker.len()], docker.as_bytes());
        }
        fs::remove_dir_all(folder).unwrap();
        let asked = asked.lock().unwrap().clone();
        (String::from_utf8(got).unwrap(), asked)
    }

    const EMPTY: &str = "HTTP/1.1 200 OK\r\nServer: Docker\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n";

    #[test]
    fn a_big_log_comes_from_the_helper() {
        let (got, asked) = ask("big", "ok\n5\r\nhello\r\n0\r\n\r\n", EMPTY, "0\r\n\r\n");
        assert_eq!(got, EMPTY.replace("0\r\n\r\n", "5\r\nhello\r\n0\r\n\r\n"));
        assert!(
            asked[0].contains("/logs?stderr=1&stdout=1&tail=0 HTTP/1.1\r\nHost: ") && asked[0].ends_with("(darwin)\r\n\r\n"),
            "{asked:?}"
        );
        assert_eq!(asked.len(), 2);
    }

    #[test]
    fn docker_answers_itself_when_the_helper_does_not() {
        for (name, log, docker) in [
            ("small", "no\n", "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nsmall"),
            ("dead", "", "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nsmall"),
            ("gone", "ok\n5\r\nhello\r\n0\r\n\r\n", "HTTP/1.1 404 Not Found\r\nContent-Length: 5\r\n\r\nsmall"),
        ] {
            let (got, asked) = ask(name, log, docker, "small");
            assert_eq!(got, docker, "{name}");
            assert!(asked.iter().any(|request| request.contains("/logs?stderr=1&stdout=1 HTTP/1.1\r\n")), "{name}: {asked:?}");
        }
    }

    #[test]
    fn a_broken_log_is_not_taken_for_a_whole_one() {
        let (got, _) = ask("broken", "ok\n5\r\nhello\r\n", EMPTY, "");
        assert_eq!(got, EMPTY.replace("0\r\n\r\n", "5\r\nhello\r\n"), "there is no end, and the connection is closed");
    }
}
