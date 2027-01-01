//! Where geckon keeps its things on a server.

use std::{
    fs::{self, File, OpenOptions, Permissions},
    io,
    os::unix::fs::{MetadataExt, PermissionsExt, chown},
    path::PathBuf,
};

use crate::{Result, settings};

const HOME: &str = "/var/lib/geckon";

/// The folder with the settings: /var/lib/geckon or $GECKON_HOME.
#[derive(Clone)]
pub struct Home(pub PathBuf);

impl Home {
    pub fn open() -> Result<Self> {
        Ok(Home(match std::env::var_os("GECKON_HOME") {
            Some(path) => std::path::absolute(path)?,
            None => HOME.into(),
        }))
    }

    pub fn create(&self) -> Result {
        let run = self.docker().parent().map_or(Ok(()), fs::create_dir_all);
        let ours = fs::create_dir_all(&self.0).and_then(|()| fs::set_permissions(&self.0, Permissions::from_mode(0o700)));
        let folder = self.0.display();
        Ok(run.and(ours).map_err(|error| format!("cannot use the folder {folder}: {error}"))?)
    }

    pub fn setting(&self, name: &str) -> Option<String> {
        settings::read(&self.0, name)
    }

    /// After how many seconds without requests to fall asleep. 0: only by hand.
    pub fn sleep_after(&self) -> u64 {
        self.setting("sleep_after").and_then(|v| v.parse().ok()).unwrap_or(900)
    }

    /// The Docker of this server. The name is from the Mac: there it is the way into the virtual machine.
    pub fn vm_docker(&self) -> PathBuf {
        let given = std::env::var("DOCKER_HOST").ok().and_then(|host| Some(host.strip_prefix("unix://")?.into()));
        given.filter(|given| *given != self.docker()).unwrap_or_else(|| "/var/run/docker.sock".into())
    }

    /// The socket for docker commands that know about sleep, and for geckon status, sleep and wake.
    pub fn docker(&self) -> PathBuf {
        if self.0.as_os_str() == HOME { "/run/geckon/docker.sock".into() } else { self.0.join("docker.sock") }
    }

    /// Whoever may use Docker may use our socket too, and nobody else.
    pub fn admit(&self) -> io::Result<()> {
        let (docker, ours) = (fs::metadata(self.vm_docker())?, self.docker());
        chown(&ours, Some(docker.uid()), Some(docker.gid()))?;
        fs::set_permissions(ours, docker.permissions())
    }

    /// The working geckon holds this file. Unlike a file with a pid, it never goes stale.
    pub fn lock(&self) -> io::Result<File> {
        OpenOptions::new().create(true).append(true).open(self.0.join("geckon.lock"))
    }
}
