//! The docker command itself, with Compose, buildx and the helper that keeps passwords in the keychain. They are Docker's own
//! programs. `geckon use` brings those that this Mac does not have, or has only as a part of another app, such as OrbStack.app:
//! they would be gone together with it. What came from Homebrew or was put there by hand stays as it is.
//!
//! The programs lie in ~/.geckon/bin. Links lead to them from where the terminal and docker look: from the folder of the geckon
//! command and from ~/.docker/cli-plugins.

use std::{
    env,
    fs::{self, Permissions},
    io::{IsTerminal, stderr},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{self, Command},
};

use ring::digest::{SHA256, digest};
use serde_json::Value;

use crate::{Result, bundle, home::Home};

/// What there is to download. The tests have a list of their own, in GECKON_CLIENT.
const LIST: &str = include_str!("client.txt");
/// Where docker looks for plugins besides the folders of the user, see cli-plugins/manager in its source.
const PLUGINS: [&str; 4] = ["/usr/local/lib", "/usr/local/libexec", "/usr/lib", "/usr/libexec"];

/// A program and where it has to be visible.
struct Place {
    name: &'static str,
    /// Docker looks for plugins in folders of their own, for everything else there is PATH.
    plugin: bool,
    /// Brought only together with this one of ours: whoever has another docker did without it so far.
    with: Option<&'static str>,
}

const PLACES: [Place; 5] = [
    Place { name: "docker", plugin: false, with: None },
    Place { name: "docker-compose", plugin: true, with: None },
    Place { name: "docker-buildx", plugin: true, with: None },
    Place { name: "docker-compose", plugin: false, with: Some("docker-compose") },
    Place { name: "docker-credential-osxkeychain", plugin: false, with: Some("docker") },
];

/// A line of the list.
struct Program<'a> {
    name: &'a str,
    version: &'a str,
    megabytes: u32,
    sum: &'a str,
    address: &'a str,
}

/// A link to make, the file it leads to, and what is wrong without it.
struct Link {
    place: &'static Place,
    file: PathBuf,
    why: String,
}

impl Place {
    fn all(&self) -> Vec<PathBuf> {
        all(self.name, self.plugin)
    }

    /// Where our link goes. ~/.docker/cli-plugins may itself be a link into another app, and what is there is not ours to change.
    fn link(&self) -> Result<PathBuf> {
        let folder = if self.plugin { own_plugins() } else { beside() }.ok_or("no home folder")?;
        match app(&folder) {
            Some(app) => Err(format!("{} leads into {app}. Remove this link", folder.display()).into()),
            None => Ok(folder.join(self.name)),
        }
    }

    /// The link that was there before ours, kept for uninstall.
    fn before(&self, home: &Home) -> PathBuf {
        home.bin().join(format!("{}.{}.before", self.name, if self.plugin { "plugin" } else { "command" }))
    }

    /// Homebrew puts plugins where docker does not look for them. There is nothing to download then.
    fn homebrew(&self) -> Option<PathBuf> {
        let docker = fs::canonicalize(find("docker").filter(|_| self.plugin)?).ok()?;
        let cellar = docker.ancestors().find(|folder| folder.ends_with("Cellar"))?;
        Some(cellar.with_file_name("lib/docker/cli-plugins").join(self.name)).filter(|plugin| plugin.exists())
    }

    fn missing(&self) -> String {
        let (name, short) = (self.name, self.name.trim_start_matches("docker-"));
        match self.plugin {
            true => format!("docker does not know the {short} command yet. geckon brings it"),
            false => format!("There is no {name} command on this Mac yet. geckon brings it"),
        }
    }
}

impl Program<'_> {
    /// With the version in the name a new program does not get in the way of the old one, which may be running.
    fn file(&self) -> String {
        format!("{}-{}", self.name, self.version)
    }
}

/// The program that the terminal would run, or the one next to geckon.
pub fn find(name: &str) -> Option<PathBuf> {
    all(name, false).into_iter().next()
}

/// All programs of this name that are there, in the order in which they are looked for. A command may also lie next to geckon:
/// maybe PATH does not have that folder yet.
fn all(name: &str, plugin: bool) -> Vec<PathBuf> {
    let folders: Vec<PathBuf> = if plugin {
        let extra = settings()["cliPluginsExtraDirs"].as_array().cloned().unwrap_or_default();
        let extra = extra.iter().filter_map(Value::as_str).map(PathBuf::from);
        extra.chain(own_plugins()).chain(PLUGINS.map(|folder| Path::new(folder).join("docker/cli-plugins"))).collect()
    } else {
        path().into_iter().chain(beside()).collect()
    };
    folders.into_iter().map(|folder| folder.join(name)).filter(|program| program.exists()).collect()
}

fn path() -> Vec<PathBuf> {
    env::var_os("PATH").iter().flat_map(env::split_paths).collect()
}

/// The folder of the geckon command. For the one inside geckon.app it is where its link goes.
pub fn beside() -> Option<PathBuf> {
    match bundle::app() {
        Some(_) => Some(env::home_dir()?.join(".local/bin")),
        None => fs::canonicalize(env::current_exe().ok()?.parent()?).ok(),
    }
}

fn own_plugins() -> Option<PathBuf> {
    Some(config()?.join("cli-plugins"))
}

fn config() -> Option<PathBuf> {
    env::var_os("DOCKER_CONFIG").map(PathBuf::from).or_else(|| Some(env::home_dir()?.join(".docker")))
}

/// Settings of the docker command. We read them ourselves: running it just for a hint takes too long.
pub fn settings() -> Value {
    let read = || serde_json::from_slice(&fs::read(config()?.join("config.json")).ok()?).ok();
    read().unwrap_or_default()
}

/// The app that this program or folder is a part of.
fn app(path: &Path) -> Option<String> {
    let real = fs::canonicalize(path).ok()?;
    real.iter().map(|part| part.to_string_lossy()).find(|part| part.ends_with(".app")).map(String::from)
}

/// The file of ours that this link leads to.
fn ours(link: &Path, home: &Home) -> Option<PathBuf> {
    fs::read_link(link).ok().filter(|file| file.parent() == Some(&home.bin()))
}

fn list() -> Result<String> {
    Ok(match env::var_os("GECKON_CLIENT") {
        Some(file) => fs::read_to_string(file)?,
        None => LIST.to_string(),
    })
}

fn parse(list: &str) -> Vec<Program<'_>> {
    let lines = list.lines().filter(|line| !line.starts_with('#')).map(|line| line.split_whitespace().collect::<Vec<_>>());
    let programs = lines.filter_map(|line| match line[..] {
        [name, version, megabytes, sum, address] => Some(Program { name, version, megabytes: megabytes.parse().ok()?, sum, address }),
        _ => None,
    });
    programs.collect()
}

/// The links that `geckon use` has to make.
fn missing(home: &Home, programs: &[Program]) -> Vec<Link> {
    let (mut links, mut brought) = (Vec::new(), Vec::new());
    let store = format!("docker-credential-{}", settings()["credsStore"].as_str().unwrap_or_default());
    for place in &PLACES {
        let name = place.name;
        let Some(program) = programs.iter().find(|program| program.name == name) else { continue };
        let file = home.bin().join(program.file());
        let there = place.all();
        // One that stays without any app is enough, even if the terminal finds another one first.
        let stays = there.iter().find(|program| app(program).is_none());
        let old = stays.and_then(|link| ours(link, home));
        let why = match (stays, there.first().and_then(|program| app(program))) {
            (Some(_), _) if old.as_ref().is_some_and(|old| *old != file) => Some(format!("There is a newer {name}. geckon brings it")),
            (Some(_), _) => None,
            (None, Some(app)) => Some(format!("{name} is a part of {app} here and would be gone together with it. geckon brings its own")),
            (None, None) => (place.with.is_none_or(|main| brought.contains(&main)) || name == store).then(|| place.missing()),
        };
        let homebrew = place.homebrew().filter(|_| why.is_some());
        if old.is_some() || why.is_some() && homebrew.is_none() {
            brought.push(name);
        }
        links.extend(why.map(|why| Link { place, file: homebrew.unwrap_or(file), why }));
    }
    links
}

/// What is wrong with the docker command of this Mac, if anything is. `geckon use` puts it right.
pub fn trouble(home: &Home) -> Option<String> {
    Some(missing(home, &parse(&list().ok()?)).into_iter().next()?.why)
}

/// Brings what is missing. The links change only when all programs are here.
pub fn bring(home: &Home) -> Result {
    let list = list()?;
    let (programs, bin) = (parse(&list), home.bin());
    let links = missing(home, &programs);
    let Some(first) = links.first() else { return Ok(()) };
    println!("{}", first.why);
    let places = links.iter().map(|link| link.place.link()).collect::<Result<Vec<PathBuf>>>()?;
    let absent = |program: &&Program| {
        let file = bin.join(program.file());
        links.iter().any(|link| link.file == file) && !file.exists()
    };
    let absent: Vec<&Program> = programs.iter().filter(absent).collect();
    if !absent.is_empty() {
        let names: Vec<String> = absent.iter().map(|program| format!("{} {}", program.name, program.version)).collect();
        let megabytes: u32 = absent.iter().map(|program| program.megabytes).sum();
        println!("Downloading {megabytes} MB from Docker: {}", names.join(", "));
    }
    home.create()?;
    fs::create_dir_all(&bin)?;
    for program in absent {
        download(program, &bin)?;
    }
    for (Link { place, file, .. }, link) in links.iter().zip(places) {
        if let Some(before) = fs::read_link(&link).ok().filter(|_| ours(&link, home).is_none()) {
            put(&link.with_file_name(before), &place.before(home))?; // with the full path, it may have been a relative one
        }
        put(file, &link)?;
    }
    // The programs of an older geckon. One that is running goes on: macOS keeps its file until then.
    let current: Vec<String> = programs.iter().map(Program::file).collect();
    let old = files(home).filter(|name| !name.ends_with(".before") && !current.contains(name));
    Ok(old.map(|name| bin.join(name)).try_for_each(fs::remove_file)?)
}

/// Puts everything back as it was before geckon, for uninstall.
pub fn remove(home: &Home) -> Result {
    for place in &PLACES {
        for link in place.all().into_iter().chain(place.link().ok()).filter(|link| ours(link, home).is_some()) {
            match fs::read_link(place.before(home)).ok().filter(|before| before.exists()) {
                Some(before) => put(&before, &link)?,
                None => fs::remove_file(&link)?,
            }
        }
    }
    files(home).map(|name| home.bin().join(name)).try_for_each(fs::remove_file)?;
    let _ = fs::remove_dir(home.bin()); // it stays if there is anything else in it
    Ok(())
}

/// The folder in ~/.geckon has only our files. But ~/.geckon may be a link to another disk with a bin of its own, so we take
/// only those that are called like ours: docker-29.10.2, docker.part, docker-compose.plugin.before.
fn files(home: &Home) -> impl Iterator<Item = String> {
    let ours = |name: &String| {
        PLACES.iter().filter_map(|place| name.strip_prefix(place.name)).any(|rest| match rest.strip_prefix('-') {
            Some(version) => version.starts_with(|first: char| first.is_ascii_digit()),
            None => [".part", ".plugin.before", ".command.before"].contains(&rest),
        })
    };
    let files = fs::read_dir(home.bin()).into_iter().flatten().flatten();
    files.filter_map(|file| file.file_name().into_string().ok()).filter(ours)
}

/// The folder of our commands, if a new window would not find one of them there: PATH does not have the folder, or another
/// docker comes first.
pub fn unseen(home: &Home) -> Option<PathBuf> {
    let folder = beside()?;
    let [docker, geckon] = ["docker", "geckon"].map(|name| folder.join(name));
    let seen = |ours: &PathBuf| {
        let first = path().into_iter().filter_map(|folder| Some(folder.join(ours.file_name()?))).find(|program| program.exists());
        first.is_some_and(|first| fs::canonicalize(first).ok() == fs::canonicalize(ours).ok())
    };
    let unseen = ours(&docker, home).is_some() && !seen(&docker) || bundle::ours(&geckon) && !seen(&geckon);
    unseen.then_some(folder)
}

/// A link appears with one rename, so the command is not gone even for a moment.
pub fn put(file: &Path, link: &Path) -> Result {
    let folder = link.parent().ok_or("no folder")?;
    let fresh = folder.join(format!(".geckon-{}", process::id()));
    let put = fs::create_dir_all(folder).and_then(|()| symlink(file, &fresh)).and_then(|()| fs::rename(&fresh, link));
    Ok(put.map_err(|error| format!("cannot write to {}: {error}", folder.display()))?)
}

fn download(program: &Program, bin: &Path) -> Result {
    let Program { name, sum, address, .. } = *program;
    let part = bin.join(format!("{name}.part"));
    // Only over the protocol of the address itself, even after redirects.
    let protocol = format!("={}", address.split(':').next().unwrap_or_default());
    let look = if stderr().is_terminal() { "--progress-bar" } else { "-sS" };
    let mut curl = Command::new("/usr/bin/curl");
    curl.args(["-fL", look, "--proto", &protocol, "--connect-timeout", "15", "--retry", "3", "-o"]).arg(&part).arg(address);
    if !curl.status()?.success() {
        return Err(format!("could not download {address}").into());
    }
    let mut data = fs::read(&part)?;
    if digest(&SHA256, &data).as_ref().iter().map(|byte| format!("{byte:02x}")).collect::<String>() != sum {
        fs::remove_file(&part)?;
        return Err(format!("{address} is not the file that geckon expects, its SHA-256 is different").into());
    }
    if address.ends_with(".tgz") {
        let tar = Command::new("/usr/bin/tar").arg("-xzOf").arg(&part).arg(format!("{name}/{name}")).output()?;
        if !tar.status.success() {
            return Err(format!("cannot unpack {address}: {}", String::from_utf8_lossy(&tar.stderr).trim()).into());
        }
        data = tar.stdout;
        fs::write(&part, data)?;
    }
    fs::set_permissions(&part, Permissions::from_mode(0o755))?;
    Ok(fs::rename(&part, bin.join(program.file()))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_complete() {
        let programs = parse(LIST);
        for place in &PLACES {
            let program = programs.iter().find(|program| program.name == place.name).unwrap();
            assert!(program.address.starts_with("https://") && program.address.contains(program.version), "{}", program.address);
            assert!(program.sum.len() == 64 && program.sum.bytes().all(|byte| byte.is_ascii_hexdigit()), "{}", program.sum);
        }
    }
}
