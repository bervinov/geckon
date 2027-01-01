//! On the Mac geckon answers some docker commands itself. Here Docker is near, and nothing is to be gained.

use std::sync::Arc;

use crate::{home::Home, http::Socket, projects::Projects};

pub struct Shortcuts;

impl Shortcuts {
    pub fn new(_: &Home) -> Self {
        Shortcuts
    }

    pub fn answer(&self, _: &[u8], _: &mut Socket, _: &Arc<Projects>) -> Option<bool> {
        None
    }
}
