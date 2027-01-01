//! Where to move from: contexts of the docker command and sockets of known programs.

use super::*;

fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// The settings folder of the docker command.
fn settings() -> Option<PathBuf> {
    variable("DOCKER_CONFIG").map(PathBuf::from).or_else(|| Some(std::env::home_dir()?.join(".docker")))
}

pub(super) fn read(path: PathBuf) -> Option<Value> {
    serde_json::from_reader(File::open(path).ok()?).ok()
}

/// Contexts of the docker command: name and address.
fn contexts() -> BTreeMap<String, String> {
    let files = settings().and_then(|folder| fs::read_dir(folder.join("contexts/meta")).ok()).into_iter().flatten().flatten();
    files
        .filter_map(|context| {
            let meta = read(context.path().join("meta.json"))?;
            Some((meta["Name"].as_str()?.into(), meta["Endpoints"]["docker"]["Host"].as_str()?.into()))
        })
        .collect()
}

pub(super) fn socket(address: &str) -> &Path {
    Path::new(address.strip_prefix("unix://").unwrap_or(address))
}

fn is_ours(home: &Home, address: &str) -> bool {
    let path = socket(address);
    let same = |own: PathBuf| own == path || fs::canonicalize(own).is_ok_and(|own| fs::canonicalize(path).is_ok_and(|path| own == path));
    same(home.docker()) || same(home.vm_docker())
}

/// After the first start: where images and volumes can be moved from.
pub fn suggest(home: &Home) {
    let alive = |(_, address): &(String, String)| !is_ours(home, address) && UnixStream::connect(socket(address)).is_ok();
    if let Some((name, _)) = contexts().into_iter().find(alive) {
        say!("To see which images and volumes can be copied from {name}: geckon import {name} --list");
    }
}

/// The name of the source and its socket. Without a name, what the docker command uses, unless it is geckon itself.
pub(super) fn find_source(home: &Home, wanted: Option<&str>) -> Result<(String, PathBuf)> {
    let (contexts, host) = (contexts(), variable("DOCKER_HOST"));
    let address = |name: &str| match contexts.get(name) {
        _ if name.contains('/') => Some(name.to_string()),
        _ if name == "default" => Some(host.clone().unwrap_or("unix:///var/run/docker.sock".into())),
        address => address.cloned(),
    };
    let known = || {
        let suits = |address: &str| address.starts_with("unix://") && !is_ours(home, address);
        let names: Vec<&str> = contexts.iter().filter(|(_, address)| suits(address)).map(|(name, _)| name.as_str()).collect();
        if names.is_empty() { "the path to its socket".to_string() } else { names.join(", ") }
    };
    // The same order as in docker. The last is the context docker worked with before geckon use (src/context.rs).
    let current = || {
        let chosen = || read(settings()?.join("config.json"))?["currentContext"].as_str().map(String::from);
        let before = || Some(fs::read_to_string(home.0.join("docker-context")).ok()?.trim().to_string());
        let names = [host.as_ref().map(|_| "default".into()), variable("DOCKER_CONTEXT"), chosen().or(Some("default".into())), before()];
        names.into_iter().flatten().find(|name| address(name).is_none_or(|address| !is_ours(home, &address)))
    };
    let name = wanted
        .map(String::from)
        .or_else(current)
        .ok_or_else(|| format!("the docker command works with geckon itself. Name the source: {}", known()))?;
    let address = address(&name).ok_or_else(|| format!("no context {name}. There is: {}", known()))?;
    if address.contains("://") && !address.starts_with("unix://") {
        let place = place(&name, &address);
        return Err(format!("{place}: copying works only from this Mac, through a unix socket").into());
    }
    if is_ours(home, &address) {
        return Err(format!("{name} is geckon itself. Name the source: {}", known()).into());
    }
    Ok((name, socket(&address).into()))
}

pub(super) fn place(name: &str, address: &str) -> String {
    if name.contains('/') { name.into() } else { format!("{name} ({address})") }
}
