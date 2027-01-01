//! Running containers. The full list is not cheap for Docker: it asks containerd about every container again.
//! So after the first time we ask only about those that an event is about, otherwise the start of a large
//! project would slow itself down.

use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, ErrorKind},
    mem::take,
    os::unix::net::UnixStream,
    path::PathBuf,
    time::Duration,
};

use serde_json::{Value, json};

use crate::{
    Result,
    http::{self, Socket, each, encode},
};

pub struct Running {
    socket: PathBuf,
    /// The list has also those that do not run now.
    all: bool,
    events: BufReader<Socket>,
    /// The beginning of an event that has not come whole.
    line: Vec<u8>,
    /// In the same form as Docker gives it.
    pub list: Value,
}

impl Running {
    pub fn new(socket: PathBuf, all: bool) -> Result<Self> {
        let mut names = vec!["start", "die", "rename", "connect", "disconnect"];
        names.extend(["create", "destroy"].iter().filter(|_| all));
        let filter = json!({ "type": ["container", "network"], "event": names });
        // First the subscription, then the list, so that a container started between them is not lost.
        let events = http::open(&socket, "GET", &format!("/events?filters={}", encode(&filter.to_string())), "")?;
        let mut running = Running { socket, all, events, line: Vec::new(), list: Value::Null };
        running.renew()?;
        Ok(running)
    }

    /// If this socket is closed, the subscription ends, and its owner starts all over.
    pub fn handle(&self) -> Option<UnixStream> {
        self.events.get_ref().try_clone().ok()
    }

    /// Takes the whole list.
    pub fn renew(&mut self) -> Result {
        self.list = http::json(&self.socket, &format!("/containers/json?all={}", self.all))?;
        Ok(())
    }

    /// Waits for events and updates those they are about. false: nothing has happened.
    pub fn wait(&mut self, limit: Option<Duration>) -> Result<bool> {
        self.events.get_ref().set_read_timeout(limit)?;
        let mut touched = BTreeSet::new();
        // We ask in one go about all containers whose events have already come.
        while touched.is_empty() || self.events.buffer().contains(&b'\n') {
            match self.events.read_until(b'\n', &mut self.line) {
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(false),
                result => result?,
            };
            let event: Value = serde_json::from_slice(&take(&mut self.line))?; // the end of the stream is an error too
            let who = if event["Type"] == "network" { &event["Actor"]["Attributes"]["container"] } else { &event["Actor"]["ID"] };
            touched.extend(who.as_str().map(String::from)); // a new network has no containers yet
        }
        let filter = encode(&json!({ "id": touched }).to_string());
        let fresh = http::json(&self.socket, &format!("/containers/json?all={}&filters={filter}", self.all))?;
        let others = each(&self.list).filter(|container| !container["Id"].as_str().is_some_and(|id| touched.contains(id)));
        self.list = each(&fresh).chain(others).cloned().collect();
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        io::Write,
        os::unix::net::UnixListener,
        sync::{Arc, Mutex, mpsc::channel},
        thread,
    };

    use super::*;

    /// Docker gives the full list once, after that it is asked only about those that an event is about.
    #[test]
    fn only_the_touched_are_asked_about() {
        let socket = std::env::temp_dir().join(format!("geckon-running-{}", std::process::id()));
        let _ = fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        let container = |id: &str, name: &str| json!({ "Id": id, "Names": [name] });
        let alive = Arc::new(Mutex::new(vec![container("a1", "/a"), container("b1", "/b")]));
        let ((asked, questions), (subscribed, streams), docker) = (channel(), channel(), alive.clone());
        thread::spawn(move || {
            for mut client in listener.incoming().flatten() {
                let mut line = String::new();
                BufReader::new(&client).read_line(&mut line).unwrap();
                let path = line.split(' ').nth(1).unwrap().to_string();
                let about = |c: &&Value| !path.contains("filters") || path.contains(&format!("%22{}%22", c["Id"].as_str().unwrap()));
                let list: Value = docker.lock().unwrap().iter().filter(about).cloned().collect();
                let events = path.starts_with("/events");
                let _ = write!(client, "HTTP/1.0 200 OK\r\n\r\n{}", if events { String::new() } else { list.to_string() });
                let _ = asked.send(path);
                if events {
                    let _ = subscribed.send(client);
                }
            }
        });
        let event = |kind: &str, who: Value| json!({ "Type": kind, "Actor": who }).to_string() + "\n";
        let names = |running: &Running| each(&running.list).map(|c| c["Names"][0].as_str().unwrap().to_string()).collect::<Vec<_>>();
        let (soon, never) = (Some(Duration::from_millis(20)), Some(Duration::from_secs(5)));

        let mut running = Running::new(socket.clone(), false).unwrap();
        let mut stream = streams.recv().unwrap();
        let question = questions.recv().unwrap();
        assert!(question.starts_with("/events") && !question.contains("create"), "first the subscription");
        assert_eq!(questions.recv().unwrap(), "/containers/json?all=false");
        assert_eq!(names(&running), ["/a", "/b"]);
        assert!(!running.wait(soon).unwrap());

        // The event has not come whole.
        alive.lock().unwrap().push(container("c1", "/c"));
        let start = event("container", json!({ "ID": "c1" }));
        stream.write_all(&start.as_bytes()[..10]).unwrap();
        assert!(!running.wait(soon).unwrap());
        stream.write_all(&start.as_bytes()[10..]).unwrap();
        assert!(running.wait(never).unwrap());
        assert_eq!(names(&running), ["/c", "/a", "/b"]);
        let question = questions.recv().unwrap();
        assert!(question.contains("c1") && !question.contains("a1"), "{question}");

        // One has finished, another was renamed, a third was given a network: there is still only one question.
        *alive.lock().unwrap() = vec![container("b1", "/b2"), container("c1", "/c")];
        let network = json!({ "ID": "n1", "Attributes": { "container": "c1" } });
        let burst = event("container", json!({ "ID": "a1" })) + &event("container", json!({ "ID": "b1" })) + &event("network", network);
        let burst = event("network", json!({ "ID": "n2" })) + &burst; // a new one, it has no containers yet
        stream.write_all(burst.as_bytes()).unwrap();
        assert!(running.wait(never).unwrap());
        assert_eq!(names(&running), ["/b2", "/c"]);
        let question = questions.recv().unwrap();
        assert!(["a1", "b1", "c1"].iter().all(|id| question.contains(id)) && questions.try_recv().is_err(), "{question}");

        drop(stream);
        assert!(running.wait(never).is_err(), "the subscription has ended, it is time to begin anew");

        Running::new(socket.clone(), true).unwrap();
        assert!(questions.recv().unwrap().contains("%22create%22%2C%22destroy%22"));
        assert_eq!(questions.recv().unwrap(), "/containers/json?all=true");
        fs::remove_file(socket).unwrap();
    }
}
