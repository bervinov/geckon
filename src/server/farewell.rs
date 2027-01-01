//! On the Mac a container that will not hear the request to stop is ended at once. Here Docker waits as long as it always does.

use super::*;

impl Leaving {
    pub fn tell(&self) -> bool {
        false
    }

    pub fn hurry(&mut self) {}
}

impl Projects {
    pub fn flush(&self) {}
}
