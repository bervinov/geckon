//! Requests to Docker, ours and the other one. The other one is behind a proxy, so we parse its answers ourselves and trust none.

use super::*;

/// Docker calculates volume sizes by visiting every file. If it is too slow, we copy without knowing them.
const SIZES_WAIT: Duration = Duration::from_secs(15);
/// How long we wait for the answer to an ordinary request.
const PATIENCE: Duration = Duration::from_secs(120);
pub(super) const BUFFER: usize = 256 * 1024;
/// The memory limit of a temporary container. Without one, everything it read would settle in the page cache of both virtual
/// machines and macOS would start swapping to the same disk. With a limit of 512 MB a 14 GB database took twice as long to read.
const ENOUGH: u64 = 3 << 30;

#[derive(Clone)]
pub(super) struct Docker {
    pub(super) socket: PathBuf,
    /// The beginning of every path: a version of answers that is the same for old and new Docker.
    pub(super) api: String,
    /// The memory limit of temporary containers in bytes, 0 means no limit.
    pub(super) enough: u64,
}

impl Docker {
    pub(super) fn connect(socket: &Path) -> Result<(Docker, Value)> {
        let mut docker = Docker { socket: socket.into(), api: String::new(), enough: 0 };
        let version = docker.ask("GET", "/version", &Value::Null, Duration::from_secs(10))?;
        let number = |key: &str| version[key].as_str()?.strip_prefix("1.")?.parse::<u32>().ok();
        let newest = number("ApiVersion").ok_or("this is not Docker")?;
        docker.api = format!("/v1.{}", 48.clamp(number("MinAPIVersion").unwrap_or(0).min(newest), newest));
        // A small virtual machine, such as Colima often has, can spare a quarter of its memory.
        docker.enough = docker.get("/info")?["MemTotal"].as_u64().map_or(0, |all| ENOUGH.min(all / 4));
        Ok((docker, version))
    }

    fn open(&self, method: &str, path: &str, headers: &str, body: &[u8], patience: Option<Duration>) -> Result<Answer> {
        let mut stream = http::connect(&self.socket)?;
        stream.set_read_timeout(patience)?;
        let length = body.len();
        let head = format!("{method} {}{path} HTTP/1.1\r\nHost: docker\r\n{headers}\r\nContent-Length: {length}\r\n\r\n", self.api);
        stream.write_all(&[head.as_bytes(), body].concat())?;
        Answer::new(stream)
    }

    /// An answer that will come as a stream of any length.
    pub(super) fn stream(&self, path: &str) -> Result<Answer> {
        self.open("GET", path, "Connection: close", b"", None)
    }

    pub(super) fn send_archive(&self, method: &str, path: &str) -> Result<String> {
        let mut answer = String::new();
        let headers = "Connection: close\r\nContent-Type: application/x-tar";
        self.open(method, path, headers, &copier_archive(), Some(PATIENCE))?.read_to_string(&mut answer)?;
        Ok(answer)
    }

    fn ask(&self, method: &str, path: &str, body: &Value, patience: Duration) -> Result<Value> {
        let body = if body.is_null() { String::new() } else { body.to_string() };
        let mut answer = String::new();
        let headers = "Connection: close\r\nContent-Type: application/json";
        let result = self
            .open(method, path, headers, body.as_bytes(), Some(patience))
            .and_then(|mut stream| Ok(stream.read_to_string(&mut answer)?));
        result.map_err(|error| match error.downcast_ref::<io::Error>() {
            Some(late) if late.kind() == ErrorKind::WouldBlock => format!("no answer in {} s", patience.as_secs()).into(),
            _ => error,
        })?;
        Ok(if answer.trim().is_empty() { Value::Null } else { serde_json::from_str(&answer)? })
    }

    pub(super) fn json(&self, method: &str, path: &str, body: &Value) -> Result<Value> {
        self.ask(method, path, body, PATIENCE)
    }

    pub(super) fn get(&self, path: &str) -> Result<Value> {
        self.json("GET", path, &Value::Null)
    }

    /// Volume sizes, if Docker manages to calculate them in time.
    pub(super) fn volume_sizes(&self) -> HashMap<String, u64> {
        let usage = self.ask("GET", "/system/df?type=volume", &Value::Null, SIZES_WAIT).unwrap_or_default();
        each(&usage["Volumes"]).filter_map(|volume| Some((text(&volume["Name"]).into(), volume["UsageData"]["Size"].as_u64()?))).collect()
    }

    /// A connection to the input and output of a container.
    pub(super) fn attach(&self, container: &str, streams: &str) -> Result<Answer> {
        let path = format!("/containers/{container}/attach?stream=1&stdout=1&stderr=1{streams}");
        self.open("POST", &path, "Connection: Upgrade\r\nUpgrade: tcp", b"", None)
    }

    /// Removes temporary things left after an interrupted import.
    pub(super) fn remove_leftovers(&self, all: bool) -> Result {
        let filter = encode(&json!({ "label": [LABEL] }).to_string());
        for container in each(&self.get(&format!("/containers/json?all=1&filters={filter}"))?) {
            // A running container at the source may belong to another geckon and will go away by itself.
            if all || container["State"] != "running" {
                let _ = self.json("DELETE", &format!("/containers/{}?force=1&v=1", text(&container["Id"])), &Value::Null);
            }
        }
        if all {
            for volume in each(&self.get(&format!("/volumes?filters={filter}"))?["Volumes"]) {
                self.json("DELETE", &format!("/volumes/{}", text(&volume["Name"])), &Value::Null)?;
            }
            let _ = self.json("DELETE", OWN_IMAGE, &Value::Null); // usually there is none
        }
        Ok(())
    }
}

/// An answer from Docker. There is a go-between before the other Docker: it may send the body in chunks and not close
/// the connection, so the headers decide where the end is.
pub(super) struct Answer {
    pub(super) stream: BufReader<Socket>,
    /// How much is left until the end of the body or chunk. FOREVER: until the connection is closed.
    pub(super) left: usize,
    pub(super) chunked: bool,
}

pub(super) const FOREVER: usize = usize::MAX;

impl Answer {
    /// Reads the headers. Docker's refusal is returned in its own words.
    pub(super) fn new(stream: UnixStream) -> Result<Answer> {
        let mut answer = Answer { stream: BufReader::with_capacity(BUFFER, Socket(stream)), left: FOREVER, chunked: false };
        let mut status = String::new();
        if answer.stream.read_line(&mut status)? == 0 {
            return Err(io::Error::from(ErrorKind::UnexpectedEof).into());
        }
        loop {
            let mut line = String::new();
            if answer.stream.read_line(&mut line)? <= 2 {
                break;
            }
            match line.to_ascii_lowercase().split_once(':').map(|(name, value)| (name, value.trim())) {
                Some(("content-length", length)) => answer.left = length.parse()?,
                Some(("transfer-encoding", "chunked")) => (answer.left, answer.chunked) = (0, true),
                _ => {}
            }
        }
        match status.split(' ').nth(1).unwrap_or_default() {
            "101" => (answer.left, answer.chunked) = (FOREVER, false), // now it is the container's input and output
            "204" => answer.left = 0,
            code if code.starts_with('2') => {}
            _ => {
                let mut body = String::new();
                answer.read_to_string(&mut body)?;
                let message = serde_json::from_str::<Value>(&body).ok().and_then(|body| Some(body["message"].as_str()?.to_string()));
                return Err(message.unwrap_or(format!("{} {body}", status.trim())).into());
            }
        }
        Ok(answer)
    }
}

impl BufRead for Answer {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        while self.chunked && self.left == 0 {
            let mut line = String::new();
            if self.stream.read_line(&mut line)? == 0 {
                return Err(ErrorKind::UnexpectedEof.into());
            }
            let line = line.trim();
            if line.is_empty() {
                continue; // the end of the previous chunk
            }
            self.left = usize::from_str_radix(line.split(';').next().unwrap_or(line), 16).map_err(|_| ErrorKind::InvalidData)?;
            self.chunked = self.left > 0;
        }
        if self.left == 0 {
            return Ok(&[]);
        }
        let data = self.stream.fill_buf()?;
        if data.is_empty() && self.left != FOREVER {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        Ok(&data[..data.len().min(self.left)])
    }

    fn consume(&mut self, size: usize) {
        self.stream.consume(size);
        if self.left != FOREVER {
            self.left -= size;
        }
    }
}

impl Read for Answer {
    fn read(&mut self, target: &mut [u8]) -> io::Result<usize> {
        let size = self.fill_buf()?.read(target)?;
        self.consume(size);
        Ok(size)
    }
}

/// Docker reports an error inside a successful answer too: with a line {"error": "..."}.
pub(super) fn check_messages(answer: &str) -> Result {
    let mut errors = answer.lines().filter_map(|line| serde_json::from_str::<Value>(line).ok()?["error"].as_str().map(String::from));
    errors.next_back().map_or(Ok(()), |error| Err(error.into()))
}

pub(super) fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}
