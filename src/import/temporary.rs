//! Temporary containers, volumes and images. We clean them up in any case: at the end, on an error, on Ctrl-C, at the next start.

use super::*;

/// A label for everything temporary: by it the next run removes what is left of an interrupted one.
pub(super) const LABEL: &str = "geckon.import";
/// The temporary image with nothing but copier: the path for the DELETE request.
pub(super) const OWN_IMAGE: &str = "/images/geckon-import:latest?force=1";

/// What is not deleted yet.
static LEFT: Mutex<Vec<Leftover>> = Mutex::new(Vec::new());

pub(super) struct Leftover {
    pub(super) docker: Docker,
    /// The path for the DELETE request.
    pub(super) path: String,
    /// Input and output of the container.
    pub(super) stream: Option<UnixStream>,
}

impl Leftover {
    /// Docker finishes the removal only after it has sent all the output of the container, so we read it to the end.
    /// Breaking the connection is not enough: on Ctrl-C the main thread holds it too, and after shutdown dockerd hangs.
    pub(super) fn remove(self) {
        if let Some(mut stream) = self.stream {
            thread::spawn(move || io::copy(&mut stream, &mut io::sink()));
        }
        let _ = self.docker.json("DELETE", &self.path, &Value::Null);
    }
}

/// A temporary container, volume or image. Removed at the end, on an error and on Ctrl-C.
pub(super) struct Temporary(String);

impl Temporary {
    /// Call before creating: then Ctrl-C will not find a thing that is not on the record yet.
    pub(super) fn new(docker: &Docker, path: String) -> Self {
        left().push(Leftover { docker: docker.clone(), path: path.clone(), stream: None });
        Temporary(path)
    }

    pub(super) fn attached(&self, stream: &UnixStream) {
        if let Some(own) = left().iter_mut().find(|own| own.path == self.0) {
            own.stream = stream.try_clone().ok();
        }
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let mut left = left();
        if let Some(at) = left.iter().position(|own| own.path == self.0) {
            left.remove(at).remove();
        }
    }
}

pub(super) fn left() -> MutexGuard<'static, Vec<Leftover>> {
    lock(&LEFT)
}

/// Ctrl-C, closing the terminal and kill first remove what is temporary. Call it before creating threads.
pub(super) fn clean_on_signal() {
    // SAFETY: the set of signals lives to the end of the block, and the thread gets a copy
    // of its own. We change the mask of only this thread and of those that it creates.
    unsafe {
        let mut signals = std::mem::zeroed();
        libc::sigemptyset(&mut signals);
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            libc::sigaddset(&mut signals, signal);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &signals, std::ptr::null_mut());
        thread::spawn(move || {
            let mut signal = 0;
            libc::sigwait(&signals, &mut signal);
            // We do not release the locks: the main thread will not create, delete or print anything more.
            let (mut left, _output) = (left(), io::stdout().lock());
            _ = writeln!(io::stderr(), "\nStopped. Run the same command again, finished items are not copied twice.");
            while let Some(own) = left.pop() {
                own.remove();
            }
            exit(130);
        });
    }
}
