//! Sites of a server on two ports, one for http and one for https. A request goes to the container by the name in its Host header,
//! and wakes the project.
//!
//! Robots knock at every server day and night, but they come to its address. Only a request to the real name of a site wakes
//! a project, the others learn nothing about the sites here.

use std::{
    collections::{BTreeMap, VecDeque},
    fmt::Write as _,
    io::{Error, ErrorKind, Read, Result, Write},
    mem::take,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream},
    sync::{Arc, Mutex, PoisonError, RwLock},
    thread::sleep,
    time::Duration,
};

use rustls::ServerConfig;
use serde_json::{Value, json};

use crate::{
    acme::PROOFS,
    carry::{CLIENT, SERVER, work},
    certificates::Certificates,
    cgroup::Group,
    home::Home,
    http::each,
    projects::{Projects, container_name},
    secure::{self, Line},
    sites::place,
    socket,
    talk::{Place, Talk, part, response},
    text::note,
    threads::{lock, try_spawn},
    visits::{State, Visit},
};

/// Nobody sends headers longer than this. Most servers stop at 8 or 16 KB.
const HEADERS: usize = 32 << 10;
/// How many requests a client may send without waiting for the answers. Browsers do not do that at all, and with our headers
/// a short request becomes much longer.
const AHEAD: usize = 100;
/// What we answer to those that we do not understand.
const BAD: &str = "400 Bad Request";
/// A container that is awake takes a connection at once.
const CONNECT: Duration = Duration::from_secs(5);

/// The doors by their numbers, and the usual ports.
const HTTP: usize = 0;
const HTTPS: usize = 1;
const USUAL: [u16; 2] = [80, 443];

pub struct Intake {
    projects: Arc<Projects>,
    certificates: Arc<Certificates>,
    doors: [Door; 2],
    /// Whether to send visitors from http to https.
    redirect: bool,
    sites: RwLock<BTreeMap<String, Site>>,
}

/// A port where visitors come.
struct Door {
    /// None: it is turned off, or the setting is not a port.
    at: Option<SocketAddr>,
    /// We listen already, or why not.
    open: Mutex<std::result::Result<(), String>>,
    /// None: plain http.
    tls: Option<Arc<ServerConfig>>,
}

#[derive(Clone)]
struct Site {
    container: String,
    /// Where it is, or why there is no site.
    address: std::result::Result<SocketAddrV4, String>,
    /// The group of the container and its number. After a restart it is another one, and this address may be somebody else's.
    group: Option<(Group, u64)>,
}

impl Door {
    fn new(home: &Home, setting: &str, usual: u16, tls: Option<Arc<ServerConfig>>) -> Self {
        let given = home.setting(setting).filter(|text| !text.is_empty()).unwrap_or(usual.to_string());
        let (at, trouble) = match door(&given) {
            Some(at) => (Some(at).filter(|at| at.port() > 0), String::new()),
            None => (None, format!("{setting} is {given}, and it has to be a port or an address with a port: 127.0.0.1:8080")),
        };
        Door { at, open: Mutex::new(Err(trouble)), tls }
    }

    fn is_open(&self) -> bool {
        lock(&self.open).is_ok()
    }

    fn trouble(&self) -> Option<String> {
        lock(&self.open).clone().err().filter(|why| !why.is_empty())
    }
}

impl Intake {
    pub fn new(home: &Home, projects: Arc<Projects>, certificates: Arc<Certificates>) -> Self {
        let http = Door::new(home, "names_port", USUAL[HTTP], None);
        let https = Door::new(home, "https_port", USUAL[HTTPS], Some(secure::config(certificates.clone())));
        let redirect = home.setting("https_redirect").is_none_or(|text| text != "off");
        Intake { projects, certificates, doors: [http, https], redirect, sites: RwLock::default() }
    }

    /// Updates the sites from the list of all containers. True: a port is taken, and it is worth trying again.
    pub fn update(self: &Arc<Self>, list: &Value) -> bool {
        let sites = sites(list);
        sites.values().filter_map(|site| site.address.as_ref().ok()).for_each(|at| self.projects.expect((*at.ip()).into()));
        // Without sites the ports are not ours: another program may need them. And names_port=0 is for both.
        let any = !sites.is_empty() && self.doors[HTTP].at.is_some();
        *self.sites.write().unwrap_or_else(PoisonError::into_inner) = sites;
        let mut taken = any && self.listen(HTTP).is_err();
        if any && self.certificates.off().is_none() {
            taken |= self.listen(HTTPS).is_err();
        }
        if self.doors[HTTPS].is_open() {
            self.certificates.want(self.sites.read().unwrap_or_else(PoisonError::into_inner).keys());
        }
        taken
    }

    /// Takes the port, once and for good.
    fn listen(self: &Arc<Self>, which: usize) -> std::result::Result<(), String> {
        let door = &self.doors[which];
        let (Some(at), mut open) = (door.at, lock(&door.open)) else { return Ok(()) };
        if open.is_err() {
            // Without IPv6 in Linux there is only the other one.
            let bound = TcpListener::bind(at).or_else(|error| match at.ip() {
                IpAddr::V6(Ipv6Addr::UNSPECIFIED) if error.kind() != ErrorKind::AddrInUse => {
                    TcpListener::bind((Ipv4Addr::UNSPECIFIED, at.port()))
                }
                _ => Err(error),
            });
            *open = match bound {
                Ok(listener) => {
                    let intake = self.clone();
                    try_spawn(move || intake.accept(&listener, which)).map_err(|error| error.to_string())
                }
                Err(error) if error.kind() == ErrorKind::AddrInUse => {
                    let advice = [
                        "Set names_port to a free one and let that program pass requests there",
                        "Stop that program, or set https_port to 0 and leave https to it",
                    ];
                    Err(format!("another program uses port {}. {}", at.port(), advice[which]))
                }
                Err(error) => Err(format!("cannot use {at}: {error}")),
            };
        }
        open.clone()
    }

    /// Lines for `geckon status`.
    pub fn report(&self) -> String {
        let (mut text, https) = (String::new(), &self.doors[HTTPS]);
        for (name, url, container) in self.links() {
            let certificate = if https.is_open() { format!(", {}", self.certificates.tell(&name)) } else { String::new() };
            let _ = writeln!(text, "site    {url} {container}{certificate}");
        }
        if let Some(trouble) = self.doors[HTTP].trouble() {
            let _ = writeln!(text, "sites   do not work: {trouble}");
        }
        for (name, site) in &*self.sites.read().unwrap_or_else(PoisonError::into_inner) {
            if let Err(why) = &site.address {
                let _ = writeln!(text, "site    {name} does not work: {why}");
            }
        }
        if let Some(trouble) = https.trouble() {
            let _ = writeln!(text, "https   does not work: {trouble}");
        } else if let Some(advice) = self.certificates.off()
            && [&self.doors[HTTP], https].map(|door| door.at.map(|at| at.port())) == USUAL.map(Some)
            && !text.is_empty()
        {
            // On other ports there is most likely a web server in front of us, and that is its work.
            let _ = writeln!(text, "https   is off. {advice}");
        }
        text
    }

    /// The same for `geckon status --json`, see json in src/projects/report.rs.
    pub fn json(&self) -> Value {
        let sites = self.links().into_iter().map(|(_, url, container)| json!({ "container": container, "url": url }));
        let troubles: Vec<_> = self.doors.iter().filter_map(Door::trouble).collect();
        json!({
            "sites": sites.collect::<Vec<_>>(), "trouble": (!troubles.is_empty()).then(|| troubles.join("\n")),
            "certificates": self.certificates.json(),
        })
    }

    /// The sites that work: names, addresses and containers.
    fn links(&self) -> Vec<(String, String, String)> {
        if !self.doors[HTTP].is_open() {
            return Vec::new();
        }
        let sites = self.sites.read().unwrap_or_else(PoisonError::into_inner);
        let work = sites.iter().filter(|(_, site)| site.address.is_ok());
        work.map(|(name, site)| (name.clone(), self.url(name), site.container.clone())).collect()
    }

    /// Where visitors should come.
    fn url(&self, name: &str) -> String {
        let which = if self.doors[HTTPS].is_open() && self.certificates.good(name) { HTTPS } else { HTTP };
        let port = self.doors[which].at.map(|at| at.port()).filter(|&port| port != USUAL[which]);
        format!("{}://{name}{}", ["http", "https"][which], port.map_or(String::new(), |port| format!(":{port}")))
    }

    fn accept(self: Arc<Self>, listener: &TcpListener, which: usize) {
        loop {
            // The usual reason for an error is that there are too many open files, and this passes.
            let Ok((client, from)) = listener.accept() else {
                sleep(Duration::from_millis(100));
                continue;
            };
            let from = from.ip().to_canonical();
            let Some(seat) = Visit::begin(&client, from) else {
                if which == HTTP {
                    refuse(client);
                }
                continue;
            };
            let intake = self.clone();
            // Of its small stack a handshake takes 26 KB, and 45 KB in a build that is not optimized.
            let _ = try_spawn(move || _ = intake.serve(client, from, &seat, which));
        }
    }

    /// One client: its requests may be for different sites, if it is another server in front of us.
    fn serve(&self, mut client: TcpStream, from: IpAddr, visit: &Visit, which: usize) -> Result<()> {
        socket::prepare(&client);
        socket::hasten(&client);
        let mut line = Line::new(self.doors[which].tls.as_ref())?;
        // Whoever stands before us on the same server has written there who the client is, others could lie.
        let mut talk = Conversation::new((!from.is_loopback() && !self.projects.has(from)).then_some(from));
        talk.tls = which == HTTPS;
        let mut asked = Vec::new();
        let mut buffer = vec![0; 16 << 10];
        // As soon as we know the site, we go there: a stranger must not make us keep more than that.
        while asked.is_empty() {
            let size = client.read(&mut buffer)?;
            let mut out = Vec::new();
            let heard = line.hear(&buffer[..size], &mut out);
            client.write_all(&out)?;
            // It has come with a wrong name or not with TLS, and has just been told so.
            let Ok((words, over)) = heard else { return part(&client) };
            match talk.hear(&words, &mut asked) {
                Ok(false) if over && asked.is_empty() => return Ok(()),
                // The goodbye has come together with the request, and the relay learns about it from the end of the connection.
                Ok(false) if over => client.shutdown(Shutdown::Read)?,
                Ok(false) => {}
                // True: a request to another site, though the first one has not answered yet.
                result => {
                    let refusal = result.err().unwrap_or(BAD);
                    return answer(client, line, refusal, "This is not a request that a site could understand.\n");
                }
            }
        }
        drop(buffer);
        loop {
            let name = talk.site.clone().unwrap_or_default();
            let site = self.sites.read().unwrap_or_else(PoisonError::into_inner).get(&name).cloned();
            let Some(site) = site else {
                return answer(client, line, "404 Not Found", "There is no such site here.\n");
            };
            if line.name().is_some_and(|said| said != name) {
                return answer(client, line, "421 Misdirected Request", "This connection is for another site.\n");
            }
            let path = target(&asked).unwrap_or_default();
            if let Some(proof) = self.certificates.proof(&name, path) {
                return answer(client, line, "200 OK", &proof);
            }
            // Whoever has already come over https to somebody before us would only go round in circles.
            if self.redirect && !talk.tls && !talk.safe && talk.from.is_some() && path.starts_with('/') {
                let url = self.url(&name);
                if url.starts_with("https:") {
                    // Browsers remember it, but not for longer than an hour: https may be turned off one day.
                    let head = format!("308 Permanent Redirect\r\nLocation: {url}{path}\r\nCache-Control: max-age=3600");
                    return answer(client, line, &head, "This site is on https.\n");
                }
            }
            visit.is(State::Waiting); // it may take a while until the project wakes
            let Some(server) = self.dial(&site) else {
                return answer(client, line, "502 Bad Gateway", "The site does not answer. Try again in a minute.\n");
            };
            visit.leads(&server)?;
            visit.is(talk.state());
            let to = server.peer_addr()?.ip();
            let (mut sides, mut turn, mut left) = ([client, server], false, false);
            let mut out = [Vec::new(), take(&mut asked)];
            let result = work(&mut sides, &mut out, |side, data, out| {
                let over;
                if side == SERVER {
                    let from = out[CLIENT].len();
                    let result = talk.answer(data, out);
                    line.say(&mut out[CLIENT], from)?; // after an error too: over https nothing may leave as it is
                    over = result.map_err(Error::other)?;
                    if over {
                        line.end(&mut out[CLIENT]);
                    }
                } else {
                    let words;
                    (words, over) = line.hear(data, &mut out[CLIENT])?;
                    left |= over;
                    if !words.is_empty() {
                        self.projects.touch_address(to);
                        turn = talk.hear(&words, &mut out[SERVER]).map_err(Error::other)?;
                    }
                    // The client asks another site only after it has got everything from this one.
                    if turn && (talk.waiting.len() > 1 || !out[CLIENT].is_empty()) {
                        return Err(Error::other("a request to another site in the middle of an answer"));
                    }
                }
                match talk.state() {
                    _ if turn => return Err(ErrorKind::Interrupted.into()),
                    State::Asking if left => return Err(ErrorKind::UnexpectedEof.into()),
                    State::Waiting if left => visit.is(State::Left),
                    // There is nothing to wait for, even if the container would keep the connection.
                    _ if left && out[CLIENT].is_empty() => return Err(ErrorKind::Interrupted.into()),
                    state => visit.is(state),
                }
                Ok(over)
            });
            match result {
                Err(error) if error.kind() == ErrorKind::Interrupted => {} // we have stopped it ourselves
                Err(error) if !talk.waiting.is_empty() => {
                    sides.iter().for_each(socket::sever); // nobody must take a half of an answer for the whole
                    return Err(error);
                }
                _ => {}
            }
            let server;
            [client, server] = sides;
            socket::finish(&server);
            if !turn {
                // It has the whole answer coming, even if the site has broken the connection after it or the client is still sending.
                line.end(&mut out[CLIENT]);
                client.set_nonblocking(false)?;
                client.write_all(&out[CLIENT])?;
                socket::finish(&client);
                return part(&client);
            }
            talk.next(&mut asked).map_err(Error::other)?;
        }
    }

    /// Wakes the project and connects to its container.
    fn dial(&self, site: &Site) -> Option<TcpStream> {
        let address = SocketAddr::from(*site.address.as_ref().ok()?);
        let same = || site.group.as_ref().is_none_or(|(group, number)| group.birth() == Some(*number));
        if !same() {
            return None;
        }
        self.projects.touch_address(address.ip());
        let server = TcpStream::connect_timeout(&address, CONNECT).ok().filter(|_| same())?;
        socket::prepare(&server);
        Some(server)
    }
}

/// From the setting names_port. A port without an address is open on all of them.
fn door(given: &str) -> Option<SocketAddr> {
    given.parse().ok().or_else(|| Some((Ipv6Addr::UNSPECIFIED, given.parse().ok()?).into()))
}

/// Which name leads where. Names are only in the labels geckon.site: this is the internet, and nothing gets there by itself.
/// A site that is stopped or is just being updated keeps its name.
fn sites(list: &Value) -> BTreeMap<String, Site> {
    // The programs of a container are there, awake or asleep.
    let runs = |container: &Value| matches!(container["State"].as_str(), Some("running" | "paused"));
    // One-off commands of compose run have all the labels of their service, but they are not the site.
    let mut all: Vec<_> = each(list).filter(|container| container["Labels"]["com.docker.compose.oneoff"] != "True").collect();
    // Of several with the same name it belongs to the oldest one that runs: a new version may still be starting.
    all.sort_by_key(|container| (!runs(container), container["Created"].as_i64()));
    let mut sites = BTreeMap::new();
    for container in &all {
        let name = container_name(container);
        let site = if runs(container) {
            let group = container["Id"].as_str().and_then(Group::find).and_then(|group| Some((group.clone(), group.birth()?)));
            Site { container: name, address: place(container, &all), group }
        } else {
            Site { address: Err(format!("container {name} is not running")), container: name, group: None }
        };
        let names = container["Labels"]["geckon.site"].as_str().unwrap_or_default().split([',', ' ']);
        names.filter(|name| !name.is_empty()).for_each(|name| _ = sites.entry(plain(name)).or_insert_with(|| site.clone()));
    }
    sites
}

/// Answers the client itself and says goodbye.
fn answer(mut client: TcpStream, mut line: Line, status: &str, text: &str) -> Result<()> {
    let mut out = response(status, text).into_bytes();
    line.say(&mut out, 0)?;
    line.end(&mut out);
    client.set_nonblocking(false)?;
    client.write_all(&out)?;
    part(&client)
}

/// There are too many visitors. We do not wait until this one takes its answer: there may be no end of them.
fn refuse(mut client: TcpStream) {
    let text = response("503 Service Unavailable", "Too many visitors, try again in a minute.\n");
    let _ = client.set_nonblocking(true).and_then(|()| client.write_all(text.as_bytes()));
}

/// What this request asks for.
fn target(head: &[u8]) -> Option<&str> {
    std::str::from_utf8(head.split(|&byte| byte == b' ').nth(1)?).ok()
}

/// A name without its port and the dot at the end, in small letters.
fn plain(host: &str) -> String {
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => name,
        _ => host,
    };
    name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase()
}

/// Requests of one client and the answers to them.
struct Conversation {
    /// Its address for the headers of each request. None: whoever stands before us has already written it.
    from: Option<IpAddr>,
    /// It has come to us over https.
    tls: bool,
    /// The last request says that somebody before us has got it over https.
    safe: bool,
    asks: Talk,
    answers: Talk,
    /// For which site the last request was.
    site: Option<String>,
    /// The current request up to the end of its headers, or a line among its chunks that has not come whole.
    head: Vec<u8>,
    /// What came after the headers of a request to another site or of one that asks for WebSocket.
    rest: Vec<u8>,
    /// The container has agreed to WebSocket, and from then on both say what they like.
    agreed: bool,
    /// The container has ended the connection.
    over: bool,
    /// Requests that have no full answer yet. True: the answer comes without a body.
    waiting: VecDeque<bool>,
}

impl Conversation {
    fn new(from: Option<IpAddr>) -> Self {
        let (asks, answers) = (Talk::strict(), Talk::answers());
        let (site, head, rest, waiting) = Default::default();
        Conversation { from, tls: false, safe: false, asks, answers, site, head, rest, agreed: false, over: false, waiting }
    }

    /// Takes data from the client, what goes to the container is added to `out`. True: the next request is for another site or
    /// maybe for us, and nothing of it has been passed on yet. An error is an answer that ends the conversation.
    fn hear(&mut self, mut data: &[u8], out: &mut Vec<u8>) -> std::result::Result<bool, &'static str> {
        while !data.is_empty() {
            if self.agreed {
                out.extend(data);
                break;
            }
            // Until the container agrees to WebSocket, these may be requests, and we would have to look into them.
            if self.asks.free() {
                self.rest.extend(data);
                return if self.rest.len() > HEADERS { Err(BAD) } else { Ok(false) };
            }
            let place = self.asks.place;
            if place == Place::Start {
                self.asks.host = None;
            }
            let (piece, rest) = data.split_at(self.asks.piece(data));
            data = rest;
            if !self.asks.read(piece) {
                return Err(BAD); // two names in one request, for example
            }
            if let Place::Body(_) = place {
                out.extend(piece);
                continue;
            }
            // The rest goes on only in whole lines: the container could see there the end of a line where we do not.
            self.head.extend(piece);
            if self.head.len() > HEADERS {
                return Err("431 Request Header Fields Too Large");
            }
            match (place, self.asks.place) {
                // Without a name, or the size of a chunk is not a number.
                (Place::Start | Place::Size | Place::Break, Place::Free) => return Err(BAD),
                _ if !piece.ends_with(b"\n") => {}
                (Place::Start, Place::Start) => self.head.clear(), // an extra line break between requests
                (_, Place::Headers) => {}
                (Place::Headers, next) => {
                    let Some(host) = &self.asks.host else { return Err(BAD) };
                    // HTTP/1.0 has no chunks, and a server could not see them.
                    let first = self.head.split(|&byte| byte == b'\r').next().unwrap_or_default();
                    if next == Place::Size && first.ends_with(b"1.0") {
                        return Err(BAD);
                    }
                    if self.waiting.len() == AHEAD {
                        return Err(BAD);
                    }
                    self.waiting.push_back(self.head.starts_with(b"HEAD "));
                    let before = self.site.replace(plain(host));
                    let proof = target(&self.head).is_some_and(|path| path.starts_with(PROOFS));
                    if before.is_some() && (before != self.site || proof) {
                        self.rest = data.to_vec();
                        return Ok(true);
                    }
                    self.pass(out);
                }
                // Some servers add the lines after the last chunk to the headers, and nobody needs them.
                (Place::Trailer, Place::Trailer) => self.head.clear(),
                _ => out.append(&mut self.head),
            }
        }
        Ok(false)
    }

    /// Goes on with the request that `hear` has stopped at.
    fn next(&mut self, out: &mut Vec<u8>) -> std::result::Result<(), &'static str> {
        (self.answers, self.over) = (Talk::answers(), false);
        self.pass(out);
        // Only the body of this request can be there: the next one comes after the answer to it.
        let rest = take(&mut self.rest);
        match self.hear(&rest, out)? {
            true => Err("a request to another site before the answer"),
            false => Ok(()),
        }
    }

    /// Passes on the headers of a request and says in them who the client is.
    fn pass(&mut self, out: &mut Vec<u8>) {
        let head = take(&mut self.head);
        let mut lines = head.split_inclusive(|&byte| byte == b'\n');
        out.extend(lines.next().unwrap_or_default());
        let told = lines.clone().find_map(|line| {
            let line = String::from_utf8_lossy(line).to_ascii_lowercase();
            Some(line.strip_prefix("x-forwarded-proto:")?.trim().to_string())
        });
        if let Some(from) = self.from {
            out.extend(format!("X-Forwarded-For: {from}\r\n").as_bytes());
        }
        if self.from.is_some() || self.tls && told.is_none() {
            out.extend(if self.tls { &b"X-Forwarded-Proto: https\r\n"[..] } else { b"X-Forwarded-Proto: http\r\n" });
        }
        self.safe = told.is_some_and(|told| told == "https");
        lines.filter(|line| !self.unwanted(line)).for_each(|line| out.extend(line));
    }

    /// Headers that must not reach the container.
    fn unwanted(&self, line: &[u8]) -> bool {
        let line = String::from_utf8_lossy(line).to_ascii_lowercase();
        let (written, value) = line.split_once(':').unwrap_or_default();
        // Many programs do not tell _ from - in the name of a header, and some take other signs for the same too.
        let plain = |text: &str| text.replace(|sign: char| !sign.is_ascii_alphanumeric(), "-");
        let ours = |name: &str| name.contains("forwarded") || name.contains("real-ip");
        let name = plain(written);
        match name.as_str() {
            // It names headers that the next server must not pass on, and that one would throw away the address of the visitor.
            "connection" => ours(&plain(value)),
            // An upgrade to HTTP/2 would hide the next requests from us. A site may ignore any upgrade, so it is an ordinary request.
            "upgrade" => value.trim_matches([' ', '\t', '\r', '\n']) != "websocket",
            // Written in another way, this is another length than the one we have looked at.
            "content-length" | "transfer-encoding" => written != name,
            // And another address than the one that the server in front of us has written.
            _ => ours(&name) && (self.from.is_some() || written != name),
        }
    }

    /// Takes data from the container, what goes to the client is added to `out`. It sees where each answer ends, and what had to
    /// wait for that goes to the container now. True: there will be no more answers.
    fn answer(&mut self, mut data: &[u8], out: &mut [Vec<u8>; 2]) -> std::result::Result<bool, &'static str> {
        self.over |= data.is_empty();
        while !data.is_empty() {
            let headers = self.answers.place == Place::Headers;
            let begins = self.answers.place == Place::Start;
            if begins {
                // Nobody has asked for this answer. A server in front of us could give it to a visitor of another site.
                if self.waiting.is_empty() {
                    self.over = true;
                    break;
                }
                self.answers.bare = self.waiting.front() == Some(&true);
            }
            let (piece, rest) = data.split_at(self.answers.piece(data));
            data = rest;
            let clear = self.answers.read(piece);
            out[CLIENT].extend(piece);
            // The one that asks for WebSocket is always the last: nothing goes on after it.
            if headers && self.answers.place != Place::Headers && self.waiting.len() == 1 {
                match self.answers.status {
                    101 => self.agreed = self.asks.free(),
                    200.. => self.asks.refused(),
                    _ => {}
                }
            }
            // Such a server could also see the end of this answer earlier than we do, and take the rest for the next one.
            if !clear || self.answers.free() && !self.agreed {
                let site = self.site.as_deref().unwrap_or_default();
                note(&format!("{site} answers not in HTTP or with two lengths, and we do not pass that on. Is geckon.port right?"));
                return Err("nobody knows where the answer ends");
            }
            if !begins && self.answers.place == Place::Start && self.answers.status >= 200 {
                self.waiting.pop_front();
            }
        }
        if self.over {
            self.waiting.clear();
        }
        let rest = take(&mut self.rest);
        match self.hear(&rest, &mut out[SERVER])? {
            true => Err("a request to another site in the middle of an answer"),
            false => Ok(self.over),
        }
    }

    fn state(&self) -> State {
        match self.asks.place {
            Place::Start | Place::Headers if self.waiting.is_empty() && !self.head.is_empty() => State::Greeting,
            Place::Start if self.waiting.is_empty() => State::Silent,
            Place::Body(_) | Place::Size | Place::Break | Place::Trailer => State::Asking,
            _ if self.over => State::Left, // a WebSocket that the site has closed, and the client has not
            _ => State::Waiting,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::{AsRawFd, RawFd};

    use super::*;
    use crate::{
        certificates::tests::{file, with},
        secure::tests::visitor,
        visits,
    };

    const FROM: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7));

    /// Feeds the requests whole and byte by byte: what goes to the container must not depend on that.
    fn hear(from: Option<IpAddr>, text: &str) -> (std::result::Result<bool, &'static str>, String) {
        let feed = |size: usize| {
            let (mut talk, mut out) = (Conversation::new(from), Vec::new());
            let mut parts = text.as_bytes().chunks(size);
            let result =
                parts.try_fold(false, |_, part| talk.hear(part, &mut out).and_then(|turn| if turn { Err("turn") } else { Ok(turn) }));
            (if result == Err("turn") { Ok(true) } else { result }, String::from_utf8(out).unwrap(), talk)
        };
        let (whole, parts) = (feed(usize::MAX), feed(1));
        assert_eq!(whole.0, parts.0, "byte by byte");
        if whole.0.is_ok() {
            assert_eq!((&whole.1, &whole.2.waiting), (&parts.1, &parts.2.waiting), "byte by byte");
        }
        (whole.0, whole.1)
    }

    /// What goes to the client and to the container after this answer.
    fn answer(talk: &mut Conversation, text: &str) -> (String, String, std::result::Result<bool, &'static str>) {
        let mut out = [Vec::new(), Vec::new()];
        let result = talk.answer(text.as_bytes(), &mut out);
        let [client, server] = out.map(|data| String::from_utf8(data).unwrap());
        (client, server, result)
    }

    #[test]
    fn a_client_cannot_pretend_to_be_another_one() {
        let text = "GET / HTTP/1.1\r\nX-Forwarded-For: 1.2.3.4\r\nHost: a.com\r\nX-Real-IP: 1.2.3.4\r\nforwarded: for=1.2.3.4\r\n\
                    X-Forwarded-Proto: https\r\nCookie: x-real-ip\r\nConnection: close\r\n\r\n";
        let ours = "GET / HTTP/1.1\r\nX-Forwarded-For: 203.0.113.7\r\nX-Forwarded-Proto: http\r\nHost: a.com\r\nCookie: x-real-ip\r\n\
                    Connection: close\r\n\r\n";
        assert_eq!(hear(Some(FROM), text).1, ours);
        assert_eq!(hear(None, text).1, text, "another server stands before us and has written it itself");
        // That server passes on what it does not know, and for many sites it is the same name.
        for line in ["X_Forwarded_For: 5.6.7.8\r\n", "X.Real.IP: 5.6.7.8\r\n", "Connection: close, X_Forwarded_For\r\n"] {
            let forged = text.replace("Cookie", &format!("{line}Cookie"));
            assert_eq!((hear(None, &forged).1.as_str(), hear(Some(FROM), &forged).1.as_str()), (text, ours), "{line}");
        }
        // Every request of a connection has these headers.
        assert_eq!(hear(Some(FROM), &text.repeat(2)), (Ok(false), ours.repeat(2)));
    }

    #[test]
    fn a_body_goes_as_it_is() {
        let body = "X-Real-IP: 5\r\nGET / HTTP/1.1\r\nHost: b.com\r\n\r\n";
        let post = format!("POST / HTTP/1.1\r\nHost: a.com\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        assert_eq!(hear(None, &post).1, post);
        let (result, out) = hear(Some(FROM), &post);
        assert!(result == Ok(false) && out.ends_with(body));
        let head = "POST / HTTP/1.1\r\nHost: a.com\r\nTransfer-Encoding: chunked\r\n\r\n";
        let chunks = format!("{head}{:x} ;a=b\r\n{body}\r\n0\r\n\r\n", body.len());
        assert_eq!(hear(None, &chunks.repeat(2)), (Ok(false), chunks.repeat(2)));
        // Some servers would take what comes after the last chunk for headers.
        assert_eq!(hear(None, &format!("{head}0\r\nX-Real-IP: 5\r\nHost: b.com\r\n\r\n")), (Ok(false), format!("{head}0\r\n\r\n")));
        // Or see the end of a line where we do not, and take the rest for a request. An extension looks like a header, but the
        // container needs this line.
        assert_eq!(hear(None, &format!("{head}0\r\rGET /admin HTTP/1.1\r\r")), (Ok(false), head.into()));
        assert!(hear(Some(FROM), &format!("{head}5;real-ip:1\r\n")).1.ends_with("5;real-ip:1\r\n"));
    }

    /// After an upgrade to HTTP/2 every request could say whatever it wants, and the container waits for the body before it agrees.
    #[test]
    fn no_other_upgrade_than_websocket() {
        let ask = "POST / HTTP/1.1\r\nHost: a.com\r\nConnection: Upgrade, HTTP2-Settings\r\nUpgrade: h2c\r\nHTTP2-Settings: AAMA\r\n\
                   Content-Length: 5\r\n\r\nhello";
        assert_eq!(hear(None, &ask.repeat(2)), (Ok(false), ask.replace("Upgrade: h2c\r\n", "").repeat(2)));
        assert_eq!(hear(None, &ask.replace("h2c", "websocket")).0, Err(BAD));
        // The other length is not the one we have looked at.
        let two = ask.replace("Upgrade: h2c", "Content_Length: 50");
        assert_eq!(hear(None, &two).1, two.replace("Content_Length: 50\r\n", ""));
    }

    #[test]
    fn another_site_on_the_same_connection() {
        let first = "GET /1 HTTP/1.1\r\nHost: a.com\r\n\r\n";
        let second = "POST /2 HTTP/1.1\r\nHost: b.com\r\nContent-Length: 5\r\n\r\nhello";
        assert_eq!(hear(None, &first.repeat(3)).0, Ok(false));
        assert_eq!(hear(None, &(first.to_string() + "GET /2 HTTP/1.1\r\nHost: A.com:80\r\n\r\n")).0, Ok(false), "the same name");

        let mut talk = Conversation::new(None);
        assert_eq!(talk.hear(first.as_bytes(), &mut Vec::new()), Ok(false));
        assert_eq!(answer(&mut talk, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").2, Ok(false));
        assert_eq!(talk.state(), State::Silent);
        let mut out = Vec::new();
        assert_eq!(talk.hear(second.as_bytes(), &mut out), Ok(true));
        assert!(out.is_empty(), "the first site gets nothing of a request to the second one");
        assert_eq!((talk.asks.host.as_deref(), talk.waiting.len()), (Some("b.com"), 1));
        talk.next(&mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), second);
        assert_eq!(talk.state(), State::Waiting);
    }

    #[test]
    fn not_a_request() {
        for text in [
            "\x16\x03\x01\x02\n",
            "PRI * HTTP/2.0\r\n\r\n",
            "hello\r\n",
            "GET / HTTP/1.0\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n",
            // Another server would take the name from the first line.
            "GET http://b.com/ HTTP/1.1\r\nHost: a.com\r\n\r\n",
            "CONNECT a.com:80 HTTP/1.1\r\nHost: a.com\r\n\r\n",
            // Or not see a version there.
            "GET / HTTP/1.00\r\nHost: a.com\r\n\r\n",
            "GET /a b HTTP/1.1\r\nHost: a.com\r\n\r\n",
            "GET /\tHTTP/1.0 HTTP/1.1\r\nHost: a.com\r\n\r\n",
            " / HTTP/1.1\r\nHost: a.com\r\n\r\n",
        ] {
            assert_eq!(hear(None, text).0, Err(BAD), "{text}");
        }
        assert_eq!(hear(None, "OPTIONS * HTTP/1.1\r\nHost: a.com\r\n\r\n").0, Ok(false));
        // Another server could see here one request where we see two, or the other way round.
        for headers in [
            "Content-Length: 5\r\nContent-Length: 5\r\n",
            "Content-Length: +5\r\n",
            "Content-Length: 5, 5\r\n",
            "Content-Length:\r\n",
            "Content-Length : 5\r\n",
            "Content-Length: 5\r\nTransfer-Encoding: chunked\r\n",
            "Transfer-Encoding: xchunked\r\n",
            "Transfer-Encoding: gzip, chunked\r\n",
            "X: 1\r\n Content-Length: 5\r\n",
            "X\r\n",
            ": 1\r\n",
            "X: 1\nContent-Length: 5\r\n",
            "Content-Length: 99999999999999999999\r\n",
            "Content-Length: 9999999999999999999\r\n",
            "Content-Length: 010\r\n",
            "\rX: 1\r\n",
            "X: 1\rContent-Length: 5\r\n",
            "X: 1\0\r\n",
            "X\u{a0}: 1\r\n",
            "Transfer-Encoding: \u{a0}chunked\r\n",
        ] {
            assert_eq!(hear(None, &format!("POST / HTTP/1.1\r\nHost: a.com\r\n{headers}\r\n")).0, Err(BAD), "{headers}");
        }
        assert_eq!(hear(None, "POST / HTTP/1.0\r\nHost: a.com\r\nTransfer-Encoding: chunked\r\n\r\n").0, Err(BAD));
        for size in
            ["5;a\nb\r\n", "\r\n", "-1\r\n", "+1\r\n", "0x5\r\n", "ffffffffffffffff\r\n", "2\r\nabcd\r\n", "0\r\nContent-Length: 5\r\n"]
        {
            assert_eq!(
                hear(None, &format!("POST / HTTP/1.1\r\nHost: a.com\r\nTransfer-Encoding: chunked\r\n\r\n{size}")).0,
                Err(BAD),
                "{size}"
            );
        }
        // Old programs write letters with accents in one byte.
        let accent = b"GET /\xe9 HTTP/1.1\r\nHost: a.com\r\nReferer: \xe9\r\n\r\n";
        let (mut talk, mut out) = (Conversation::new(None), Vec::new());
        assert!(talk.hear(accent, &mut out) == Ok(false) && out == accent);
        let long = format!("GET / HTTP/1.1\r\nHost: a.com\r\n{}", "Cookie: 1\r\n".repeat(6000));
        assert_eq!(hear(None, &long).0, Err("431 Request Header Fields Too Large"));
    }

    /// After every line of the talk: whether the client still waits for something.
    #[test]
    fn a_silent_client_and_a_waiting_one() {
        let get = "GET / HTTP/1.1\r\nHost: a.com\r\n\r\n";
        let head = "HEAD / HTTP/1.1\r\nHost: a.com\r\n\r\n";
        let socket = "GET / HTTP/1.1\r\nHost: a.com\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n";
        let long = "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n";
        for (ask, answers) in [
            (get, vec![("HTTP/1.1 200 OK\r\nContent-Length: 4\r\n", false), ("\r\nab", false), ("cd", true)]),
            (get, vec![("HTTP/1.1 304 Not Modified\r\nContent-Length: 4\r\n\r\n", true)]),
            (head, vec![("HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n", true)]),
            (get, vec![("HTTP/1.1 103 Early Hints\r\nLink: x\r\n\r\n", false), (long, false), ("abcd", true)]),
            (get, vec![("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n", false), ("2\r\nab\r\n", false), ("0\r\n\r\n", true)]),
            // Nobody knows where this one ends, until the connection does.
            (get, vec![("HTTP/1.1 200 OK\r\n\r\n", false), ("data: 1\n\n", false), ("", true)]),
            (socket, vec![("HTTP/1.1 101 Switching Protocols\r\n\r\n", false), ("\x01\x02", false)]),
            (socket, vec![("HTTP/1.1 400 Bad Request\r\nContent-Length: 2\r\n\r\n", false), ("no", true)]),
        ] {
            let mut talk = Conversation::new(None);
            assert_eq!(talk.state(), State::Silent);
            talk.hear(&ask.as_bytes()[..5], &mut Vec::new()).unwrap();
            assert_eq!(talk.state(), State::Greeting);
            talk.hear(&ask.as_bytes()[5..], &mut Vec::new()).unwrap();
            assert_eq!(talk.state(), State::Waiting);
            for (text, silent) in answers {
                assert_eq!(answer(&mut talk, text), (text.into(), String::new(), Ok(text.is_empty())));
                assert_eq!(talk.state() == State::Silent, silent, "{ask}{text}");
            }
            // The site ends the connection. Then nobody waits for anything.
            assert_eq!(answer(&mut talk, "").2, Ok(true));
            assert!(talk.state() == if talk.agreed { State::Left } else { State::Silent });
        }
        let mut talk = Conversation::new(None);
        talk.hear(b"POST / HTTP/1.1\r\nHost: a.com\r\nContent-Length: 9\r\n\r\nabc", &mut Vec::new()).unwrap();
        assert_eq!(talk.state(), State::Asking);
    }

    /// What comes after a request for WebSocket is a request too, until the container has agreed.
    #[test]
    fn nothing_slips_in_after_an_upgrade() {
        let ask = "GET / HTTP/1.1\r\nHost: a.com\r\nUpgrade: websocket\r\n\r\n";
        let forged = "GET /admin HTTP/1.1\r\nHost: a.com\r\nX-Real-IP: 127.0.0.1\r\n\r\n";
        for (text, passed) in [
            ("HTTP/1.1 101 Switching Protocols\r\n\r\n", forged.to_string()),
            ("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n", forged.replace("X-Real-IP: 127.0.0.1\r\n", "")),
        ] {
            let (mut talk, mut out) = (Conversation::new(Some(FROM)), Vec::new());
            talk.hear((ask.to_string() + forged).as_bytes(), &mut out).unwrap();
            assert!(String::from_utf8(out).unwrap().ends_with("Upgrade: websocket\r\n\r\n"));
            assert_eq!(answer(&mut talk, &text[..20]).1, "");
            let out = answer(&mut talk, &text[20..]).1.replace("X-Forwarded-For: 203.0.113.7\r\nX-Forwarded-Proto: http\r\n", "");
            assert_eq!(out, passed);
        }
        let mut talk = Conversation::new(None);
        assert_eq!(talk.hear((ask.to_string() + &"x".repeat(70_000)).as_bytes(), &mut Vec::new()), Err(BAD));

        // The answer to the request before it says nothing about WebSocket.
        let get = "GET / HTTP/1.1\r\nHost: a.com\r\n\r\n";
        let (mut talk, mut out) = (Conversation::new(None), Vec::new());
        talk.hear([get, ask, forged].concat().as_bytes(), &mut out).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), [get, ask].concat());
        assert_eq!(answer(&mut talk, "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").1, "");
        assert_eq!(answer(&mut talk, "HTTP/1.1 101 Switching Protocols\r\n\r\n").1, forged);
        // Neither does something that is not an answer: some sites send a body after 204.
        let mut talk = Conversation::new(None);
        talk.hear([get, ask, forged].concat().as_bytes(), &mut Vec::new()).unwrap();
        let (_, server, result) = answer(&mut talk, "HTTP/1.1 204 No Content\r\n\r\n101 null\r\n");
        assert!(server.is_empty() && result.is_err());
    }

    /// Behind another web server that keeps one connection for all, a visitor of another site would get it.
    #[test]
    fn an_answer_that_nobody_has_asked_for() {
        let get = "GET / HTTP/1.1\r\nHost: a.com\r\n\r\n";
        let one = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
        for (asked, told, passed) in [(1, 2, 1), (2, 2, 2), (2, 3, 2)] {
            for size in [1, 1000] {
                let mut talk = Conversation::new(None);
                talk.hear(get.repeat(asked).as_bytes(), &mut Vec::new()).unwrap();
                let (mut got, mut over) = (String::new(), false);
                for part in one.repeat(told).as_bytes().chunks(size) {
                    let (client, _, result) = answer(&mut talk, std::str::from_utf8(part).unwrap());
                    got += &client;
                    over = result.unwrap();
                }
                assert_eq!((got, over), (one.repeat(passed), told > asked), "{asked} {told}");
            }
        }
        // One that ends in two places could have another one in it.
        let ok = "HTTP/1.1 200 OK\r\n";
        for (told, clear) in [
            ("Content-Length: 5\r\nContent-Length: 50\r\n", false),
            ("Content-Length: 50\r\nTransfer-Encoding: chunked\r\n", false),
            ("Transfer-Encoding: chunked, identity\r\n", false),
            ("Transfer-Encoding : chunked\r\n", false),
            ("Content-Length: +5\r\n", false),
            ("Transfer-Encoding: chunked\r\n\r\n0x5\r\n", false),
            ("content-length:5\r\nX Y: 1\r\nLength\r\n\r\nhello", true),
            ("Transfer-Encoding: Chunked\r\n\r\n5;a=b\r\nhello\r\n0\r\nX: 1\r\n\r\n", true),
            ("\r\nup to the end of the connection\r\n\r\n", true),
        ] {
            let mut talk = Conversation::new(None);
            talk.hear(get.as_bytes(), &mut Vec::new()).unwrap();
            assert_eq!(answer(&mut talk, &[ok, told].concat()).2.is_ok(), clear, "{told}");
        }
        for told in ["-ERR unknown command\r\n", "HTTP/1.1 101 Switching Protocols\r\n\r\n"] {
            let mut talk = Conversation::new(None);
            talk.hear(get.as_bytes(), &mut Vec::new()).unwrap();
            assert!(answer(&mut talk, told).2.is_err());
        }
        // Nor do we keep the requests of a client that does not wait for the answers.
        assert_eq!(hear(None, &get.repeat(100)).0, Ok(false));
        assert_eq!(hear(None, &get.repeat(101)).0, Err(BAD));
    }

    /// A client, geckon and the site a.com. What the client says in the end, and what the site does, if somebody comes to it.
    /// The client is far away and slow: only so many bytes for it may be on the way.
    fn serve<T, U: Send>(way: i32, client: impl FnOnce(TcpStream) -> T, site: impl FnOnce(TcpStream) -> U + Send) -> (T, Option<U>) {
        let home = Home("/nowhere".into());
        come(HTTP, Certificates::new(&home), way, client, site)
    }

    /// The same at one of the two doors. The site b.com is there too.
    fn come<T, U: Send>(
        which: usize,
        certificates: Certificates,
        way: i32,
        client: impl FnOnce(TcpStream) -> T,
        site: impl FnOnce(TcpStream) -> U + Send,
    ) -> (T, Option<U>) {
        let _alone = lock(&visits::ALONE);
        let [host, door] = [(); 2].map(|()| TcpListener::bind("127.0.0.1:0").unwrap());
        let SocketAddr::V4(at) = host.local_addr().unwrap() else { panic!() };
        let home = Home("/nowhere".into());
        let intake = Intake::new(&home, Arc::new(Projects::new(home.clone())), Arc::new(certificates));
        *lock(&intake.doors[HTTPS].open) = Ok(());
        for name in ["a.com", "b.com"] {
            intake.sites.write().unwrap().insert(name.into(), Site { container: "a".into(), address: Ok(at), group: None });
        }
        let limit = |socket: RawFd, name, size: i32| socket::option(socket, libc::SOL_SOCKET, name, &size);
        limit(door.as_raw_fd(), libc::SO_RCVBUF, 4096); // its connections take this over
        let ours = TcpStream::connect(door.local_addr().unwrap()).unwrap();
        limit(ours.as_raw_fd(), libc::SO_SNDBUF, way);
        let visitor = door.accept().unwrap().0;
        visitor.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        host.set_nonblocking(true).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let seat = Visit::begin(&ours, FROM).unwrap();
                let _ = intake.serve(ours.try_clone().unwrap(), FROM, &seat, which);
                drop(ours);
            });
            let site = scope.spawn(move || {
                let server = (0..20).find_map(|_| {
                    sleep(Duration::from_millis(10));
                    host.accept().ok()
                })?;
                server.0.set_nonblocking(false).unwrap();
                Some(site(server.0))
            });
            (client(visitor), site.join().unwrap())
        })
    }

    const HELLO: &str = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";

    #[test]
    fn only_what_we_have_looked_at_comes_to_the_site() {
        let ask = |asked: &str| {
            serve(
                4096,
                |mut client| {
                    client.write_all(asked.as_bytes()).unwrap();
                    let mut told = String::new();
                    client.read_to_string(&mut told).unwrap();
                    told.lines().next().unwrap_or_default().to_string()
                },
                |mut server| {
                    let mut buffer = [0; 4096];
                    let size = server.read(&mut buffer).unwrap();
                    server.write_all(HELLO.as_bytes()).unwrap();
                    String::from_utf8_lossy(&buffer[..size]).into_owned()
                },
            )
        };
        let get = "GET / HTTP/1.1\r\nHost: a.com\r\n\r\n";
        let (told, heard) = ask(get);
        assert!(told == "HTTP/1.1 200 OK" && heard.unwrap().starts_with("GET / HTTP/1.1\r\nX-Forwarded-For: 203.0.113.7\r\n"));
        // The second request is for another site. Its body must not get to the first one, whatever is in it.
        let forged = "GET /admin HTTP/1.1\r\nHost: a.com\r\nX-Real-IP: 127.0.0.1\r\n\r\n";
        let post = format!("POST / HTTP/1.1\r\nHost: c.com\r\nContent-Length: {}\r\n\r\n{forged}\r\n", forged.len());
        assert_eq!(ask(&[get, &post].concat()), ("HTTP/1.1 400 Bad Request".into(), None));
        // We do not wait for the rest of the next request: a stranger could make us keep them without an end.
        assert_eq!(ask(&[&get.replace("a.com", "c.com"), "GET"].concat()).0, "HTTP/1.1 404 Not Found");
    }

    /// The site has answered everything, and whatever ends the connection after that, the client gets all of it and no more.
    #[test]
    fn a_whole_answer_gets_to_the_client() {
        let read = |mut client: TcpStream| {
            let mut told = String::new();
            client.read_to_string(&mut told).unwrap();
            told
        };
        // An upload is refused at once, and the site closes without looking at it. For Linux this is a break.
        let refusal = |size| format!("HTTP/1.1 413 Payload Too Large\r\nContent-Length: {size}\r\n\r\n{}", "x".repeat(size));
        let long = refusal(100_000);
        let (told, _) = serve(
            1 << 20,
            |client| {
                let mut asks = client.try_clone().unwrap();
                let upload = std::thread::spawn(move || {
                    let _ = asks.write_all(b"POST / HTTP/1.1\r\nHost: a.com\r\nContent-Length: 20000000\r\n\r\n");
                    asks.write_all(&vec![0; 20_000_000])
                });
                sleep(Duration::from_millis(500));
                let told = read(client);
                let _ = upload.join().unwrap();
                told
            },
            |mut server| {
                assert!(server.read(&mut [0; 4096]).unwrap() > 0);
                server.write_all(long.as_bytes()).unwrap();
                sleep(Duration::from_millis(200));
                assert!(!socket::unsent(&server));
            },
        );
        assert!(told == long, "{} of {} bytes", told.len(), long.len());
        // The next request is not a request, and most of the answer to the first one has not left us yet.
        let short = refusal(30_000);
        let (told, _) = serve(
            4096,
            |mut client| {
                client.write_all(b"GET / HTTP/1.1\r\nHost: a.com\r\n\r\n").unwrap();
                sleep(Duration::from_millis(300));
                client.write_all(b"hello\r\n").unwrap();
                sleep(Duration::from_millis(300));
                read(client)
            },
            |mut server| {
                assert!(server.read(&mut [0; 4096]).unwrap() > 0);
                server.write_all(short.as_bytes()).unwrap();
                let _ = server.read(&mut [0; 4096]);
            },
        );
        assert!(told == short, "{} of {} bytes", told.len(), short.len());
        // This site goes on talking, and does not end the connection itself.
        let (told, _) = serve(
            4096,
            |mut client| {
                client.write_all(b"GET / HTTP/1.1\r\nHost: a.com\r\n\r\n").unwrap();
                read(client)
            },
            |mut server| {
                assert!(server.read(&mut [0; 4096]).unwrap() > 0);
                server.write_all(HELLO.repeat(2).as_bytes()).unwrap();
                let _ = server.read(&mut [0; 4096]);
            },
        );
        assert_eq!(told, HELLO);
    }

    /// What the client gets for this, and what the site does. The certificate is for a.com.
    fn ask(which: usize, name: &str, asked: &str) -> (Result<String>, Option<String>) {
        let file = file("a.com", 1_700_000_000, 4_000_000_000);
        let (certificates, home) = with("intake", "a.com", &file);
        std::fs::remove_dir_all(&home.0).unwrap();
        certificates.prove("a.com", "token", "it is me".into());
        let client = |mut client: TcpStream| {
            let (mut tls, mut told) = (visitor(name, &file), String::new());
            let mut talk = |line: &mut dyn ReadWrite| line.write_all(asked.as_bytes()).and_then(|()| line.read_to_string(&mut told));
            let result = if which == HTTPS { talk(&mut rustls::Stream::new(&mut tls, &mut client)) } else { talk(&mut client) };
            result.map(|_| told)
        };
        come(which, certificates, 1 << 20, client, |mut server| {
            let (mut heard, mut buffer) = (String::new(), [0; 4096]);
            while let Ok(size @ 1..) = server.read(&mut buffer) {
                let part = String::from_utf8_lossy(&buffer[..size]);
                heard += &part;
                part.matches("\r\n\r\n").for_each(|_| _ = server.write_all(LONG.as_bytes()));
                if part.contains("Connection: close") {
                    break;
                }
            }
            heard
        })
    }

    trait ReadWrite: Read + Write {}
    impl<T: Read + Write> ReadWrite for T {}

    static LONG: std::sync::LazyLock<String> =
        std::sync::LazyLock::new(|| format!("HTTP/1.1 200 OK\r\nContent-Length: 300000\r\n\r\n{}", "x".repeat(300_000)));

    #[test]
    fn the_same_over_https() {
        let get = "GET / HTTP/1.1\r\nHost: a.com\r\nX-Forwarded-Proto: http\r\n";
        let (told, heard) = ask(HTTPS, "a.com", &format!("{get}\r\n{get}Connection: close\r\n\r\n"));
        let ours = "GET / HTTP/1.1\r\nX-Forwarded-For: 203.0.113.7\r\nX-Forwarded-Proto: https\r\nHost: a.com\r\n";
        assert_eq!(heard.unwrap(), format!("{ours}\r\n{ours}Connection: close\r\n\r\n"));
        assert!(told.is_ok_and(|told| told == LONG.repeat(2)), "whole and with a goodbye");
        // Nobody goes to the site because of these.
        let first = |(told, heard): (Result<String>, Option<String>)| (told.unwrap().lines().next().unwrap_or_default().to_string(), heard);
        for name in ["b.com", ""] {
            let (told, heard) = ask(HTTPS, name, &format!("{get}\r\n"));
            assert!(told.is_err() && heard.is_none(), "{name}");
        }
        assert_eq!(first(ask(HTTPS, "a.com", "GET / HTTP/1.1\r\nHost: b.com\r\n\r\n")), ("HTTP/1.1 421 Misdirected Request".into(), None));
        assert_eq!(first(ask(HTTPS, "a.com", "hello\r\n")), ("HTTP/1.1 400 Bad Request".into(), None));
        assert!(ask(HTTP, "", "\x16\x03\x01\x02\0").0.is_ok_and(|told| told.starts_with("HTTP/1.1 400")), "TLS where there is none");
    }

    /// What the client hears if it says all this at once, maybe with a goodbye. The site has a short answer and does not end the
    /// connection itself.
    fn at_once(asked: &str, goodbye: bool) -> Result<String> {
        let file = file("a.com", 1_700_000_000, 4_000_000_000);
        let (certificates, home) = with("hurry", "a.com", &file);
        std::fs::remove_dir_all(&home.0).unwrap();
        let client = |mut client: TcpStream| {
            let mut tls = visitor("a.com", &file);
            tls.complete_io(&mut client).unwrap();
            tls.writer().write_all(asked.as_bytes()).unwrap();
            if goodbye {
                tls.send_close_notify();
            }
            let (mut data, mut told) = (Vec::new(), String::new());
            while tls.wants_write() {
                tls.write_tls(&mut data).unwrap();
            }
            client.write_all(&data).unwrap();
            rustls::Stream::new(&mut tls, &mut client).read_to_string(&mut told).map(|_| told)
        };
        let (told, _) = come(HTTPS, certificates, 1 << 20, client, |mut server| {
            assert!(server.read(&mut [0; 4096]).unwrap() > 0);
            server.write_all(HELLO.as_bytes()).unwrap();
            let _ = server.read(&mut [0; 4096]);
        });
        told
    }

    #[test]
    fn a_client_in_a_hurry() {
        assert_eq!(at_once("GET / HTTP/1.1\r\nHost: a.com\r\n\r\n", true).unwrap(), HELLO);
        // The site does not want WebSocket. The client has not waited for that and goes on with something that is not a request, so
        // this is the end, but the answer must still go to it encrypted.
        let told = at_once("GET / HTTP/1.1\r\nHost: a.com\r\nUpgrade: websocket\r\n\r\nhello\r\n", false);
        assert_eq!(told.unwrap(), HELLO);
    }

    #[test]
    fn what_we_answer_instead_of_the_site() {
        let get = |path: &str, more: &str| format!("GET {path} HTTP/1.1\r\nHost: a.com\r\n{more}Connection: close\r\n\r\n");
        let (told, heard) = ask(HTTP, "", &get("/a?b=c", ""));
        let told = told.unwrap();
        let ours = "HTTP/1.1 308 Permanent Redirect\r\nLocation: https://a.com/a?b=c\r\nCache-Control: max-age=3600\r\n";
        assert!(told.starts_with(ours) && heard.is_none(), "{told}");
        // There is no certificate for this one, and that one is on https already as far as somebody before us.
        for asked in [get("/", "").replace("a.com", "b.com"), get("/", "X-Forwarded-Proto: https\r\n"), get("*", "")] {
            assert!(ask(HTTP, "", &asked).1.is_some(), "{asked}");
        }
        let proof = format!("{PROOFS}token");
        for which in [HTTP, HTTPS] {
            let (told, heard) = ask(which, "a.com", &get(&proof, ""));
            assert!(told.unwrap().ends_with("\r\n\r\nit is me") && heard.is_none());
        }
        // The site may ask an authority itself, and then these are not for us.
        for asked in [get(&format!("{PROOFS}other"), "X-Forwarded-Proto: https\r\n"), get(&proof, "").replace("a.com", "b.com")] {
            assert!(ask(HTTP, "", &asked).1.is_some_and(|heard| heard.contains(PROOFS)), "{asked}");
        }
        // Another server in front of us may use one connection for all.
        let mut talk = Conversation::new(None);
        assert_eq!(talk.hear(b"GET / HTTP/1.1\r\nHost: a.com\r\n\r\n", &mut Vec::new()), Ok(false));
        assert_eq!(answer(&mut talk, HELLO).0, HELLO);
        let mut out = Vec::new();
        assert_eq!((talk.hear(get(&proof, "").as_bytes(), &mut out), out.len()), (Ok(true), 0));
        talk.next(&mut out).unwrap();
        assert_eq!((target(&out), String::from_utf8_lossy(&out).into_owned()), (Some(&*proof), get(&proof, "")));
        // Whoever comes over https from this server itself says nothing about that.
        for (more, says) in [("", "https"), ("X-Forwarded-Proto: http\r\n", "http")] {
            let (mut talk, mut out) = (Conversation::new(None), Vec::new());
            talk.tls = true;
            talk.hear(get("/", more).as_bytes(), &mut out).unwrap();
            let out = String::from_utf8(out).unwrap();
            assert!(out.matches("X-Forwarded-Proto").count() == 1 && out.contains(&format!("X-Forwarded-Proto: {says}\r\n")), "{out}");
        }
    }

    #[test]
    fn opens_only_what_was_asked_for() {
        let port = || TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let list = json!([{
            "Names": ["/a"], "State": "running", "Labels": { "geckon.site": "a.com" }, "Ports": [{ "PrivatePort": 80, "Type": "tcp" }],
            "NetworkSettings": { "Networks": { "own": { "IPAddress": "172.18.0.2" } } },
        }]);
        let agreed = "https_terms=agree\nhttps_email=me@a.com\n";
        for (settings, sites, open) in [
            ("", 1, [true, false]),
            ("https_terms=agree\n", 1, [true, false]),
            ("https_terms=no\nhttps_email=me@a.com\n", 1, [true, false]),
            (agreed, 1, [true, true]),
            (agreed, 0, [false, false]),
            (&format!("{agreed}names_port=0\n"), 1, [false, false]),
            (&format!("{agreed}https_port=0\n"), 1, [true, false]),
        ] {
            let home = Home(std::env::temp_dir().join(format!("geckon-doors-{}", std::process::id())));
            std::fs::create_dir_all(&home.0).unwrap();
            // The first line with a name is the one that counts.
            std::fs::write(home.0.join("config"), format!("{settings}names_port={}\nhttps_port={}\n", port(), port())).unwrap();
            let projects = Arc::new(Projects::new(home.clone()));
            let intake = Arc::new(Intake::new(&home, projects, Arc::new(Certificates::new(&home))));
            let list = if sites > 0 { list.clone() } else { json!([]) };
            assert!(!intake.update(&list), "nothing to try again");
            assert_eq!([HTTP, HTTPS].map(|which| intake.doors[which].is_open()), open, "{settings} {sites}");
            // Whoever has other ports has another web server, and we do not advise to turn https on.
            assert!(!intake.report().contains("is off"), "{}", intake.report());
            std::fs::remove_dir_all(&home.0).unwrap();
        }
    }

    #[test]
    fn only_those_with_a_name_are_visible() {
        let container = |name: &str, state: &str, created: u64, site: &str, ports: &[u16]| {
            let declared: Vec<_> = ports.iter().map(|port| json!({ "PrivatePort": port, "Type": "tcp" })).collect();
            json!({
                "Names": [format!("/{name}")], "State": state, "Created": created, "Ports": declared,
                "Labels": { "geckon.site": site, "com.docker.compose.project": "shop", "com.docker.compose.service": name },
                "NetworkSettings": { "Networks": { "own": { "IPAddress": "172.18.0.2" } } },
            })
        };
        let labelled = |mut container: Value, name: &str, value: &str| {
            container["Labels"][name] = json!(value);
            container
        };
        // A port that is published only for the owner must not take the place of the site.
        let mut debugged = container("debugged", "running", 1, "debugged.com", &[4000, 9229]);
        debugged["Ports"][1]["PublicPort"] = json!(9229);
        // Docker gives the newest first.
        let sites = sites(&json!([
            labelled(container("job", "running", 9, "job.com", &[3000]), "com.docker.compose.oneoff", "True"),
            container("next", "created", 8, "shop.com, up.com", &[]),
            container("new", "running", 7, "shop.com new.com", &[3000]),
            container("old", "paused", 6, "Shop.com, www.shop.com:80", &[3000]),
            container("older", "exited", 5, "shop.com, up.com", &[]),
            container("adminer", "running", 4, "", &[8080]),
            debugged,
            container("caddy", "running", 1, "caddy.com", &[80, 443, 2019]),
            labelled(container("two", "running", 1, "two.com", &[4000, 9229]), "geckon.port", "4000"),
        ]));
        let found: Vec<_> = sites.iter().map(|(name, site)| (name.as_str(), site.container.as_str(), site.address.clone())).collect();
        let at = |port| Ok(SocketAddrV4::new(Ipv4Addr::new(172, 18, 0, 2), port));
        let why = "container debugged declares 4000, 9229, set the label geckon.port to choose one";
        assert_eq!(
            found,
            [
                ("caddy.com", "caddy", at(80)),
                ("debugged.com", "debugged", Err(why.into())),
                ("new.com", "new", at(3000)),
                ("shop.com", "old", at(3000)),
                ("two.com", "two", at(4000)),
                ("up.com", "older", Err("container older is not running".into())),
                ("www.shop.com", "old", at(3000)),
            ]
        );
    }

    #[test]
    fn where_to_listen() {
        for (given, place) in [("8080", "[::]:8080"), ("0", "[::]:0"), ("127.0.0.1:80", "127.0.0.1:80"), ("[::1]:80", "[::1]:80")] {
            assert_eq!(door(given), Some(place.parse().unwrap()));
        }
        ["localhost:8080", "80a", "127.0.0.1", "70000", ""].iter().for_each(|given| assert_eq!(door(given), None, "{given}"));
    }

    #[test]
    fn names_of_sites() {
        for (host, name) in [("Shop.Example.com", "shop.example.com"), ("a.com:8080", "a.com"), ("a.com.", "a.com"), ("[::1]:80", "[::1]")]
        {
            assert_eq!(plain(host), name);
        }
    }
}
