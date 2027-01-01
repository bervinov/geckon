//! geckon inside geckon.app, as it comes in the disk image. Nobody would look for a command there, so Terminal gets a link to
//! it in ~/.local/bin, where install.sh puts the program itself.

use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use crate::{Result, autostart, client, home::Home};

/// Where the program is in the app. Its Linux files are in Contents/Resources/linux.
pub const INSIDE: &str = "Contents/Helpers/geckon";

/// The app that this program is a part of. We remember it: Terminal starts us through the link, and uninstall removes the link.
pub fn app() -> Option<&'static Path> {
    static APP: OnceLock<Option<PathBuf>> = OnceLock::new();
    let find = || {
        let program = fs::canonicalize(env::current_exe().ok()?).ok()?;
        program.ends_with(INSIDE).then(|| program.ancestors().nth(3).map(Path::to_path_buf))?
    };
    APP.get_or_init(find).as_deref()
}

/// The path of this program for the service at login. The window takes the one in the app, Terminal the link: the service is the same.
pub fn program() -> Result<PathBuf> {
    Ok(app().map_or_else(env::current_exe, |app| Ok(app.join(INSIDE)))?)
}

/// Does this link lead to geckon in an app, this one or another?
pub fn ours(link: &Path) -> bool {
    fs::read_link(link).is_ok_and(|program| program.ends_with(INSIDE))
}

/// Makes the geckon command for Terminal, unless there is one. A file that is not our link is left alone.
pub fn link() -> Result {
    let (Some(app), Some(folder)) = (app(), client::beside()) else { return Ok(()) };
    let link = folder.join("geckon");
    let free = ours(&link) || fs::symlink_metadata(&link).is_err();
    if free && client::find("geckon").is_none_or(|found| found == link) {
        client::put(&app.join(INSIDE), &link)?;
    }
    Ok(())
}

/// The user has moved the app: the link and the service at login still lead to its old place. Called at the start, and a start
/// matters more than both, so an error does not stop it.
pub fn follow(home: &Home) {
    if client::beside().map(|folder| folder.join("geckon")).is_some_and(|link| ours(&link) && !link.exists()) {
        let _ = link();
    }
    let _ = autostart::follow(home);
}

pub fn unlink() -> Result {
    let link = client::beside().map(|folder| folder.join("geckon")).filter(|link| ours(link));
    Ok(link.map_or(Ok(()), fs::remove_file)?)
}
