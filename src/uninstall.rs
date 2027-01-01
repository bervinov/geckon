//! `geckon uninstall`: removes from the Mac everything geckon has made. The data only if the answer was yes.

use std::{
    fs,
    io::{IsTerminal, stdin},
    os::unix::fs::MetadataExt,
    path::Path,
    process::Command,
};

use crate::{
    Result, autostart, bundle, client, context,
    home::{FILES, Home},
    https, shell,
};

pub fn run(home: &Home) -> Result {
    if home.running() {
        crate::stop(home)?;
    }
    if autostart::remove(home)? {
        println!("autostart is off");
    }
    context::remove(home)?;
    client::remove(home)?; // after the context: it takes docker to remove that one
    bundle::unlink()?;
    shell::forget()?;
    if https::forget(home)? {
        println!("https is off, macOS no longer trusts its certificate");
    }
    if home.0.exists() {
        remove_data(home)?;
    }
    remove_app()?;
    remove_program()
}

/// install.sh and make install put the window there. Another app with the same name is left alone, and so is one with geckon
/// inside: that one came from the disk image.
fn remove_app() -> Result {
    let Some(folder) = std::env::home_dir() else { return Ok(()) };
    let app = folder.join("Applications/geckon.app");
    let about = fs::read_to_string(app.join("Contents/Info.plist")).unwrap_or_default();
    if about.contains("<string>io.geckon.app</string>") && !app.join(bundle::INSIDE).exists() {
        close(&app);
        fs::remove_dir_all(&app)?;
        println!("{} is removed", app.display());
    }
    Ok(())
}

/// The window keeps nothing, so an open one can simply be killed.
fn close(app: &Path) {
    let _ = Command::new("/usr/bin/pkill").arg("-f").arg(format!("^{}/Contents/MacOS/", app.display())).status();
    if let Some(folder) = std::env::home_dir() {
        let _ = fs::remove_file(folder.join("Library/Preferences/io.geckon.app.plist")); // where the window stood
    }
}

fn remove_data(home: &Home) -> Result {
    let folder = home.0.display();
    let files = FILES.iter().filter_map(|file| home.0.join(file).metadata().ok());
    let size = files.map(|file| file.blocks() * 512).sum::<u64>() as f64 / 1e9;
    println!("Images, containers and volumes are in {folder}, {size:.1} GB.");
    let mut answer = String::new();
    if stdin().is_terminal() {
        println!("Delete them forever? Type yes, any other answer keeps them:");
        stdin().read_line(&mut answer)?;
    }
    if answer.trim().to_lowercase() != "yes" {
        println!("They are kept. To delete them: rm -rf '{folder}'");
        return Ok(());
    }
    // Only our own files: the folder may be a link to an external disk where other things lie too.
    // disk.img itself may be a link to such a disk as well. Other links are not followed: the SSH agent is not ours.
    let _ = fs::canonicalize(home.disk()).and_then(fs::remove_file);
    for file in FILES {
        let _ = fs::remove_file(home.0.join(file));
    }
    let _ = fs::remove_dir_all(home.0.join("probe")); // a folder: an interrupted check leaves it, see witness.rs
    if fs::remove_dir(fs::canonicalize(&home.0)?).is_err() {
        println!("Other files are left in {folder}, look through them");
        return Ok(());
    }
    let _ = fs::remove_file(&home.0); // the link itself
    println!("the data is deleted");
    Ok(())
}

fn remove_program() -> Result {
    if let Some(app) = bundle::app() {
        // macOS keeps programs in Terminal from deleting apps. An open one would not go to the Trash either.
        close(app);
        println!("The last step: drag {} to the Trash", app.display());
        return Ok(());
    }
    let program = fs::canonicalize(std::env::current_exe()?)?;
    let share = program.with_file_name("../share/geckon");
    if program.components().any(|part| part.as_os_str() == "Cellar") {
        println!("The last step: brew uninstall geckon");
    } else if share.join("initrd").exists() {
        fs::remove_dir_all(share)?;
        fs::remove_file(program)?;
        println!("geckon is removed");
    } else {
        let folder = program.with_file_name("");
        let folder = folder.display();
        println!("This copy of geckon was not installed, delete {folder} yourself");
    }
    Ok(())
}
