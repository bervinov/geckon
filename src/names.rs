//! Addresses like http://service.project.localhost: sites of containers without -p.
//!
//! Browsers and macOS themselves send *.localhost names to this Mac, so neither DNS nor root is needed. The
//! background process listens on port 80, chooses a container by the Host header of the first request and hands the
//! connection over to the process of the virtual machine. From there it goes as through an ordinary port, past this
//! process. After `geckon https on` it listens on port 443 too and decrypts the traffic itself (see names/secure.rs).

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    io::Write,
    net::{Shutdown, SocketAddrV4, TcpListener, TcpStream},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    sync::{
        Arc, Mutex, PoisonError, RwLock,
        mpsc::{Sender, channel},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use rustls::ServerConfig;
use serde_json::{Value, json};

use crate::{
    Result,
    carry::{pair, peek},
    home::Home,
    https::Authority,
    listen::listen_tcp,
    net::{
        self, Network,
        door::{punctual, welcome},
    },
    projects::Projects,
    sites::{Site, find, listed, sites},
    socket,
    talk::{Talk, part, response},
    threads::{lock, spawn},
};

mod secure;
#[cfg(test)]
mod tests;

/// How long we wait for the client to say which site it wants: browsers also open connections in reserve.
const PATIENCE: Duration = Duration::from_secs(60);
pub struct Names {
    home: Home,
    network: Network,
    /// Connections that the VM has not taken yet. In the same order as the commands in `network`.
    flying: Sender<TcpStream>,
    projects: Arc<Projects>,
    sites: RwLock<BTreeMap<String, Site>>,
    /// For https and for http. Addresses in status come from the first one that is open.
    gates: [Gate; 2],
}

/// A port of the Mac where we wait.
#[derive(Default)]
struct Gate {
    /// 0: not needed.
    port: u16,
    secure: bool,
    listener: Mutex<Option<Listener>>,
    /// What we write in status if another program has taken the port.
    busy: Mutex<Option<String>>,
}

impl Names {
    pub fn new(home: &Home, network: Network, flying: Sender<TcpStream>, projects: Arc<Projects>) -> Self {
        let port = |value: Option<String>, usual| value.and_then(|v| v.parse().ok()).unwrap_or(usual);
        let gate = |secure, port| Gate { secure, port, ..Gate::default() };
        let gates = [gate(true, port(home.setting("https_port"), 443)), gate(false, port(home.setting("names_port"), 80))];
        Names { home: home.clone(), network, flying, projects, sites: RwLock::default(), gates }
    }

    /// Updates the addresses from the list of running containers. `owner` names a container that has opened our port
    /// itself: it needs the port more. Returns lines for status, and true if another program has taken the port.
    pub fn update<'a>(self: &Arc<Self>, list: &Value, owner: impl Fn(u16) -> Option<&'a String>) -> (String, bool) {
        let sites = sites(list);
        let shown: Vec<_> = listed(&sites).map(|(name, site)| (name.to_string(), site.container.clone())).collect();
        *self.sites.write().unwrap_or_else(PoisonError::into_inner) = sites;

        let (mut text, mut trouble, mut again) = (String::new(), String::new(), false);
        for gate in &self.gates {
            let authority = if gate.secure { Authority::load(&self.home) } else { None };
            if gate.port == 0 || shown.is_empty() || gate.secure && authority.is_none() {
                gate.shut(); // we do not hold the port without need: other programs may want it too
            } else if let Some(owner) = owner(gate.port) {
                gate.shut();
                trouble += &format!("sites   {}*.localhost do not work: container {owner} uses port {}\n", gate.scheme(), gate.port);
            } else if let Err(busy) = gate.open(self, authority) {
                (trouble, again) = (trouble + &busy, true);
            } else if text.is_empty() {
                for (name, container) in &shown {
                    let _ = writeln!(text, "site    {} {container}", gate.link(name));
                }
            }
        }
        (text + &trouble, again)
    }

    /// Addresses for an answer that we give ourselves.
    fn list(&self, gate: &Gate) -> String {
        let sites = self.sites.read().unwrap_or_else(PoisonError::into_inner);
        listed(&sites).map(|(name, _)| gate.link(name) + "\n").collect()
    }

    /// Addresses for `geckon status --json`, complete. No open ports, no addresses.
    pub fn json(&self) -> Vec<Value> {
        let Some(gate) = self.gates.iter().find(|gate| lock(&gate.listener).is_some()) else { return Vec::new() };
        let sites = self.sites.read().unwrap_or_else(PoisonError::into_inner);
        listed(&sites).map(|(name, site)| json!({ "container": site.container, "url": gate.link(name) })).collect()
    }

    /// Accepts connections while the port is ours. net/door.rs tells why it is in such a hurry.
    fn receive(self: &Arc<Self>, listeners: &[TcpListener], stop: &UnixStream, secure: Option<Arc<ServerConfig>>) {
        // Accepting a client is quicker than starting a thread for it, so another thread, an ordinary one, does that.
        let (accepted, clients) = channel();
        let names = self.clone();
        spawn(move || {
            for client in clients {
                let names = names.clone();
                match secure.clone() {
                    None => spawn(move || _ = names.meet(client)),
                    // The usual small stack is not enough for a handshake.
                    Some(secure) => {
                        let _ = thread::Builder::new().stack_size(512 << 10).spawn(move || _ = names.meet_secure(client, secure));
                    }
                }
            }
        });
        punctual();
        let fds = listeners.iter().map(AsRawFd::as_raw_fd).chain([stop.as_raw_fd()]);
        let mut events: Vec<_> = fds.map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
        loop {
            // SAFETY: the entries and their number belong to the same `events`.
            unsafe { libc::poll(events.as_mut_ptr(), events.len() as u32, -1) };
            if events.last().is_some_and(|event| event.revents != 0) {
                return;
            }
            for (listener, _) in listeners.iter().zip(&events).filter(|(_, event)| event.revents != 0) {
                // Ports below 1024 listen on all addresses, and we answer only this Mac.
                welcome(listener, |client, peer| match peer.to_canonical().is_loopback() {
                    true => _ = accepted.send(client),
                    false => socket::sever(&client),
                });
            }
        }
    }

    /// Learns which site the client wants, wakes the project and hands the connection to the virtual machine.
    fn meet(&self, client: TcpStream) -> Result {
        client.set_nonblocking(false)?;
        client.set_read_timeout(Some(PATIENCE))?;
        match self.find(&self.gates[1], first_host(&client)?.as_deref()) {
            Ok(address) => self.hand_over(address, client),
            Err(text) => {
                (&client).write_all(text.as_bytes())?;
                Ok(part(&client)?)
            }
        }
    }

    /// The same for https. Decrypted data goes to the virtual machine over another connection, we carry it to the end.
    fn meet_secure(&self, client: TcpStream, config: Arc<ServerConfig>) -> Result {
        client.set_nonblocking(false)?;
        client.set_read_timeout(Some(PATIENCE))?;
        let client = secure::Client::greet(client, config)?;
        let found = match client.names() {
            // The certificate was issued for one name, and the request is for another. Browsers do not do this.
            (greeted, Some(host)) if greeted.and_then(own_name) != own_name(host) => Err(misdirected()),
            (_, host) => self.find(&self.gates[0], host),
        };
        match found {
            Ok(address) => {
                let (ours, theirs) = pair()?;
                self.hand_over(address, theirs)?;
                Ok(client.carry(ours)?)
            }
            Err(text) => Ok(client.answer(&text)?),
        }
    }

    fn hand_over(&self, address: SocketAddrV4, client: TcpStream) -> Result {
        self.projects.touch_address((*address.ip()).into()); // if the project is asleep, returns when it has woken up
        let network = lock(&self.network);
        net::join(&network.0, address, client.as_raw_fd())?;
        Ok(self.flying.send(client)?)
    }

    /// The address of a site in Linux, or a ready answer if there is no such site.
    fn find(&self, gate: &Gate, host: Option<&str>) -> std::result::Result<SocketAddrV4, String> {
        let Some(host) = host else {
            return Err(response("400 Bad Request", "geckon understands only HTTP/1.1 with a Host header here.\n"));
        };
        // Somebody else's name can point to this Mac on purpose: this way a site on the internet
        // would get around the protection of the browser and read the answer of a container.
        let Some(name) = own_name(host) else { return Err(misdirected()) };
        let site = find(&self.sites.read().unwrap_or_else(PoisonError::into_inner), &name).map(|site| site.address.clone());
        let mut text = match site {
            Some(Ok(address)) => return Ok(address),
            Some(Err(why)) => format!("No site at {}: {why}.\n\n", gate.link(&name)),
            None if name.is_empty() => String::new(),
            None => format!("Nothing is called {}.\n\n", gate.link(&name)),
        };
        text += "Sites of geckon containers:\n";
        Err(response("404 Not Found", &(text + &self.list(gate))))
    }
}

impl Gate {
    fn scheme(&self) -> &str {
        if self.secure { "https://" } else { "http://" }
    }

    fn link(&self, name: &str) -> String {
        let link = format!("{}{name}.localhost", self.scheme());
        if self.port == if self.secure { 443 } else { 80 } { link } else { format!("{link}:{}", self.port) }
    }

    fn shut(&self) {
        (*lock(&self.listener), *lock(&self.busy)) = (None, None);
    }

    /// Opens the port if it is not open yet. An error is a line for status: the port is taken.
    fn open(&self, names: &Arc<Names>, authority: Option<Authority>) -> std::result::Result<(), String> {
        let (mut listener, mut busy) = (lock(&self.listener), lock(&self.busy));
        let certificate = authority.as_ref().map(|authority| authority.certificate.clone());
        if listener.as_ref().is_some_and(|listener| listener.certificate == certificate) {
            return Ok(());
        }
        *listener = None; // the authority was issued anew
        match (Listener::open(names, self.port, authority), busy.take()) {
            (Ok(new), None) => {
                *listener = Some(new);
                Ok(())
            }
            // It has just become free. The program could be simply restarting, so we do not take the port at once.
            (Ok(_), Some(text)) => Err(text),
            (Err(error), _) => {
                let text = format!("sites   {}*.localhost do not work on port {}: {error}\n", self.scheme(), self.port);
                *busy = Some(text.clone());
                Err(text)
            }
        }
    }
}

/// An open port for names. It is closed when dropped.
struct Listener {
    stop: UnixStream,
    thread: Option<JoinHandle<()>>,
    /// Of the certificate authority.
    certificate: Option<Vec<u8>>,
}

impl Listener {
    fn open(names: &Arc<Names>, port: u16, authority: Option<Authority>) -> Result<Self> {
        let certificate = authority.as_ref().map(|authority| authority.certificate.clone());
        let secure = authority.map(Authority::config).transpose()?;
        let listeners = listen_tcp(port, false)?;
        listeners.iter().for_each(|listener| socket::prepare(listener, true)); // connections inherit these settings
        let (stop, stopped) = UnixStream::pair()?;
        let names = names.clone();
        let thread = thread::Builder::new().name("names".into()).spawn(move || names.receive(&listeners, &stopped, secure))?;
        Ok(Listener { stop, thread: Some(thread), certificate })
    }
}

impl Drop for Listener {
    /// Waits until the port is free: a container may need it right away.
    fn drop(&mut self) {
        let _ = self.stop.shutdown(Shutdown::Both);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The name from the first request. The request itself stays in the socket, the virtual machine will read it.
fn first_host(client: &TcpStream) -> Result<Option<String>> {
    Ok(peek(client, |head| {
        let mut talk = Talk::default();
        talk.read(head);
        (talk.host.is_some() || talk.free()).then_some(talk.host)
    })?)
}

fn misdirected() -> String {
    let text = "geckon answers only to *.localhost names.\n";
    response("421 Misdirected Request", text)
}

/// The container refused the connection. The virtual machine calls this, so we must not wait here.
pub fn refused(client: &OwnedFd, port: u16) {
    let text = format!(
        "The program in the container does not answer on port {port}.

If it is still starting, reload the page. It must listen on 0.0.0.0, not on 127.0.0.1.
The label geckon.port sets another port.\n"
    );
    let text = response("502 Bad Gateway", &text);
    // SAFETY: the socket is open while `client` lives, and `text` is only read, not past its end.
    unsafe { libc::write(client.as_raw_fd(), text.as_ptr().cast(), text.len()) };
}

/// The part of the address before .localhost, `_` and `-` are the
/// same in it. Empty: just localhost, None: a name that is not ours.
fn own_name(host: &str) -> Option<String> {
    let host = host.to_ascii_lowercase().replace('_', "-");
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => name,
        _ => &host,
    };
    let name = name.strip_suffix('.').unwrap_or(name);
    match name {
        "localhost" | "127.0.0.1" | "[::1]" => Some(String::new()),
        _ => name.strip_suffix(".localhost").filter(|name| !name.is_empty()).map(Into::into),
    }
}
