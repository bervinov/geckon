//! Container ports on localhost of the Mac, and with lan=on in the local network too.
//!
//! The background process opens the ports and hands them to the process of the VM (see src/net.rs).
//! Connections go past it, only the numbers of the ports in use come back.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    io::Read,
    net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, Sender, channel},
    },
    thread::sleep,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::{
    Result,
    helper::control,
    home::Home,
    listen::{listen_tcp, taken},
    names::Names,
    net::{self, Network},
    projects::{Projects, container_name},
    running::Running,
    sites::OTHER,
    threads::{lock, spawn},
};

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Port {
    number: u16,
    protocol: String,
}

impl Port {
    fn udp(&self) -> bool {
        self.protocol == "udp"
    }
}

/// Who has opened the port.
struct Owner {
    name: String,
    /// The port inside the container.
    inner: u16,
    /// Visible to the whole local network, not only to this Mac.
    public: bool,
    /// In Linux it is open only on 127.0.0.1.
    local: bool,
}

/// After how long to try again a port that another program on the Mac holds.
const RETRY: Duration = Duration::from_secs(5);
/// How long after the last event we check the full list. Docker reports docker network connect before it records it
/// itself, and docker run --link gives a second name to a container that no event is about.
const CHECK: Duration = Duration::from_secs(1);
/// Ports that could not be opened: why and when.
type Busy = BTreeMap<Port, (String, Instant)>;

/// Where the address of the Mac goes in the report: it changes with the Wi-Fi network, the report with containers.
const HERE: &str = "\u{1}";

/// The report for `geckon status`. Without a network there are no addresses for it.
pub fn status(report: &str, address: impl Fn() -> Option<IpAddr>) -> String {
    let address = report.contains(HERE).then(address).flatten().map(|address| address.to_string());
    let lines = report.split_inclusive('\n').filter(|line| address.is_some() || !line.contains(HERE));
    lines.collect::<String>().replace(HERE, address.as_deref().unwrap_or_default())
}

/// Keeps the Mac ports and the members of the projects in line with the running containers.
pub fn watch(home: &Home, network: UnixStream, projects: &Arc<Projects>, report: &Mutex<String>) {
    let (closed, answers) = channel();
    let (flying, landed) = channel();
    if let Ok(messages) = network.try_clone() {
        let projects = projects.clone();
        spawn(move || listen(messages, &closed, &landed, &projects));
    }
    let network = Arc::new(Mutex::new((network, answers)));
    let link = network.clone();
    let _ = projects.herald.set(Box::new(move |asleep, _, ports| {
        let (network, command) = (lock(&link), if asleep { net::HOLD_TCP } else { net::LET_TCP });
        ports.iter().for_each(|&port| _ = net::send(&network.0, command, port, None));
    }));
    let names = Arc::new(Names::new(home, network.clone(), flying, projects.clone()));
    let lan = home.setting("lan").as_deref() == Some("on");
    let mut open = BTreeMap::new();
    loop {
        // An error here means that dockerd is not ready yet or is already shutting down.
        let _ = follow(home, &network, projects, &names, lan, report, &mut open);
        sleep(Duration::from_millis(50));
    }
}

/// The VM reports the ports in use and answers that a port is closed or a connection has been received.
fn listen(mut messages: UnixStream, closed: &Sender<()>, landed: &Receiver<TcpStream>, projects: &Arc<Projects>) {
    let mut message = [0; 4];
    while messages.read_exact(&mut message).is_ok() {
        let [kind, _, high, low] = message;
        if kind == net::CLOSE_TCP || kind == net::CLOSE_UDP {
            let _ = closed.send(());
        } else if kind == net::JOIN {
            drop(landed.recv()); // now it can be closed here too
        } else if kind == net::VISITED {
            let mut address = [0; 4];
            let _ = messages.read_exact(&mut address);
            let projects = projects.clone();
            spawn(move || projects.touch_address(address.into()));
        } else {
            let projects = projects.clone();
            spawn(move || projects.touch_port(u16::from_be_bytes([high, low]))); // waking a project may take a while
        }
    }
}

fn follow(
    home: &Home,
    network: &Network,
    projects: &Arc<Projects>,
    names: &Arc<Names>,
    lan: bool,
    report: &Mutex<String>,
    open: &mut BTreeMap<Port, Forward>,
) -> Result {
    let mut running = Running::new(home.vm_docker(), false)?;
    *lock(&projects.events) = running.handle();
    let (mut busy, mut started, mut checked) = (Busy::new(), Instant::now(), true);
    loop {
        projects.update(&running.list);
        let mut wanted = published(&running.list, lan);
        let host = host_ports(home, &running.list)?;
        let has_host = host.is_some();
        for (port, name) in host.into_iter().flatten() {
            let inner = port.number;
            wanted.entry(port).or_insert(Owner { name, inner, public: false, local: false });
        }
        loop {
            let (text, links, conflicts) = sync(network, &wanted, open, &mut busy, names, &running.list)?;
            *lock(report) = text;
            *lock(&projects.links) = links;
            // A container with the host network opens ports without Docker events, ports are freed without them too.
            // Usually a port is opened soon after the start, later we check rarely.
            let wait = match has_host {
                true if started.elapsed() < Duration::from_secs(10) => Some(Duration::from_millis(200)),
                true => Some(Duration::from_secs(2)),
                false if !checked => Some(CHECK),
                false => conflicts.then_some(RETRY),
            };
            if running.wait(wait)? {
                busy.clear();
                (started, checked) = (Instant::now(), false);
            } else if !checked && started.elapsed() >= CHECK {
                running.renew()?;
                checked = true;
            } else if !has_host {
                continue; // port 80 may be taken all the time, so we do not bother Linux just for another try
            }
            break;
        }
    }
}

/// Ports published with -p. With `lan` the network sees those of them that are published on all addresses.
fn published(list: &Value, lan: bool) -> BTreeMap<Port, Owner> {
    let mut wanted: BTreeMap<Port, Owner> = BTreeMap::new();
    for container in list.as_array().into_iter().flatten() {
        for port in container["Ports"].as_array().into_iter().flatten() {
            if let Some(number) = port["PublicPort"].as_u64() {
                let inner = port["PrivatePort"].as_u64().unwrap_or(number) as u16;
                let ip = port["IP"].as_str();
                let everywhere = matches!(ip, Some("0.0.0.0" | "::"));
                let protocol = port["Type"].as_str().unwrap_or("tcp").to_string();
                let port = Port { number: number as u16, protocol };
                // A port may have several addresses. If even one of them is local, the whole port stays local.
                let public = lan && everywhere && wanted.get(&port).is_none_or(|before| before.public);
                let local = ip == Some("127.0.0.1") && wanted.get(&port).is_none_or(|before| before.local);
                wanted.insert(port, Owner { name: container_name(container), inner, public, local });
            }
        }
    }
    wanted
}

/// The address of the port for a phone in the same network.
fn link(port: &Port, inner: u16) -> String {
    let address = format!("{HERE}:{}", port.number);
    match inner {
        _ if port.udp() => address + "/udp",
        443 | 8443 => format!("https://{address}"),
        _ if OTHER.contains(&inner) => address,
        _ => format!("http://{address}"),
    }
}

/// Ports of containers with the host network. None if there are no such containers.
fn host_ports(home: &Home, list: &Value) -> Result<Option<Vec<(Port, String)>>> {
    let mut names = list.as_array().into_iter().flatten().filter(|c| c["HostConfig"]["NetworkMode"] == "host").map(container_name);
    let Some(first) = names.next() else { return Ok(None) };
    // Linux cannot tell at once which of several containers opened the port.
    let name = if names.next().is_none() { first } else { "host network".to_string() };
    let listening = control(home, "listening")?;
    let ports = listening.lines().filter_map(|line| u16::from_str_radix(line, 16).ok());
    Ok(Some(ports.map(|number| (Port { number, protocol: "tcp".into() }, name.clone())).collect()))
}

/// A port for `geckon status --json`.
fn port_json(port: &Port, owner: &Owner, trouble: Option<&String>) -> Value {
    let url = Some(link(port, owner.inner).replace(HERE, "localhost")).filter(|link| link.starts_with("http"));
    json!({ "container": owner.name, "port": port.number, "inner": owner.inner, "type": port.protocol, "url": url, "trouble": trouble })
}

/// Opens and closes ports of the Mac. Returns a list of them for status, the same for --json, true if a port is taken.
fn sync(
    network: &Network,
    wanted: &BTreeMap<Port, Owner>,
    open: &mut BTreeMap<Port, Forward>,
    busy: &mut Busy,
    names: &Arc<Names>,
    list: &Value,
) -> Result<(String, Value, bool)> {
    open.retain(|port, forward| wanted.get(port).is_some_and(|owner| (owner.public, owner.local) == (forward.public, forward.local)));
    busy.retain(|port, (_, tried)| wanted.contains_key(port) && tried.elapsed() < RETRY);
    // A container needs the port for names more, if it opens it.
    let owner = |number| wanted.get(&Port { number, protocol: "tcp".into() }).map(|owner| &owner.name);
    let (sites, occupied) = names.update(list, owner);
    let (mut report, mut near, mut ports) = (String::new(), String::new(), Vec::new());
    for (port, owner @ Owner { name, inner, public, local }) in wanted {
        if !open.contains_key(port) && !busy.contains_key(port) {
            match Forward::open(network, port, *public, *local) {
                Ok(forward) => _ = open.insert(port.clone(), forward),
                Err(error) => _ = busy.insert(port.clone(), (error.to_string(), Instant::now())),
            }
        }
        let trouble = busy.get(port).map(|(error, _)| error);
        ports.push(port_json(port, owner, trouble));
        let note = trouble.map(|error| format!(" - not open: {error}")).unwrap_or_default();
        writeln!(report, "port    {}/{} {name}{note}", port.number, port.protocol)?;
        if *public && note.is_empty() {
            writeln!(near, "lan     {} {name}", link(port, *inner))?;
        }
    }
    let trouble: Vec<_> = sites.lines().filter_map(|line| line.strip_prefix("sites   ")).collect();
    let links = json!({ "ports": ports, "sites": names.json(), "trouble": (!trouble.is_empty()).then(|| trouble.join("\n")) });
    Ok((report + &near + &sites, links, occupied || !busy.is_empty()))
}

/// An open port. It is closed when dropped.
struct Forward {
    network: Network,
    port: Port,
    public: bool,
    local: bool,
    /// The command that hands the socket to the virtual machine, and the socket itself.
    sockets: Vec<(u8, OwnedFd)>,
}

impl Forward {
    fn open(network: &Network, port: &Port, public: bool, local: bool) -> Result<Self> {
        let number = port.number;
        let sockets = if port.udp() {
            let address = if public { Ipv4Addr::UNSPECIFIED } else { Ipv4Addr::LOCALHOST };
            vec![(net::OPEN_UDP, UdpSocket::bind((address, number)).map_err(taken)?.into())]
        } else {
            let command = |socket: &TcpListener| match socket.local_addr() {
                Ok(address) if public && address.ip().is_unspecified() => net::OPEN_LAN,
                _ => net::OPEN_TCP,
            };
            listen_tcp(number, public)?.into_iter().map(|socket| (command(&socket), socket.into())).collect()
        };
        let forward = Forward { network: network.clone(), port: port.clone(), public, local, sockets };
        let connection = lock(network);
        for (command, socket) in &forward.sockets {
            let command = if local { command | net::LOCAL } else { *command };
            net::send(&connection.0, command, number, Some(socket.as_raw_fd()))?;
        }
        drop(connection);
        Ok(forward)
    }
}

impl Drop for Forward {
    /// Waits until the virtual machine closes the socket too: the port may be needed again right away.
    fn drop(&mut self) {
        let command = if self.port.udp() { net::CLOSE_UDP } else { net::CLOSE_TCP };
        let connection = lock(&self.network);
        if net::send(&connection.0, command, self.port.number, None).is_ok() {
            let _ = connection.1.recv_timeout(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_sees_the_port() {
        let port =
            |ip: &str, inner: u16, number: u16, kind: &str| json!({"IP": ip, "PrivatePort": inner, "PublicPort": number, "Type": kind});
        let container = |name: &str, ports: Vec<Value>| json!({"Names": [format!("/{name}")], "Ports": ports});
        let list = json!([
            container("web", vec![port("0.0.0.0", 80, 3000, "tcp"), port("::", 80, 3000, "tcp"), json!({"PrivatePort": 9, "Type": "tcp"})]),
            container("db", vec![port("127.0.0.1", 5432, 5432, "tcp"), port("0.0.0.0", 53, 5432, "udp")]),
            container("six", vec![port("::1", 80, 3001, "tcp")]),
            container("both", vec![port("0.0.0.0", 80, 3002, "tcp"), port("127.0.0.1", 81, 3002, "tcp")]),
            container("both2", vec![port("127.0.0.1", 81, 3003, "tcp"), port("::", 80, 3003, "tcp")]),
            container("one", vec![port("192.168.127.2", 80, 3004, "tcp"), port("", 80, 3005, "tcp")]),
            container("old", vec![json!({"PrivatePort": 80, "PublicPort": 3006, "Type": "tcp"})]),
        ]);
        let seen = |lan| -> Vec<String> {
            let ports = published(&list, lan);
            assert_eq!(ports.len(), 9);
            let public = ports.iter().filter(|(_, owner)| owner.public);
            public.map(|(port, owner)| format!("{}/{} {}", port.number, port.protocol, owner.name)).collect()
        };
        assert_eq!(seen(true), ["3000/tcp web", "5432/udp db"], "a port with an address of its own stays on the Mac");
        assert_eq!(seen(false), [""; 0]);
        let ports = published(&list, true);
        let local: Vec<_> =
            ports.iter().filter(|(_, owner)| owner.local).map(|(port, _)| format!("{}/{}", port.number, port.protocol)).collect();
        assert_eq!(local, ["5432/tcp"], "the others have more addresses in Linux");
    }

    #[test]
    fn links() {
        let link =
            |number: u16, protocol: &str, inner| link(&Port { number, protocol: protocol.into() }, inner).replace(HERE, "192.168.1.23");
        assert_eq!(link(3000, "tcp", 80), "http://192.168.1.23:3000");
        assert_eq!(link(8443, "tcp", 443), "https://192.168.1.23:8443");
        assert_eq!(link(5433, "tcp", 5432), "192.168.1.23:5433");
        assert_eq!(link(5353, "udp", 80), "192.168.1.23:5353/udp");
        let port_json = |number, inner, trouble: Option<&String>| {
            let owner = Owner { name: "web".into(), inner, public: false, local: false };
            port_json(&Port { number, protocol: "tcp".into() }, &owner, trouble)
        };
        let known = json!({"container": "web", "port": 8080, "inner": 80, "type": "tcp", "url": "http://localhost:8080", "trouble": null});
        assert_eq!(port_json(8080, 80, None), known);
        let taken = port_json(5432, 5432, Some(&"taken".to_string()));
        assert_eq!((&taken["url"], &taken["trouble"]), (&Value::Null, &json!("taken")), "there is no site behind a database");
        let report = format!("port    1/tcp a\nlan     {HERE}:1 a\n");
        assert_eq!(status(&report, || Some(Ipv4Addr::new(10, 0, 0, 5).into())), "port    1/tcp a\nlan     10.0.0.5:1 a\n");
        assert_eq!(status(&report, || None), "port    1/tcp a\n", "without a network there is no address either");
    }
}
