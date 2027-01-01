//! Sites of containers: which name leads to which container, and on which port its site is.

use std::{
    collections::{BTreeMap, BTreeSet},
    net::{Ipv4Addr, SocketAddrV4},
};

use serde_json::Value;

use crate::{net::GUEST, projects::container_name};

/// On which port to look for the site if the container has several. The first ones take precedence.
const USUAL: [u16; 5] = [80, 3000, 5173, 8000, 8080];
/// Databases, queues, mail and HTTPS: there is no plain HTTP there.
pub const OTHER: [u16; 15] = [22, 25, 53, 443, 1025, 1433, 3306, 5432, 5672, 6379, 9092, 9300, 11211, 27017, 33060];

/// Whose name it is. If it fits several that have a site, the first one wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Container,
    Service,
    Project,
}

/// Where the name leads.
#[derive(Clone, Debug, PartialEq)]
pub struct Site {
    pub kind: Kind,
    pub container: String,
    /// The address inside Linux or the reason why there is no site.
    pub address: std::result::Result<SocketAddrV4, String>,
}

/// Names of all running containers.
pub fn sites(list: &Value) -> BTreeMap<String, Site> {
    let all: Vec<&Value> = list.as_array().into_iter().flatten().collect();
    let mut claims = Vec::new();
    for container in &all {
        let name = container_name(container);
        let address = place(container, &all);
        let port = address.as_ref().map_or(0, SocketAddrV4::port);
        let site = |kind| Site { kind, container: name.clone(), address: address.clone() };
        let rank = USUAL.iter().position(|&usual| usual == port).unwrap_or(USUAL.len());
        let label = |key: &str| container["Labels"][format!("com.docker.compose.{key}")].as_str();
        claims.push((name.clone(), (0, 0, 0, String::new()), site(Kind::Container)));
        // One-off commands of compose run have the same service name, but they are not the site.
        if let (Some(project), Some(service)) = (label("project"), label("service"))
            && label("oneoff") != Some("True")
        {
            let number = label("container-number").and_then(|number| number.parse().ok()).unwrap_or(0);
            claims.push((format!("{service}.{project}"), (0, 0, number, String::new()), site(Kind::Service)));
            // The main site of a project is the one with the more usual port, then the one opened on the Mac earlier.
            let public = container["Ports"].as_array().into_iter().flatten();
            let public = public.filter(|p| p["PrivatePort"] == port).filter_map(|p| p["PublicPort"].as_u64()).min();
            let order = (rank, public.unwrap_or(u64::MAX), number, service.into());
            claims.push((project.into(), order, site(Kind::Project)));
        }
    }
    claims.sort_by_key(|(_, order, site)| (site.address.is_err(), site.kind, order.clone()));
    let mut sites = BTreeMap::new();
    for (name, _, site) in claims {
        sites.entry(name.to_ascii_lowercase().replace('_', "-")).or_insert(site);
    }
    sites
}

/// Where the site of a container is.
pub fn place(container: &Value, all: &[&Value]) -> std::result::Result<SocketAddrV4, String> {
    let port = web_port(container)?;
    let ip = address(container, all).ok_or_else(|| format!("container {} has no network", container_name(container)))?;
    Ok(SocketAddrV4::new(ip, port))
}

/// The site by its name. Subdomains of a service and of a container lead to the same place.
pub fn find<'a>(sites: &'a BTreeMap<String, Site>, name: &str) -> Option<&'a Site> {
    let parents = name.match_indices('.').filter_map(|(at, _)| sites.get(&name[at + 1..]));
    sites.get(name).or_else(|| parents.into_iter().find(|site| site.kind != Kind::Project))
}

/// Names worth showing: a compose container has a name shorter than its own.
pub fn listed(sites: &BTreeMap<String, Site>) -> impl Iterator<Item = (&str, &Site)> {
    let served: BTreeSet<&str> = sites.values().filter(|site| site.kind == Kind::Service).map(|site| site.container.as_str()).collect();
    let shown = move |site: &Site| site.kind != Kind::Container || !served.contains(site.container.as_str());
    sites.iter().filter(move |(_, site)| site.address.is_ok() && shown(site)).map(|(name, site)| (name.as_str(), site))
}

/// On which port of the container the site is: the label geckon.port, the only suitable port or one of
/// the usual ones. Ports opened on the Mac take precedence over those merely declared in the image.
/// On a server a guess could show the internet a port that was opened only for its owner, a debugger for example.
pub fn web_port(container: &Value) -> std::result::Result<u16, String> {
    let guess = cfg!(target_os = "macos");
    if let Some(label) = container["Labels"]["geckon.port"].as_str() {
        let port = label.trim().parse().ok().filter(|&port| port > 0);
        return port.ok_or_else(|| format!("geckon.port is \"{label}\", not a port"));
    }
    let ports = container["Ports"].as_array().into_iter().flatten().filter(|port| port["Type"] == "tcp");
    let number = |port: &Value| port["PrivatePort"].as_u64().map(|port| port as u16);
    let all: BTreeSet<u16> = ports.clone().filter_map(number).collect();
    let open: BTreeSet<u16> = ports.filter(|port| port["PublicPort"].is_u64()).filter_map(number).collect();
    let web = |ports: &BTreeSet<u16>| -> Vec<u16> { ports.iter().copied().filter(|port| !OTHER.contains(port)).collect() };
    let web = Some(web(&open)).filter(|open| guess && !open.is_empty()).unwrap_or_else(|| web(&all));
    if let [port] = web[..] {
        return Ok(port);
    }
    USUAL.into_iter().find(|port| web.contains(port) && (guess || *port == 80)).ok_or_else(|| {
        let name = container_name(container);
        let text = all.iter().map(u16::to_string).collect::<Vec<_>>().join(", ");
        match (all.is_empty(), web.is_empty()) {
            (true, _) => format!("container {name} declares no ports, set the label geckon.port"),
            (_, true) => format!("container {name} declares only {text}, which is not a web port. If it is, set the label geckon.port"),
            _ => format!("container {name} declares {text}, set the label geckon.port to choose one"),
        }
    })
}

/// The address of the container inside Linux.
fn address(container: &Value, all: &[&Value]) -> Option<Ipv4Addr> {
    let own = |container: &Value| {
        let networks = container["NetworkSettings"]["Networks"].as_object()?;
        networks.values().find_map(|network| network["IPAddress"].as_str()?.parse().ok())
    };
    match container["HostConfig"]["NetworkMode"].as_str().unwrap_or_default().split_once(':') {
        Some(("container", id)) => all.iter().find(|other| other["Id"] == id).and_then(|other| own(other)),
        _ if container["HostConfig"]["NetworkMode"] == "host" => Some(GUEST),
        _ => own(container),
    }
}
