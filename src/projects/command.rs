//! The commands geckon status, sleep and wake: the terminal sends them to the background process.

use super::*;

impl Projects {
    /// `head` is what geckon status says before the projects. An error is a phrase for the user.
    pub fn command(self: &Arc<Self>, command: &str, head: &dyn Fn() -> String) -> std::result::Result<String, String> {
        let (action, name) = command.split_once('/').unwrap_or((command, ""));
        match (action, self.find(name)) {
            ("status", _) if name == "json" => Ok(self.json().to_string()),
            ("status", _) => Ok(head() + &self.report()),
            #[cfg(target_os = "linux")]
            ("https", _) => {
                crate::certificates::OURS.get().ok_or("https is off, geckon status tells more".into()).and_then(|ours| ours.hurry(name))
            }
            (_, None) => Err(format!("no running project {name}")),
            // A use that comes at the same moment cancels the sleep, and the project may have just changed: we try again.
            ("sleep", Some(project)) => match (0..5).any(|attempt| {
                sleep(Duration::from_millis(attempt * 100));
                self.find(name).is_some_and(|project| {
                    self.settle(&project);
                    self.sleep(&project)
                })
            }) {
                true => Ok(format!("{} is asleep\n", project.name)),
                false => Err(format!(
                    "{} did not fall asleep: {}",
                    project.name,
                    full(&self.home).unwrap_or("it is in use or its containers have just changed".into())
                )),
            },
            // src/folders.rs sends edited when files of a project are changed on the Mac.
            ("wake" | "edited", Some(project)) => {
                self.touch(&project);
                Ok(format!("{} is running\n", project.name))
            }
            _ => Err("unknown command".to_string()),
        }
    }
}
