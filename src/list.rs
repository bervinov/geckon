//! docker ps. For every container dockerd asks containerd 28 times whether another image has got the name of its image.
//! With 20 containers that is 25 ms. So geckon remembers the last answer and gives it as long as it is sure that dockerd would
//! now answer the same. If anything is off, dockerd answers itself: a wrong list is worse than a slow one.
//!
//! Why it is sure. The helper in Linux takes a fingerprint (list in guest/modules/geckon-helper.c). The same one, the same list:
//! - dockerd makes the list from copies of the containers in memory. To change a copy, it creates a new file, puts it in place
//!   of config.v2.json, and only then changes the copy (CheckpointTo in daemon/container/container.go, moby 29.10.2).
//! - The name of the image comes from the database of containerd, and every write to it has a number of its own.
//! - Only the health changes without a file (CommitInMemory in daemon/health.go). We ask dockerd itself about that.
//! - "Up 5 minutes" is calculated by the clock of Linux, the same way as in daemon/container/state.go.
//!
//! dockerd itself tells whether it is alive: we ask a question that it answers with an empty list, without containerd.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{self, BufRead, BufReader, ErrorKind, Read, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::{
    helper::Helper,
    home::Home,
    http::{self, Socket, connect},
    projects::Projects,
    threads::{lock, spawn},
};

/// We remember this many lists: docker ps, docker ps -a and the same for programs with another version of the API.
const LISTS: usize = 4;
/// A longer list is not remembered: it has more than a thousand containers.
const LONG: usize = 4 << 20;
/// And an answer longer than this we do not even read to the end, the client gets it directly. Linux
/// names the length, and it cannot be trusted: the service would take as much memory as it was told.
const LARGEST: usize = 64 << 20;
/// We keep this many spare connections to dockerd.
const SPARE: usize = 2;
/// No answer within a second: the helper hangs. Then we do without it for a minute, or every docker ps would wait.
const PATIENCE: Duration = Duration::from_secs(1);
const REST: Duration = Duration::from_secs(60);
/// There is no container without a name, so a list with this filter is always empty.
const NOBODY: &str = "?filters=%7B%22name%22%3A%7B%22%5E%24%22%3Atrue%7D%7D";

pub struct List {
    docker: PathBuf,
    helper: Helper,
    hung: Mutex<Option<Instant>>,
    on: bool,
    /// Whether to answer docker stats --no-stream in 0.2 s, see stats.rs.
    pub quick_stats: bool,
    /// Free connections to dockerd.
    free: Mutex<Vec<BufReader<Socket>>>,
    /// The last answers by the path of the request.
    kept: Mutex<HashMap<String, Arc<Kept>>>,
    known: Mutex<Known>,
}

/// The fingerprint and the clock of Linux, both looked at before anything else.
struct Fingerprint {
    clock: i64,
    mark: String,
}

#[derive(Default)]
struct Known {
    /// Which dockerd we have asked about its settings, and whether they suit us.
    engine: String,
    usual: bool,
    /// The containers by their lines in the fingerprint.
    containers: HashMap<String, Arc<Container>>,
}

/// An answer of dockerd, cut where it has a time in it.
struct Kept {
    mark: String,
    parts: Vec<(String, Status)>,
    rest: String,
    /// What to ask dockerd before giving this again, and whose health will be in the answers.
    question: String,
    live: Vec<Live>,
}

/// A container as it is written on the disk, and so in the copy from which dockerd makes the list.
struct Container {
    id: String,
    running: bool,
    /// dockerd checks its health, and what the disk says about it is out of date.
    live: bool,
    visible: String,
    health: Health,
    /// None: not a good time to remember, the container is being restarted or removed.
    status: Option<Status>,
}

/// Status without the time: what stands before it, the moment it counts from, and what stands after.
#[derive(Clone)]
struct Status {
    before: String,
    since: Option<i64>,
    after: String,
}

/// The state, and how many checks in a row have failed.
type Health = (String, i64);

struct Live {
    container: Arc<Container>,
    health: Health,
    /// When the last check began.
    last: Option<i64>,
}

impl List {
    pub fn new(home: &Home) -> Arc<Self> {
        let on = |setting: Option<String>| setting.as_deref() != Some("off");
        Arc::new(List {
            docker: home.vm_docker(),
            helper: Helper::new(home),
            hung: Mutex::default(),
            on: on(home.setting("quick_ps")),
            quick_stats: on(home.setting("quick_stats")),
            free: Mutex::default(),
            kept: Mutex::default(),
            known: Mutex::default(),
        })
    }

    /// Answers docker ps and docker ps -a. None: the request has to go to Docker. Some(false): the client has left.
    pub fn answer(self: &Arc<Self>, request: &[u8], client: &mut Socket, projects: &Projects) -> Option<bool> {
        let path = plain(request).filter(|_| self.on)?;
        projects.inform_all();
        if projects.recovering() {
            return None; // such an answer needs more corrections (see mend in src/projects/portrait.rs)
        }
        let sleepers = projects.sleepers();
        let look = self.look()?;
        let kept = lock(&self.kept).get(path).cloned();
        if let Some(kept) = kept.filter(|kept| kept.mark == look.mark) {
            if let Some((head, body)) = self.again(&kept, look.clock) {
                return Some(client.write_all(whole(&head, &projects.portray(body, sleepers)).as_bytes()).is_ok());
            }
            lock(&self.kept).remove(path); // or every docker ps would wait for a busy container again
        }
        let (head, body) = self.ask(request, 1, Duration::from_secs(60)).ok()?.pop()?;
        if projects.recovering() {
            return None;
        }
        let (list, path) = (self.clone(), path.to_string());
        let heard = client.write_all(whole(&head, &projects.portray(body.clone(), sleepers)).as_bytes()).is_ok();
        spawn(move || _ = list.keep(path, &look, &body));
        Some(heard)
    }

    fn look(&self) -> Option<Fingerprint> {
        if lock(&self.hung).is_some_and(|since| since.elapsed() < REST) {
            return None;
        }
        let begin = Instant::now();
        let text = self.helper.lines("list\n", PATIENCE);
        if text.is_err() && begin.elapsed() >= PATIENCE {
            *lock(&self.hung) = Some(Instant::now());
        }
        let text = text.ok()??;
        let (clock, mark) = text.split_once('\n')?;
        Some(Fingerprint { clock: clock.parse().ok()?, mark: mark.into() })
    }

    /// The last answer with the new time, if dockerd answers and the health of the containers is the same.
    fn again(&self, kept: &Kept, clock: i64) -> Option<(String, String)> {
        let mut answers = self.question(kept.question.as_bytes(), kept.live.len())?;
        let (head, _) = answers.next()?;
        if !kept.live.iter().zip(answers).all(|(live, (_, info))| live.same(&info, clock)) {
            return None;
        }
        let mut body: String = kept.parts.iter().flat_map(|(before, status)| [before.clone(), status.at(clock)]).collect();
        body += &kept.rest;
        Some((head, body))
    }

    /// The answers to the empty list and to the questions about health. While a container is busy (docker cp, docker start),
    /// docker inspect waits and docker ps does not, so we do not wait either.
    fn question(&self, question: &[u8], live: usize) -> Option<std::vec::IntoIter<(String, String)>> {
        let answers = self.ask(question, 1 + live, Duration::from_millis(if live > 0 { 100 } else { 5000 })).ok()?;
        (answers[0].1 == "[]\n").then(|| answers.into_iter())
    }

    /// Remembers an answer of dockerd before which `look` was seen, if all of it agrees with what is on the disk.
    fn keep(&self, path: String, look: &Fingerprint, body: &str) -> Option<()> {
        let mut known = self.known.try_lock().ok().filter(|_| body.len() < LONG)?;
        let engine = look.mark.trim_end().lines().last()?;
        if known.engine != engine {
            // With other settings (data-root, userns-remap, the old image store) the data is
            // not where we look, and a plugin for authorization has to see every request.
            let info = http::json(&self.docker, "/info").ok()?;
            let images = json!(["driver-type", "io.containerd.snapshotter.v1"]);
            known.usual = info["DockerRootDir"] == "/var/lib/docker"
                && info["DriverStatus"].as_array().is_some_and(|status| status.contains(&images))
                && info["Plugins"]["Authorization"].as_array().is_none_or(Vec::is_empty);
            known.engine = engine.into();
        }
        if !known.usual {
            return None;
        }
        let lines = || look.mark.lines().filter(|line| line.find(' ') == Some(64));
        let read = |line: &str| self.helper.lines(&format!("config {}\n", &line[..64]), Duration::from_secs(1)).ok()?;
        let containers: HashMap<&str, Arc<Container>> = lines()
            .filter_map(|line| {
                Some((line, known.containers.get(line).cloned().or_else(|| Container::new(&line[..64], &read(line)?).map(Arc::new))?))
            })
            .collect();
        // The line is still the same, so the file we have read is the right one.
        let later = self.look()?;
        let still: HashSet<&str> = later.mark.lines().collect();
        known.containers = containers
            .iter()
            .filter(|(line, _)| still.contains(*line))
            .map(|(line, container)| (line.to_string(), container.clone()))
            .collect();
        if later.mark != look.mark || containers.len() != lines().count() {
            return None;
        }

        let ids: HashMap<&str, &Arc<Container>> = containers.values().map(|container| (container.id.as_str(), container)).collect();
        let entries: Vec<Value> = serde_json::from_str(body).ok()?;
        let listed = entries.iter().map(|entry| ids.get(entry["Id"].as_str()?).copied()).collect::<Option<Vec<_>>>()?;
        if listed.len() != containers.values().filter(|container| container.running || path.contains('?')).count() {
            return None;
        }
        let mut question = format!("GET {}{NOBODY} HTTP/1.1\r\nHost: docker\r\n\r\n", path.split('?').next()?);
        let live: Vec<_> = listed.iter().copied().filter(|container| container.live).collect();
        live.iter().for_each(|container| question += &format!("GET /containers/{}/json HTTP/1.1\r\nHost: docker\r\n\r\n", container.id));
        let answers = self.question(question.as_bytes(), live.len())?.skip(1);
        let live = live.into_iter().zip(answers).map(|(container, (_, info))| {
            let (health, checks) = container.examine(&info)?;
            Some(Live { container: container.clone(), health, last: checks.last().map(|check| check.0) })
        });
        let live = live.collect::<Option<Vec<_>>>()?;

        let (mut healths, mut parts, mut rest) = (live.iter().map(|live| &live.health), Vec::new(), body);
        for (entry, container) in entries.iter().zip(listed) {
            let health = if container.live { healths.next()? } else { &container.health };
            let status = container.status(health)?;
            let text = entry["Status"].as_str()?;
            let seen =
                visible(&entry["Names"], &entry["State"], listed_ports(&entry["Ports"]), &entry["NetworkSettings"], &entry["HostConfig"]);
            let healthy = entry["Health"].is_null() || entry["Health"] == json!({"Status": health.0, "FailingStreak": health.1});
            if seen != container.visible || !healthy || ![look.clock, later.clock].iter().any(|&clock| status.at(clock) == text) {
                return None;
            }
            // A label can be called Status too, but no brace ever follows it.
            let at = rest.find(&format!("\"Status\":\"{text}\",\"HostConfig\":{{"))? + "\"Status\":\"".len();
            parts.push((rest[..at].to_string(), status));
            rest = &rest[at + text.len()..];
        }
        let mut kept = lock(&self.kept);
        if kept.len() >= LISTS && !kept.contains_key(&path) {
            kept.clear();
        }
        kept.insert(path, Arc::new(Kept { mark: later.mark, parts, rest: rest.to_string(), question, live }));
        Some(())
    }

    /// Hands dockerd several requests at once and waits for the answer to each.
    pub fn ask(&self, requests: &[u8], count: usize, limit: Duration) -> io::Result<Vec<(String, String)>> {
        let old = lock(&self.free).pop();
        match old.map(|old| self.pass(old, requests, count, limit)) {
            Some(Err(error)) if !matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::InvalidData) => {} // dockerd was restarted
            Some(answers) => return answers,
            None => {}
        }
        let docker = Socket(connect(&self.docker)?);
        docker.widen();
        self.pass(BufReader::new(docker), requests, count, limit)
    }

    /// The connection stays only if all answers have come: what is left would pass for the answer to the next question.
    fn pass(&self, mut docker: BufReader<Socket>, requests: &[u8], count: usize, limit: Duration) -> io::Result<Vec<(String, String)>> {
        docker.get_ref().set_read_timeout(Some(limit))?;
        docker.get_mut().write_all(requests)?;
        let answers = (0..count).map(|_| reply(&mut docker)).collect::<io::Result<_>>()?;
        let mut free = lock(&self.free);
        if free.len() < SPARE {
            free.push(docker);
        }
        Ok(answers)
    }
}

impl Container {
    /// From two lines: config.v2.json and hostconfig.json.
    fn new(id: &str, files: &str) -> Option<Self> {
        let mut files = files.lines().map(|line| serde_json::from_str::<Value>(line).ok());
        let (config, host) = (files.next()??, files.next()??);
        let state = &config["State"];
        let is = |key: &str| state[key] == true;
        let since = |before: &str, key: &str, after: &str| {
            Some(Status { before: before.into(), since: Some(moment(state[key].as_str()?)?), after: after.into() })
        };
        let (kind, status) = match () {
            _ if is("Restarting") || is("Dead") => ("", None),
            _ if is("Running") && is("Paused") => ("paused", since("Up ", "StartedAt", " (Paused)")),
            _ if is("Running") => ("running", since("Up ", "StartedAt", "")),
            _ if state["StartedAt"] == "0001-01-01T00:00:00Z" => {
                ("created", Some(Status { before: "Created".into(), since: None, after: String::new() }))
            }
            _ => ("exited", since(&format!("Exited ({}) ", state["ExitCode"]), "FinishedAt", " ago")),
        };
        let settings = &config["NetworkSettings"];
        Some(Container {
            id: id.into(),
            running: is("Running"),
            live: kind == "running" && !state["Health"].is_null(),
            visible: visible(&json!([config["Name"]]), &json!(kind), published(&settings["Ports"]), settings, &host),
            health: health(state),
            status,
        })
    }

    fn status(&self, health: &Health) -> Option<Status> {
        let mut status = self.status.clone()?;
        match health.0.as_str() {
            "starting" if self.live => status.after = " (health: starting)".into(),
            other if self.live => status.after = format!(" ({other})"),
            _ => {}
        }
        Some(status)
    }

    /// The health by docker inspect, and for each of the last checks when it began and whether it passed. None: the rest
    /// of the container is not as it is on the disk.
    fn examine(&self, info: &str) -> Option<(Health, Vec<(i64, bool)>)> {
        let info: Value = serde_json::from_str(info).ok()?;
        let (state, settings) = (&info["State"], &info["NetworkSettings"]);
        let seen = visible(&json!([info["Name"]]), &state["Status"], published(&settings["Ports"]), settings, &info["HostConfig"]);
        let checks = state["Health"]["Log"].as_array().into_iter().flatten();
        let checks = checks.map(|check| Some((moment(check["Start"].as_str()?)?, check["ExitCode"] == 0))).collect::<Option<_>>()?;
        (info["Id"] == self.id && seen == self.visible).then(|| (health(state), checks))
    }
}

impl Live {
    /// Whether it was like this at the moment `clock` too. A check changes the health as soon as it ends, so after new ones
    /// the same health now proves nothing. But with two good ones in a row it has been healthy since the second began.
    fn same(&self, info: &str, clock: i64) -> bool {
        self.container.examine(info).is_some_and(|(health, checks)| {
            health == self.health
                && (checks.last().map(|check| check.0) == self.last
                    || matches!(checks[..], [.., (_, true), (start, true)] if start < clock))
        })
    }
}

impl Status {
    fn at(&self, clock: i64) -> String {
        format!("{}{}{}", self.before, self.since.map(|since| duration(clock - since)).unwrap_or_default(), self.after)
    }
}

/// The path of the request, if it is docker ps or docker ps -a without other options, came whole and nothing follows.
fn plain(request: &[u8]) -> Option<&str> {
    let path = address(request)?;
    let (version, query) = path.split_once("/containers/json")?;
    ((version.is_empty() || minor(version).is_some()) && matches!(query, "" | "?all=1" | "?all=true")).then_some(path)
}

/// The second half of the API version: 52 in /v1.52.
pub fn minor(version: &str) -> Option<u32> {
    version.strip_prefix("/v1.").filter(|minor| minor.bytes().all(|byte| byte.is_ascii_digit()))?.parse().ok()
}

/// The address of a GET request, if there are only usual headers, it has come completely, and nothing follows it.
pub fn address(request: &[u8]) -> Option<&str> {
    let (path, headers) = std::str::from_utf8(request.strip_prefix(b"GET ")?).ok()?.split_once(" HTTP/1.1\r\n")?;
    let headers: Vec<_> = headers.strip_suffix("\r\n\r\n")?.split("\r\n").map(|line| line.split_once(':')).collect::<Option<_>>()?;
    let is = |name: &str, wanted: &str| name.eq_ignore_ascii_case(wanted);
    let usual = headers.iter().all(|(name, value)| {
        let value = value.trim();
        let known = ["User-Agent", "Accept", "Accept-Encoding"].iter().any(|known| is(name, known));
        value.bytes().all(|byte| (b' '..0x7f).contains(&byte))
            && (known
                || is(name, "Connection") && is(value, "keep-alive")
                || is(name, "Host") && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || b".-:".contains(&byte)))
    });
    let one = headers.iter().filter(|(name, _)| is(name, "Host")).count() == 1;
    (usual && one).then_some(path)
}

/// The headers of the answer except the length, and the body. Anything but success is an error: let Docker report it.
fn reply(docker: &mut BufReader<Socket>) -> io::Result<(String, String)> {
    let odd = || io::Error::from(ErrorKind::InvalidData);
    let line = |docker: &mut BufReader<Socket>| -> io::Result<String> {
        let mut line = String::new();
        docker.read_line(&mut line)?;
        Ok(line.strip_suffix("\r\n").ok_or(ErrorKind::UnexpectedEof)?.to_string())
    };
    let (mut head, mut length) = (line(docker)?, None);
    if !head.starts_with("HTTP/1.1 200 ") {
        return Err(odd());
    }
    loop {
        match line(docker)?.as_str() {
            "" => break,
            "Transfer-Encoding: chunked" => length = Some(None),
            other => match other.strip_prefix("Content-Length: ") {
                Some(size) => length = Some(Some(size.parse().map_err(|_| odd())?)),
                None => head = head + "\r\n" + other,
            },
        }
    }
    let mut body = Vec::new();
    let mut take = |docker: &mut BufReader<Socket>, size: usize| {
        let begin = body.len();
        if size > LARGEST - begin {
            return Err(odd());
        }
        body.resize(begin + size, 0);
        docker.read_exact(&mut body[begin..])
    };
    match length.ok_or_else(odd)? {
        Some(size) => take(docker, size)?,
        None => loop {
            let size = usize::from_str_radix(&line(docker)?, 16).map_err(|_| odd())?;
            take(docker, size)?;
            if !line(docker)?.is_empty() {
                return Err(odd());
            }
            if size == 0 {
                break;
            }
        },
    }
    Ok((head, String::from_utf8(body).map_err(|_| odd())?))
}

pub fn whole(head: &str, body: &str) -> String {
    format!("{head}\r\nContent-Length: {}\r\n\r\n{body}", body.len())
}

/// Everything docker ps shows about a container that can change after it was created, except time, health and image.
fn visible(names: &Value, state: &Value, mut ports: Vec<String>, settings: &Value, host: &Value) -> String {
    const SHOWN: [&str; 10] = [
        "EndpointID", "Gateway", "GlobalIPv6Address", "GlobalIPv6PrefixLen", "GwPriority", "IPAddress", "IPPrefixLen", "IPv6Gateway",
        "MacAddress", "NetworkID",
    ];
    ports.sort();
    let networks = settings["Networks"].as_object().into_iter().flatten().filter(|(_, network)| !network.is_null());
    let networks: BTreeMap<_, _> = networks
        .map(|(name, network)| {
            let own = &network["IPAMConfig"];
            (name, (SHOWN.map(|key| &network[key]), text(&own["IPv4Address"]), text(&own["IPv6Address"])))
        })
        .collect();
    json!([names, state, ports, networks, host["NetworkMode"]]).to_string()
}

/// The ports in the list: [{"IP": "0.0.0.0", "PrivatePort": 80, "PublicPort": 8080, "Type": "tcp"}].
fn listed_ports(ports: &Value) -> Vec<String> {
    let port = |port: &Value| {
        format!("{} {} {} {}", text(&port["IP"]), port["PublicPort"].as_u64().unwrap_or_default(), port["PrivatePort"], text(&port["Type"]))
    };
    ports.as_array().into_iter().flatten().map(port).collect()
}

/// The same in the network settings: {"80/tcp": [{"HostIp": "0.0.0.0", "HostPort": "8080"}], "90/udp": null}.
fn published(ports: &Value) -> Vec<String> {
    let mut all = Vec::new();
    for (name, places) in ports.as_object().into_iter().flatten() {
        let (port, kind) = name.split_once('/').unwrap_or((name, "tcp"));
        match places.as_array().filter(|places| !places.is_empty()) {
            None => all.push(format!(" 0 {port} {kind}")),
            Some(places) => all.extend(places.iter().map(|place| {
                let public = Some(text(&place["HostPort"])).filter(|public| !public.is_empty()).unwrap_or("0");
                format!("{} {public} {port} {kind}", text(&place["HostIp"]))
            })),
        }
    }
    all
}

/// A container without a health check is "none" in the list.
fn health(state: &Value) -> Health {
    let health = &state["Health"];
    let status =
        if health.is_null() { "none" } else { Some(text(&health["Status"])).filter(|status| !status.is_empty()).unwrap_or("unhealthy") };
    (status.into(), health["FailingStreak"].as_i64().unwrap_or_default())
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// Nanoseconds since 1970. Go writes time like this: 2026-12-24T18:30:05.12Z or, in the health log, 2026-12-24T20:30:05.12+02:00.
fn moment(text: &str) -> Option<i64> {
    fn numbers<const N: usize>(text: &str, mark: char) -> Option<[i64; N]> {
        text.split(mark).map(|part| part.parse().ok()).collect::<Option<Vec<_>>>()?.try_into().ok()
    }
    let (date, time) = text.split_once('T')?;
    let (time, zone) = time.split_at(time.find(['Z', '+', '-'])?);
    let ahead = match zone.strip_prefix('-') {
        _ if zone == "Z" => 0,
        Some(behind) => -numbers(behind, ':').map(|[hours, minutes]: [i64; 2]| hours * 60 + minutes)?,
        None => numbers(&zone[1..], ':').map(|[hours, minutes]: [i64; 2]| hours * 60 + minutes)?,
    };
    let (time, fraction) = time.split_once('.').unwrap_or((time, "0"));
    let ([year, month, day], [hours, minutes, seconds]) = (numbers(date, '-')?, numbers(time, ':')?);
    let nanos: i64 = format!("{fraction:0<9}").parse().ok().filter(|_| fraction.len() <= 9)?;
    // The year begins in March: then the extra day of a leap year is the last one and does not disturb the months.
    let (year, month) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
    let days = 365 * year + year / 4 - year / 100 + year / 400 + (153 * month + 2) / 5 + day - 719_469;
    (((days * 24 + hours) * 60 + minutes - ahead) * 60 + seconds).checked_mul(1_000_000_000)?.checked_add(nanos)
}

/// Like HumanDuration in github.com/docker/go-units.
fn duration(nanos: i64) -> String {
    let seconds = nanos / 1_000_000_000;
    let (minutes, hours) = (seconds / 60, (seconds + 1800) / 3600);
    match () {
        _ if seconds < 1 => "Less than a second".into(),
        _ if seconds == 1 => "1 second".into(),
        _ if seconds < 60 => format!("{seconds} seconds"),
        _ if minutes == 1 => "About a minute".into(),
        _ if minutes < 60 => format!("{minutes} minutes"),
        _ if hours == 1 => "About an hour".into(),
        _ if hours < 48 => format!("{hours} hours"),
        _ if hours < 24 * 14 => format!("{} days", hours / 24),
        _ if hours < 24 * 60 => format!("{} weeks", hours / 24 / 7),
        _ if hours < 24 * 365 * 2 => format!("{} months", hours / 24 / 30),
        _ => format!("{} years", seconds / 3600 / 24 / 365),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        os::unix::net::{UnixListener, UnixStream},
        thread::sleep,
    };

    use super::*;
    use crate::{docker::handle, logs::Logs, shortcuts::Shortcuts};

    const MINUTE: i64 = 60_000_000_000;

    /// A fake container. Its number is one letter repeated, `version` tells which file with its settings this is.
    #[derive(Clone)]
    struct Fake {
        id: char,
        names: Vec<&'static str>,
        version: u32,
        folder: u32,
        state: Value,
        port: u16,
        network: &'static str,
        labels: &'static str,
        image: &'static str,
        /// What dockerd knows about the health while the disk does not have it yet.
        fresh: Option<Value>,
    }

    impl Fake {
        fn new(id: char, name: &'static str) -> Self {
            let state = json!({"Running": true, "Paused": false, "Restarting": false, "Dead": false, "ExitCode": 0, "StartedAt": "2026-12-24T18:00:00.5Z", "FinishedAt": "0001-01-01T00:00:00Z", "Health": null});
            Fake {
                id,
                names: vec![name],
                version: 1,
                folder: 1,
                state,
                port: 8080,
                network: "10.0.0.2",
                labels: "{}",
                image: "redis",
                fresh: None,
            }
        }

        fn sick(mut self, health: Value) -> Self {
            self.state["Health"] = json!({"Status": "starting", "FailingStreak": 0, "Log": null});
            self.fresh = Some(health);
            self
        }

        fn id(&self) -> String {
            self.id.to_string().repeat(64)
        }

        fn settings(&self) -> Value {
            json!({"Ports": {"80/tcp": [{"HostIp": "0.0.0.0", "HostPort": self.port.to_string()}, {"HostIp": "::", "HostPort": self.port.to_string()}], "90/udp": null},
                "Networks": {"bridge": {"IPAMConfig": null, "Aliases": ["different here and there"], "IPAddress": self.network, "NetworkID": "1", "GwPriority": 0}}})
        }

        fn files(&self) -> String {
            let config = json!({"ID": self.id(), "Name": self.names[0], "State": self.state, "NetworkSettings": self.settings()});
            format!("{config}\n{}\n", json!({"NetworkMode": "bridge"}))
        }

        fn live(&self) -> Value {
            self.fresh.clone().unwrap_or(self.state["Health"].clone())
        }

        fn inspect(&self) -> String {
            let mut state = self.state.clone();
            (state["Status"], state["Health"]) = (json!(self.kind()), self.live());
            json!({"Id": self.id(), "Name": self.names[0], "State": state, "NetworkSettings": self.settings(), "HostConfig": {"NetworkMode": "bridge"}}).to_string() + "\n"
        }

        fn kind(&self) -> &'static str {
            match () {
                _ if self.state["Restarting"] == true => "restarting",
                _ if self.state["Paused"] == true => "paused",
                _ if self.state["Running"] == true => "running",
                _ => "exited",
            }
        }

        /// The fields are in the order of Docker. The minutes here are 2 to 59.
        fn entry(&self, clock: i64) -> String {
            let since = |key: &str| (clock - moment(self.state[key].as_str().unwrap()).unwrap()) / MINUTE;
            let health = self.live();
            let (word, streak) = (health["Status"].as_str().unwrap_or("none"), health["FailingStreak"].as_i64().unwrap_or(0));
            let status = match self.kind() {
                "running" if word == "none" => format!("Up {} minutes", since("StartedAt")),
                "running" => format!("Up {} minutes ({}{word})", since("StartedAt"), if word == "starting" { "health: " } else { "" }),
                "paused" => format!("Up {} minutes (Paused)", since("StartedAt")),
                "restarting" => "Restarting (1) 5 seconds ago".into(),
                _ => format!("Exited ({}) {} minutes ago", self.state["ExitCode"], since("FinishedAt")),
            };
            format!(
                r#"{{"Id":"{}","Names":{},"Image":"{}","Ports":[{{"PrivatePort":90,"Type":"udp"}},{{"IP":"::","PrivatePort":80,"PublicPort":{port},"Type":"tcp"}},{{"IP":"0.0.0.0","PrivatePort":80,"PublicPort":{port},"Type":"tcp"}}],"Labels":{},"State":"{}","Status":"{status}","HostConfig":{{"NetworkMode":"bridge"}},"Health":{{"Status":"{word}","FailingStreak":{streak}}},"NetworkSettings":{{"Networks":{{"bridge":{{"IPAMConfig":null,"Aliases":null,"IPAddress":"{}","NetworkID":"1","GwPriority":0}}}}}},"Mounts":[]}}"#,
                self.id(),
                json!(self.names),
                self.image,
                self.labels,
                self.kind(),
                self.network,
                port = self.port
            )
        }
    }

    struct World {
        clock: i64,
        fakes: Vec<Fake>,
        /// What dockerd makes the list from, if its copies have not changed yet.
        copies: Option<Vec<Fake>>,
        images: u64,
        engine: [u64; 2],
        info: Value,
        asked: Vec<String>,
        /// What happens right after the list, which requests dockerd does not answer, and whether it is down for good.
        then: Option<fn(&mut World)>,
        silent: &'static str,
        dead: bool,
    }

    type Change = fn(&mut World);

    impl World {
        fn list(&self, all: bool) -> String {
            let fakes = self.copies.as_ref().unwrap_or(&self.fakes).iter().filter(|fake| all || fake.state["Running"] == true);
            format!("[{}]\n", fakes.map(|fake| fake.entry(self.clock)).collect::<Vec<_>>().join(","))
        }

        fn helper(&self, command: &str) -> String {
            if let Some(id) = command.strip_prefix("config ") {
                return self.fakes.iter().find(|fake| fake.id() == id).map_or("no\n".into(), |fake| format!("ok\n{}\n", fake.files()));
            }
            if command != "list" {
                return "no\n".into();
            }
            let lines: String = self.fakes.iter().map(|fake| format!("{} {} {}\n", fake.id(), fake.version, fake.folder)).collect();
            format!("ok\n{}\n{lines}images {}\ncontainerd {}\ndockerd {}\n\n", self.clock, self.images, self.engine[0], self.engine[1])
        }

        /// An answer of dockerd: a big list comes in chunks.
        fn docker(&mut self, path: &str) -> String {
            if self.dead {
                return String::new();
            }
            self.asked.push(path.into());
            let id = path.split('/').nth(2).unwrap_or_default();
            let body = match path {
                "/info" => self.info.to_string(),
                _ if path.contains("filters=") => "[]\n".into(),
                _ if path.contains("/containers/json") => {
                    let list = self.list(path.contains("all="));
                    if let Some(then) = self.then.take() {
                        then(self);
                    }
                    let (first, rest) = list.split_at(list.len() / 2);
                    return format!(
                        "HTTP/1.1 200 OK\r\nDate: {}\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{first}\r\n{:x}\r\n{rest}\r\n0\r\n\r\n",
                        self.clock,
                        first.len(),
                        rest.len()
                    );
                }
                _ => self.fakes.iter().find(|fake| fake.id() == id).map_or("{}".into(), Fake::inspect),
            };
            format!("HTTP/1.1 200 OK\r\nDate: {}\r\nContent-Length: {}\r\n\r\n{body}", self.clock, body.len())
        }
    }

    struct Stand {
        home: Home,
        world: Arc<Mutex<World>>,
        list: Arc<List>,
        projects: Arc<Projects>,
        client: BufReader<Socket>,
    }

    fn server(socket: PathBuf, answer: impl Fn(&str) -> String + Clone + Send + 'static, end: &'static str) {
        let _ = fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        spawn(move || {
            for client in listener.incoming().flatten() {
                let answer = answer.clone();
                spawn(move || {
                    let (mut client, mut request) = (BufReader::new(client), String::new());
                    while client.read_line(&mut request).is_ok_and(|length| length > 0) {
                        if !request.ends_with(end) {
                            continue;
                        }
                        let text = answer(&request);
                        let sent = client.get_mut().write_all(text.as_bytes()).is_ok();
                        if text.is_empty() || !sent || request.contains(" HTTP/1.0\r\n") {
                            return; // the connection breaks
                        }
                        request.clear();
                    }
                });
            }
        });
    }

    impl Stand {
        fn new(name: &str, fakes: Vec<Fake>, config: &str) -> Self {
            let home = Home(std::env::temp_dir().join(format!("geckon-list-{name}-{}", std::process::id())));
            home.create().unwrap();
            fs::write(home.0.join("config"), config).unwrap();
            let info = json!({"DockerRootDir": "/var/lib/docker", "DriverStatus": [["driver-type", "io.containerd.snapshotter.v1"]], "Plugins": {"Authorization": null}});
            let world = World {
                clock: moment("2026-12-24T18:05:00.7Z").unwrap(),
                fakes,
                copies: None,
                images: 7,
                engine: [10, 20],
                info,
                asked: Vec::new(),
                then: None,
                silent: "-",
                dead: false,
            };
            let world = Arc::new(Mutex::new(world));
            let (linux, docker) = (world.clone(), world.clone());
            let helper = move |line: &str| {
                while lock(&linux).silent == "list" {
                    sleep(Duration::from_millis(10));
                }
                lock(&linux).helper(line.trim_end())
            };
            server(home.helper(), helper, "\n");
            let dockerd = move |request: &str| {
                let path = request.split(' ').nth(1).unwrap();
                while path.contains(lock(&docker).silent) {
                    sleep(Duration::from_millis(10));
                }
                lock(&docker).docker(path)
            };
            server(home.vm_docker(), dockerd, "\r\n\r\n");
            let (client, near) = UnixStream::pair().unwrap();
            let guest = Socket(connect(&home.vm_docker()).unwrap());
            let (list, projects) = (List::new(&home), Arc::new(Projects::new(home.clone())));
            let (shortcuts, known) = (Shortcuts { logs: Logs::new(&home), list: list.clone() }, projects.clone());
            spawn(move || _ = handle(Socket(near), guest, &known, &String::new, &shortcuts));
            client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            Stand { home, world, list, projects, client: BufReader::new(Socket(client)) }
        }

        fn change(&self, change: impl FnOnce(&mut World)) {
            change(&mut lock(&self.world));
        }

        /// The answer to a request, and what dockerd was asked. Waits until it is remembered: then only the test and handle own the list.
        fn send(&mut self, request: &str) -> (String, String) {
            self.client.get_mut().write_all(request.as_bytes()).unwrap();
            let (_, body) = reply(&mut self.client).unwrap();
            let begin = Instant::now();
            while Arc::strong_count(&self.list) > 2 {
                assert!(begin.elapsed() < Duration::from_secs(5));
                sleep(Duration::from_millis(1));
            }
            let asked = std::mem::take(&mut lock(&self.world).asked);
            let asked = asked.iter().map(String::as_str).map(|path| match path {
                _ if path.contains("filters=") => "?",
                _ if path.contains("/containers/json") => "LIST",
                _ if path.starts_with("/containers/") => &path[12..13],
                _ => path,
            });
            (body, asked.collect::<Vec<_>>().join(" "))
        }

        /// docker ps -a: the answer is always what dockerd would say.
        fn ps(&mut self) -> String {
            let expected = lock(&self.world).list(true);
            let (body, asked) = self.send(&request("/v1.54/containers/json?all=1"));
            assert_eq!(body, expected);
            asked
        }
    }

    impl Drop for Stand {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.home.0);
        }
    }

    fn request(path: &str) -> String {
        format!("GET {path} HTTP/1.1\r\nHost: api.moby.localhost\r\nUser-Agent: Docker-Client/29.8.2 (darwin)\r\n\r\n")
    }

    fn exited(fake: &mut Fake) {
        fake.version += 1;
        (fake.state["Running"], fake.state["ExitCode"], fake.state["FinishedAt"]) =
            (json!(false), json!(137), json!("2026-12-24T18:01:00Z"));
    }

    /// dockerd writes the time of a check in the time zone of Linux, and everything else in UTC.
    fn check(second: u32, code: i64) -> Value {
        json!({"Start": format!("2026-12-24T20:04:{second:02}.25+02:00"), "End": "", "ExitCode": code, "Output": ""})
    }

    #[test]
    fn an_unchanged_list_does_not_bother_containerd() {
        let mut stopped = Fake::new('b', "/db");
        exited(&mut stopped);
        let mut paused = Fake::new('c', "/cache");
        paused.state["Paused"] = json!(true);
        let mut web = Fake::new('a', "/web");
        web.labels = r#"{"Status":"Up 5 minutes","HostConfig":"\"Status\":\"Up 5 minutes\",\"HostConfig\":{"}"#;
        let mut stand = Stand::new("same", vec![web, stopped, paused], "");
        assert_eq!(stand.ps(), "LIST /info ?");
        for minutes in [0, 1, 7] {
            stand.change(|world| world.clock += minutes * MINUTE);
            assert_eq!(stand.ps(), "?", "time goes on, the list is the same");
        }
        // docker ps without -a, another version of the API and all=true have their own lists, remembered side by side.
        for path in ["/v1.54/containers/json", "/containers/json", "/v1.44/containers/json?all=true"] {
            let expected = lock(&stand.world).list(path.contains('?'));
            assert_eq!(
                [stand.send(&request(path)), stand.send(&request(path))],
                [(expected.clone(), "LIST ?".into()), (expected, "?".into())],
                "{path}"
            );
        }
        assert_eq!(stand.ps(), "?");
    }

    #[test]
    fn whatever_changes_docker_answers() {
        let mut stand = Stand::new("change", vec![Fake::new('a', "/web"), Fake::new('b', "/db")], "");
        assert_eq!(stand.ps(), "LIST /info ?");
        let changes: [(&str, Change); 7] = [
            ("a new file", |world| exited(&mut world.fakes[1])),
            ("the file is the same, but something was created next to it", |world| world.fakes[0].folder += 1),
            ("another image has got the name", |world| (world.images, world.fakes[0].image) = (8, "sha256:1")),
            ("a new container", |world| world.fakes.insert(0, Fake::new('c', "/new"))),
            ("one is removed", |world| _ = world.fakes.pop()),
            ("another containerd", |world| world.engine[0] += 1),
            ("name and port", |world| (world.fakes[0].version, world.fakes[0].names, world.fakes[0].port) = (5, vec!["/other"], 81)),
        ];
        for (what, change) in changes {
            stand.change(change);
            assert_eq!((stand.ps(), stand.ps()), ("LIST ?".into(), "?".into()), "{what}");
        }
        stand.change(|world| world.engine[1] += 1);
        assert_eq!((stand.ps(), stand.ps()), ("LIST /info ?".into(), "?".into()), "a new dockerd can have other settings too");
    }

    #[test]
    fn a_doubtful_list_is_not_kept() {
        let doubts: [(&str, Change); 13] = [
            ("the file is new already, but the copy in dockerd is the former one", |world| {
                world.copies = Some(world.fakes.clone());
                exited(&mut world.fakes[0]);
            }),
            ("the former name", |world| (world.copies, world.fakes[0].names) = (Some(world.fakes.clone()), vec!["/new"])),
            ("the former port", |world| (world.copies, world.fakes[0].port) = (Some(world.fakes.clone()), 1)),
            ("the former address", |world| (world.copies, world.fakes[0].network) = (Some(world.fakes.clone()), "10.0.0.9")),
            ("the former exit code", |world| {
                exited(&mut world.fakes[0]);
                world.copies = Some(world.fakes.clone());
                world.fakes[0].state["ExitCode"] = json!(0);
            }),
            ("the former time", |world| {
                (world.copies, world.fakes[0].state["StartedAt"]) = (Some(world.fakes.clone()), json!("2026-12-24T18:03:00Z"))
            }),
            ("the copies still have the removed one", |world| (world.copies, _) = (Some(world.fakes.clone()), world.fakes.pop())),
            ("the copies do not have the new one yet", |world| {
                world.copies = Some(world.fakes.clone());
                world.fakes.push(Fake::new('c', "/new"));
            }),
            ("a second name from --link", |world| world.fakes[0].names.push("/app/web")),
            ("restarting", |world| (world.fakes[0].state["Restarting"], world.fakes[0].state["ExitCode"]) = (json!(true), json!(1))),
            ("while we were reading, another image got the name", |world| {
                world.then = Some(|world| (world.images, world.fakes[0].image) = (8, "sha256:1"))
            }),
            ("the data is elsewhere", |world| world.info["DockerRootDir"] = json!("/var/lib/docker/1000.1000")),
            ("a plugin for authorization", |world| world.info["Plugins"]["Authorization"] = json!(["opa"])),
        ];
        for (at, (what, doubt)) in doubts.into_iter().enumerate() {
            let mut stand = Stand::new(&format!("doubt{at}"), vec![Fake::new('a', "/web"), Fake::new('b', "/db")], "");
            stand.change(doubt);
            let list = |stand: &mut Stand| {
                let expected = lock(&stand.world).list(true);
                let (body, asked) = stand.send(&request("/v1.54/containers/json?all=1"));
                assert_eq!(body, expected, "{what}");
                asked.contains("LIST")
            };
            assert!(list(&mut stand) && list(&mut stand), "{what}: a doubtful answer was remembered");
            // The doubts are gone, and the list is remembered again.
            stand.change(|world| {
                world.copies = None;
                world.info["DockerRootDir"] = json!("/var/lib/docker");
                world.info["Plugins"]["Authorization"] = json!([]);
                world.engine[1] += 1;
                world.fakes.iter_mut().for_each(|fake| {
                    fake.names.truncate(1);
                    fake.state["Restarting"] = json!(false);
                    fake.version += 1;
                });
            });
            assert!(list(&mut stand) && !list(&mut stand), "{what}");
        }
    }

    #[test]
    fn health_is_asked_of_docker() {
        let healthy = |log: &[Value]| json!({"Status": "healthy", "FailingStreak": 0, "Log": log});
        let mut stand = Stand::new("health", vec![Fake::new('a', "/web"), Fake::new('b', "/db").sick(healthy(&[check(10, 0)]))], "");
        assert_eq!(stand.ps(), "LIST /info ? b");
        assert_eq!(stand.ps(), "? b", "no checks since");
        let mut now = |what: &str, health: Value, asked: &str| {
            stand.change(|world| world.fakes[1].fresh = Some(health));
            assert_eq!(stand.ps(), asked, "{what}");
        };
        let (hit, miss) = ("? b", "? b LIST ? b");
        now("two good ones in a row", healthy(&[check(10, 0), check(20, 0)]), hit);
        now("one, and what was before it cannot be seen any more", healthy(&[check(30, 0)]), miss);
        now("a bad one between them", healthy(&[check(30, 0), check(40, 1), check(50, 0)]), miss);
        now("one has failed", json!({"Status": "healthy", "FailingStreak": 1, "Log": [check(50, 0), check(51, 1)]}), miss);
        now("the third one has failed too", json!({"Status": "unhealthy", "FailingStreak": 3, "Log": [check(52, 1), check(53, 1)]}), miss);
        now(
            "the same health, no checks since",
            json!({"Status": "unhealthy", "FailingStreak": 3, "Log": [check(52, 1), check(53, 1)]}),
            hit,
        );
        now("not a single one yet", json!({"Status": "starting", "FailingStreak": 0, "Log": null}), miss);
        now("and still none", json!({"Status": "starting", "FailingStreak": 0, "Log": null}), hit);
        now("healthy again", healthy(&[check(54, 0), check(55, 0)]), miss);
        // The check began after we had looked at the clock: it does not tell how the container was at that moment.
        let late = json!({"Start": "2026-12-24T20:05:01+02:00", "ExitCode": 0});
        now("it began after the look at the clock", healthy(&[check(56, 0), late.clone()]), miss);
        now("the same one", healthy(&[check(56, 0), late]), hit);
        // The check failed right after the list: the word in it is the same, but the count of failures is not.
        now("a single bad one", json!({"Status": "healthy", "FailingStreak": 1, "Log": [check(57, 1)]}), miss);
        stand.change(|world| {
            world.fakes[0].version += 1;
            world.then = Some(|world| {
                world.fakes[1].fresh = Some(json!({"Status": "healthy", "FailingStreak": 2, "Log": [check(57, 1), check(58, 1)]}))
            });
        });
        assert_eq!((stand.ps(), stand.ps()), ("LIST ? b".into(), "LIST ? b".into()));
        // The ports in the memory of dockerd are different already, and it has not written that to the disk.
        stand.change(|world| (world.copies, world.fakes[1].port) = (Some(world.fakes.clone()), 81));
        assert_eq!(stand.ps(), miss);
    }

    #[test]
    fn a_busy_container_does_not_hold_the_list() {
        let health = json!({"Status": "healthy", "FailingStreak": 0, "Log": [check(10, 0)]});
        let mut stand = Stand::new("busy", vec![Fake::new('b', "/db").sick(health)], "");
        assert_eq!((stand.ps(), stand.ps()), ("LIST /info ? b".into(), "? b".into()));
        stand.change(|world| world.silent = "/bbbb");
        let begin = Instant::now();
        assert_eq!((stand.ps(), stand.ps()), ("? LIST ?".into(), "LIST ?".into()), "the second docker ps does not wait for it any more");
        assert!(begin.elapsed() < Duration::from_secs(1));
        stand.change(|world| world.silent = "-");
        sleep(Duration::from_millis(50)); // the earlier questions get to the answer, but nobody waits for them any more
        stand.change(|world| world.asked.clear());
        assert_eq!((stand.ps(), stand.ps()), ("LIST ? b".into(), "? b".into()));
    }

    #[test]
    fn everything_else_reaches_docker_as_it_is() {
        let mut stand = Stand::new("else", vec![Fake::new('a', "/web")], "");
        assert_eq!((stand.ps(), stand.ps()), ("LIST /info ?".into(), "?".into()));
        let all = request("/v1.54/containers/json?all=1");
        for (what, other) in [
            ("other options", request("/v1.54/containers/json?all=1&limit=0")),
            ("Connection: close", all.replace("User-Agent: ", "Connection: close\r\nUser-Agent: ")),
            ("an unknown header", all.replace("User-Agent: ", "X-Meta: 1\r\nUser-Agent: ")),
        ] {
            let expected = lock(&stand.world).list(true);
            assert_eq!(stand.send(&other), (expected, "LIST".into()), "{what}");
        }
        // The docker command sends a long filter in two writes, and a program in Rust even a short request in pieces.
        let filter = format!("/v1.54/containers/json?all=1&filters=%7B%22name%22%3A%7B%22{}%22%3Atrue%7D%7D", "x".repeat(6000));
        let long = request(&filter);
        let (first, rest) = long.split_at(4096);
        stand.client.get_mut().write_all(first.as_bytes()).unwrap();
        sleep(Duration::from_millis(30));
        stand.client.get_mut().write_all(rest.as_bytes()).unwrap();
        assert_eq!(reply(&mut stand.client).unwrap().1, "[]\n");
        assert_eq!(std::mem::take(&mut lock(&stand.world).asked), [filter]);
        let (first, rest) = all.split_at(40);
        stand.client.get_mut().write_all(first.as_bytes()).unwrap();
        sleep(Duration::from_millis(30));
        assert_eq!(stand.send(rest).1, "?", "it came in pieces, but whole");
        // From here on this connection talks to the container itself, and there can be a Docker of its own in it.
        let expected = lock(&stand.world).list(true);
        assert_eq!(stand.send(&request("/exec/12ab/start")).1, "/exec/12ab/start");
        assert_eq!(stand.send(&all), (expected, "LIST".into()));
    }

    #[test]
    fn docker_itself_answers_when_it_is_told_to_or_has_restarted() {
        let mut stand = Stand::new("off", vec![Fake::new('a', "/web")], "quick_ps=off\n");
        assert_eq!((stand.ps(), stand.ps()), ("LIST".into(), "LIST".into()));
        let mut stand = Stand::new("restart", vec![Fake::new('a', "/web")], "");
        assert_eq!((stand.ps(), stand.ps()), ("LIST /info ?".into(), "?".into()));
        // The earlier connections broke, and the new dockerd has answered over new ones.
        lock(&stand.list.free).iter().for_each(|docker| docker.get_ref().shutdown(std::net::Shutdown::Both).unwrap());
        assert_eq!(stand.ps(), "?");
        // And if it does not answer at all, the client sees the same as without geckon.
        stand.change(|world| world.dead = true);
        stand.client.get_mut().write_all(request("/v1.54/containers/json?all=1").as_bytes()).unwrap();
        assert!(reply(&mut stand.client).is_err());
    }

    /// A thread of the service used to crash on such an answer.
    #[test]
    fn a_reply_of_an_impossible_length_is_refused() {
        for length in [
            "Transfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\n",
            "Content-Length: 18446744073709551615\r\n\r\n",
            "Transfer-Encoding: chunked\r\n\r\n1\r\n[\r\n4000000\r\n",
        ] {
            let (ours, mut theirs) = UnixStream::pair().unwrap();
            write!(theirs, "HTTP/1.1 200 OK\r\n{length}").unwrap();
            let error = reply(&mut BufReader::new(Socket(ours))).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidData, "{length}");
        }
    }

    #[test]
    fn a_hung_helper_is_not_waited_for_again() {
        let mut stand = Stand::new("hung", vec![Fake::new('a', "/web")], "");
        assert_eq!((stand.ps(), stand.ps()), ("LIST /info ?".into(), "?".into()));
        stand.change(|world| world.silent = "list");
        assert_eq!(stand.ps(), "LIST");
        let begin = Instant::now();
        assert_eq!((stand.ps(), stand.ps()), ("LIST".into(), "LIST".into()));
        assert!(begin.elapsed() < PATIENCE);
        // A minute has passed, and it is back.
        stand.change(|world| world.silent = "-");
        *lock(&stand.list.hung) = Some(Instant::now() - REST);
        assert_eq!(stand.ps(), "?");
    }

    /// mend in src/docker.rs still corrects the health in these answers.
    #[test]
    fn a_project_that_has_just_woken_is_left_to_docker() {
        let health = json!({"Status": "healthy", "FailingStreak": 0, "Log": [check(10, 0)]});
        let mut stand = Stand::new("woken", vec![Fake::new('b', "/db").sick(health)], "");
        assert_eq!((stand.ps(), stand.ps()), ("LIST /info ? b".into(), "? b".into()));
        let projects = stand.projects.clone();
        projects.update(&json!([{"Id": "b".repeat(64), "Names": ["/db"]}]));
        let project = projects.find("db").unwrap();
        assert!(projects.sleep(&project));
        projects.touch(&project);
        lock(&stand.world).asked.clear();
        assert!(projects.recovering());
        assert_eq!(stand.ps(), "LIST");
    }

    #[test]
    fn only_a_whole_plain_request() {
        let good = request("/v1.54/containers/json");
        assert_eq!(plain(good.as_bytes()), Some("/v1.54/containers/json"));
        for headers in
            ["Host: localhost\r\nAccept: */*\r\nconnection: Keep-Alive\r\naccept-encoding: gzip, deflate", "host: 127.0.0.1:2375"]
        {
            assert_eq!(
                plain(format!("GET /containers/json?all=1 HTTP/1.1\r\n{headers}\r\n\r\n").as_bytes()),
                Some("/containers/json?all=1"),
                "{headers}"
            );
        }
        for path in [
            "/v1.54/containers/json?all=0", "/v1.54/containers/json?all=1&size=1", "/v1.54/containers/json?", "/v2/containers/json",
            "/v1./containers/json", "/v1.x/containers/json", "/x/v1.54/containers/json", "/v1.54/containers/json/", "/v1.54/images/json",
        ] {
            assert_eq!(plain(request(path).as_bytes()), None, "{path}");
        }
        for bad in [
            good.replace("GET", "HEAD"),
            good.replace("HTTP/1.1", "HTTP/1.0"),
            good.replace("Host", "Hosts"),
            good.replace("Host: ", "Host: a\r\nHost: "),
            good.replace("api.moby.localhost", "a b"),
            good.replace("User-Agent", "User-Agent "),
            good.replace("darwin", "d\u{430}rwin"),
            good.replace("\r\nUser", "\r\n User"),
            good.replace("User-Agent: ", "Content-Length: "),
            good.replace("User-Agent: ", "Upgrade: "),
            good[..good.len() - 2].to_string(),
            good.repeat(2),
            format!("{good}{{}}"),
            "GET /containers/json HTTP/1.1\r\n\r\n".into(),
            String::new(),
        ] {
            assert_eq!(plain(bad.as_bytes()), None, "{bad}");
        }
    }

    /// The limits are from github.com/docker/go-units/duration.go.
    #[test]
    fn time_is_told_as_docker_tells_it() {
        const HOUR: i64 = 60 * MINUTE;
        const SECOND: i64 = MINUTE / 60;
        for (nanos, text) in [
            (-HOUR, "Less than a second"),
            (SECOND - 1, "Less than a second"),
            (SECOND, "1 second"),
            (2 * SECOND - 1, "1 second"),
            (MINUTE - 1, "59 seconds"),
            (MINUTE, "About a minute"),
            (2 * MINUTE, "2 minutes"),
            (HOUR - 1, "59 minutes"),
            (HOUR, "About an hour"),
            (HOUR + 30 * MINUTE - SECOND, "About an hour"),
            (HOUR + 30 * MINUTE, "2 hours"),
            (47 * HOUR + 29 * MINUTE, "47 hours"),
            (47 * HOUR + 30 * MINUTE, "2 days"),
            (14 * 24 * HOUR - 31 * MINUTE, "13 days"),
            (14 * 24 * HOUR - 30 * MINUTE, "2 weeks"),
            (60 * 24 * HOUR, "2 months"),
            (2 * 365 * 24 * HOUR - 31 * MINUTE, "24 months"),
            (2 * 365 * 24 * HOUR, "2 years"),
        ] {
            assert_eq!(duration(nanos), text, "{nanos}");
        }
        assert_eq!(moment("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(moment("2000-02-29T12:00:00.000000001Z"), Some(951_825_600_000_000_001));
        for same in
            ["2026-12-24T18:30:05.12Z", "2026-12-24T20:30:05.12+02:00", "2026-12-24T15:00:05.12-03:30", "2026-12-25T00:15:05.12+05:45"]
        {
            assert_eq!(moment(same), Some(1_798_137_005_120_000_000), "{same}");
        }
        for bad in ["0001-01-01T00:00:00Z", "2026-12-24T18:30:05", "2026-12-24T18:30:05+3", "2026-12-24", "", "2026-12-24T18:30Z"] {
            assert_eq!(moment(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_status_for_every_state() {
        let clock = moment("2026-12-24T18:05:00Z").unwrap();
        let status = |state: Value| {
            let mut fake = Fake::new('a', "/web");
            state.as_object().unwrap().iter().for_each(|(key, value)| fake.state[key] = value.clone());
            let container = Container::new(&fake.id(), &fake.files()).unwrap();
            container.status(&container.health).map(|status| status.at(clock))
        };
        let health = |status: &str| json!({"Status": status, "FailingStreak": 0});
        assert_eq!(status(json!({})).unwrap(), "Up 4 minutes");
        assert_eq!(status(json!({"Health": health("healthy")})).unwrap(), "Up 4 minutes (healthy)");
        assert_eq!(status(json!({"Health": health("starting")})).unwrap(), "Up 4 minutes (health: starting)");
        assert_eq!(status(json!({"Health": health("")})).unwrap(), "Up 4 minutes (unhealthy)");
        assert_eq!(status(json!({"Paused": true, "Health": health("unhealthy")})).unwrap(), "Up 4 minutes (Paused)");
        assert_eq!(status(json!({"Running": false, "StartedAt": "0001-01-01T00:00:00Z"})).unwrap(), "Created");
        assert_eq!(
            status(json!({"Running": false, "ExitCode": 137, "FinishedAt": "2026-12-24T18:04:59.9Z", "Health": health("unhealthy")}))
                .unwrap(),
            "Exited (137) Less than a second ago"
        );
        for state in [json!({"Restarting": true}), json!({"Running": false, "Dead": true}), json!({"Running": false})] {
            assert_eq!(status(state.clone()), None, "{state}");
        }
    }
}
