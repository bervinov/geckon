//! Stopping a container: its memory comes back from swap, or it would not save its data in time.

use std::io::BufReader;

use super::*;
use crate::http::Socket;

/// How many milliseconds Docker gives a container to stop, unless told otherwise.
pub(super) const LIFE: u64 = 10_000;

/// A container being stopped. While it is alive, its project does not fall asleep: paused, it would not save its data.
pub struct Leaving {
    pub(super) projects: Arc<Projects>,
    pub(super) id: String,
    /// On the Mac the helper watches the stop while this connection is open.
    pub(super) _watch: Option<BufReader<Socket>>,
}

impl Leaving {
    /// Brings the memory of a container back from swap, otherwise it may not save its data in the time Docker gives it.
    pub fn fill(&self) {
        let command = format!("fill {}", self.id);
        // Usually there is nothing in swap, and the helper answers at once. No answer within a minute: the script does the
        // rest, however long it takes. "No" means the same: a helper that does not know the command answers this way.
        if !self.projects.helper.ask(&format!("{command}\n"), Duration::from_secs(60)).unwrap_or(false) {
            let _ = control(&self.projects.home, &command);
        }
    }
}

impl Drop for Leaving {
    fn drop(&mut self) {
        let mut leaving = lock(&self.projects.leaving);
        if let Some(at) = leaving.iter().position(|id| *id == self.id) {
            leaving.swap_remove(at);
        }
    }
}

impl Projects {
    /// The container is about to be stopped.
    pub fn leave(self: &Arc<Self>, name: &str) -> Option<Leaving> {
        let id = container(&self.all(), name)?.1.id.clone();
        lock(&self.leaving).push(id.clone());
        Some(Leaving { projects: self.clone(), id, _watch: None })
    }

    /// Something came in through docker: into this exec ("exec/ID") or straight into a container ("containers/NAME").
    pub fn enter(&self, entry: &str) {
        let now = self.now();
        if let Some(id) = entry.strip_prefix("exec/") {
            let mut execs = lock(&self.execs); // we ask Docker whose it is only when that is needed
            execs.retain(|_, at| *at + LIFE > now);
            execs.insert(id.into(), now);
        } else if let Some((project, _)) = container(&self.all(), entry.trim_start_matches("containers/")) {
            project.entered.store(now, SeqCst);
        }
    }
}
