//! `geckon use`: the docker command in every terminal works with geckon until `geckon use off`. This is an
//! ordinary Docker context. Starting geckon does not touch it: docker may be busy with something else.
//! If there is no docker command, client.rs brings it first.

use std::{
    env, fs,
    path::PathBuf,
    process::{Command, Stdio},
};

use crate::{Result, bundle, client, home::Home, shell};

const NAME: &str = "geckon";
/// For docker these variables take precedence over the context.
const OVERRIDES: [&str; 2] = ["DOCKER_HOST", "DOCKER_CONTEXT"];

/// With `path` Terminal is made to find the commands, see shell.rs.
pub fn on(home: &Home, path: bool) -> Result {
    if path {
        shell::follow();
    }
    if let Err(error) = client::bring(home) {
        if client::find("docker").is_none() {
            return Err(error);
        }
        println!("{error}. docker stays as it was, repeat geckon use later");
    }
    let host = format!("host={}", address(home));
    let before = docker(&["context", "show"])?;
    let action = match destination() {
        None => "create",
        // The context of a previous geckon folder is ours too.
        Some(host) if host.starts_with("unix://") && host.ends_with("/docker.sock") => "update",
        Some(host) => {
            return Err(format!(
                "docker already has another context named geckon, it leads to {host}. Remove it (docker context rm geckon) and repeat"
            )
            .into());
        }
    };
    docker(&["context", action, NAME, "--description", "geckon", "--docker", &host])?;
    if before == NAME {
        println!("docker already works with geckon");
    } else {
        home.create()?;
        fs::write(previous(home), &before)?;
        docker(&["context", "use", NAME])?;
        println!("docker now works with geckon in every window. To switch back to {before}: geckon use off");
    }
    bundle::link()?;
    lay(home);
    let set = OVERRIDES.into_iter().filter(|name| env::var(name).is_ok_and(|value| value != address(home) && value != NAME));
    if path {
        return shell::show(home, &set.collect::<Vec<_>>());
    }
    for name in set {
        println!("But {name} is set in this window, and docker follows it. Remove it: unset {name}");
    }
    if let Some(folder) = client::unseen(home) {
        let folder = folder.display();
        println!(
            "But Terminal does not look into {folder} yet, or looks there last. Run this and open a new window:\n  echo 'export PATH=\"{folder}:$PATH\"' >> ~/.zshrc"
        );
    }
    Ok(())
}

pub fn off(home: &Home) -> Result {
    lift(home);
    let now = docker(&["context", "show"])?;
    if now != NAME {
        println!("docker works with {now}, not with geckon");
        return Ok(());
    }
    // The previous context may have been deleted, but default always exists.
    let before = fs::read_to_string(previous(home)).ok().filter(|name| exists(name)).unwrap_or("default".into());
    docker(&["context", "use", &before])?;
    let _ = fs::remove_file(previous(home));
    println!("docker works with {before} again");
    Ok(())
}

/// Removes the context completely if it is ours.
pub fn remove(home: &Home) -> Result {
    lift(home);
    if destination().is_some_and(|host| host == address(home)) {
        if docker(&["context", "show"])? == NAME {
            off(home)?;
        }
        docker(&["context", "rm", NAME])?;
    }
    Ok(())
}

/// Does the docker command work with geckon? Whether there is a docker at all is another question.
pub fn used() -> bool {
    client::settings()["currentContext"] == NAME
}

/// A hint after the start if the docker command does not work with geckon yet.
pub fn hint(home: &Home) {
    let (address, settings, absent) = (address(home), client::settings(), client::find("docker").is_none());
    let ours = match (env::var("DOCKER_HOST"), env::var("DOCKER_CONTEXT")) {
        (Ok(host), _) => host == address,
        (_, Ok(context)) => context == NAME,
        _ => settings["currentContext"] == NAME,
    };
    if let Some(trouble) = client::trouble(home).filter(|_| absent || ours) {
        println!("{trouble}: geckon use");
    }
    if absent {
        return;
    }
    // Left over from a deleted Docker Desktop or OrbStack. With this setting docker cannot download any image.
    if let Some(store) = settings["credsStore"].as_str().filter(|store| client::find(&format!("docker-credential-{store}")).is_none()) {
        let advice = if store == "osxkeychain" { "geckon use brings it" } else { "Delete the credsStore line there" };
        println!(
            "docker will not download images: ~/.docker/config.json refers to docker-credential-{store}, and it is not on this Mac. {advice}"
        );
    }
    if !ours {
        println!("To point the docker command to geckon in every window: geckon use\nOnly in this one: export DOCKER_HOST={address}");
    }
}

fn address(home: &Home) -> String {
    format!("unix://{}", home.docker().display())
}

/// Here we remember what docker worked with before geckon.
fn previous(home: &Home) -> PathBuf {
    home.0.join("docker-context")
}

/// Where the geckon context leads, if there is one.
fn destination() -> Option<String> {
    docker(&["context", "inspect", NAME, "--format", "{{.Endpoints.docker.Host}}"]).ok()
}

/// Docker Desktop keeps its socket here. Programs that know nothing about contexts, such as Testcontainers for Node, look for it.
fn usual() -> Option<PathBuf> {
    Some(env::home_dir()?.join(".docker/run/docker.sock"))
}

/// Puts a link to our socket there, unless the place is taken. This is an extra: if it fails, geckon use is still of use.
fn lay(home: &Home) {
    let free = |link: &PathBuf| fs::symlink_metadata(link).map_or(true, |there| there.is_symlink() && !link.exists());
    if let Some(link) = usual().filter(free) {
        let _ = client::put(&home.docker(), &link);
    }
}

fn lift(home: &Home) {
    if let Some(link) = usual().filter(|link| fs::read_link(link).is_ok_and(|socket| socket == home.docker())) {
        let _ = fs::remove_file(&link).and_then(|()| link.ancestors().skip(1).take(2).try_for_each(fs::remove_dir)); // if empty
    }
}

fn exists(context: &str) -> bool {
    !context.is_empty() && docker(&["context", "inspect", context]).is_ok()
}

fn docker(arguments: &[&str]) -> Result<String> {
    let program = client::find("docker").ok_or("there is no docker command on this Mac")?;
    let mut command = Command::new(program);
    OVERRIDES.iter().for_each(|name| _ = command.env_remove(name));
    let output = command.args(arguments).stdin(Stdio::null()).output()?;
    if !output.status.success() {
        return Err(format!("docker {}: {}", arguments.join(" "), String::from_utf8_lossy(&output.stderr).trim()).into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}
