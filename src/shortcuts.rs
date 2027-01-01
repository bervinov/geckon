//! Answers to docker commands that geckon gives itself, without waking Linux: lists, logs and stats.

use std::sync::Arc;

use crate::{home::Home, http::Socket, list::List, logs::Logs, projects::Projects, stats};

pub struct Shortcuts {
    pub logs: Logs,
    pub list: Arc<List>,
}

impl Shortcuts {
    pub fn new(home: &Home) -> Self {
        Shortcuts { logs: Logs::new(home), list: List::new(home) }
    }

    /// None: this is for Docker. No: the client has left or must not send more on this connection.
    pub fn answer(&self, request: &[u8], client: &mut Socket, projects: &Arc<Projects>) -> Option<bool> {
        let own = self.logs.answer(request, client).or_else(|| self.list.answer(request, client, projects));
        own.or_else(|| stats::answer(request, client, &self.list))
    }
}
