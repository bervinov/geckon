//! Start at login: a file in ~/Library/LaunchAgents that launchd reads.

use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

use crate::{Result, bundle, home::Home};

/// With this variable launchd itself is running start, and it must not be asked a second time.
const AGENT: &str = "GECKON_AGENT";

/// Every geckon folder has its own service: launchd tells them apart only by name.
fn label(home: &Home) -> String {
    format!("io.geckon{}", home.0.to_string_lossy().replace(|letter: char| !letter.is_ascii_alphanumeric(), "-"))
}

fn file(home: &Home) -> Result<PathBuf> {
    let folder = std::env::home_dir().ok_or("no home folder")?;
    Ok(folder.join(format!("Library/LaunchAgents/{}.plist", label(home))))
}

/// Description of the service. AbandonProcessGroup: the start command exits, and the virtual machine goes on.
/// Interactive: without it launchd holds back the processor and the disk, as for background services.
/// ThrottleInterval: without it start right after stop waits for up to 10 seconds.
fn service(home: &Home) -> Result<String> {
    let escape = |text: &OsStr| text.to_string_lossy().replace('&', "&amp;").replace('<', "&lt;");
    let (label, program) = (label(home), escape(bundle::program()?.as_os_str()));
    // Settings could be given as variables, then the service must get them too.
    let set = std::env::vars_os().filter(|(name, _)| name.to_string_lossy().starts_with("GECKON_"));
    let mut variables: BTreeMap<OsString, OsString> = set.collect();
    variables.extend([("GECKON_HOME".into(), home.0.clone().into()), (AGENT.into(), "1".into())]);
    let variables =
        variables.iter().map(|(name, value)| format!("\n        <key>{}</key><string>{}</string>", escape(name), escape(value)));
    let variables: String = variables.collect();
    // Then System Settings show the app as the owner of the service, not the name from its signature.
    let owner = bundle::app().map_or("", |_| "\n    <key>AssociatedBundleIdentifiers</key><string>io.geckon.app</string>");
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
    <key>Label</key><string>{label}</string>
    <key>ProgramArguments</key><array><string>{program}</string><string>start</string></array>
    <key>EnvironmentVariables</key><dict>{variables}
    </dict>
    <key>RunAtLoad</key><true/>
    <key>AbandonProcessGroup</key><true/>
    <key>ProcessType</key><string>Interactive</string>
    <key>ThrottleInterval</key><integer>1</integer>{owner}
</dict></plist>
"#
    ))
}

/// Returns a finished launchctl if it did its job. gui: services of the logged-in user.
fn launchctl(action: &str, target: &str, file: Option<&PathBuf>) -> Option<Child> {
    let mut command = Command::new("/bin/launchctl");
    // SAFETY: only returns the number of the user.
    command.args([action, &format!("gui/{}{target}", unsafe { libc::getuid() })]).args(file);
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok()?;
    child.wait().ok()?.success().then_some(child)
}

/// If autostart is on, starts geckon as a launchd service and waits for the background
/// process. macOS divides the processor first between applications and services and only
/// then inside them: a virtual machine started from a terminal shares its part with
/// every build running there, and a service has a part of its own. None: start as usual.
pub fn launch(home: &Home) -> Option<Child> {
    let file = file(home).ok()?;
    // A service of another copy of geckon or with other settings does not suit us.
    if std::env::var_os(AGENT).is_some() || fs::read_to_string(&file).ok()? != service(home).ok()? {
        return None;
    }
    // kickstart runs a service launchd already knows, and bootstrap introduces it and runs it at once.
    let child = launchctl("kickstart", &format!("/{}", label(home)), None).or_else(|| launchctl("bootstrap", "", Some(&file)))?;
    let begin = Instant::now();
    while !(home.running() && home.attended()) {
        if begin.elapsed() > Duration::from_secs(3) {
            return None;
        }
        sleep(Duration::from_millis(20));
    }
    Some(child)
}

pub fn enable(home: &Home) -> Result {
    remove(home)?;
    let file = file(home)?;
    fs::create_dir_all(file.with_file_name(""))?;
    fs::write(&file, service(home)?)?;
    println!("geckon will start at login ({})", file.display());
    // macOS gives a program from a terminal the permissions of the terminal, and a service has its own.
    println!(
        "macOS will ask whether geckon may use Documents, Desktop, Downloads and the local network. Without that, containers do not see them"
    );
    Ok(())
}

/// If the program of the service is no longer there, this one takes its place.
pub fn follow(home: &Home) -> Result {
    let file = file(home)?;
    let old = fs::read_to_string(&file).unwrap_or_default();
    let program = old.split_once("<array><string>").and_then(|(_, rest)| rest.split_once("</string>"));
    if program.is_some_and(|(program, _)| !Path::new(&program.replace("&lt;", "<").replace("&amp;", "&")).exists()) {
        remove(home)?;
        fs::write(&file, service(home)?)?;
    }
    Ok(())
}

pub fn disable(home: &Home) -> Result {
    remove(home)?;
    println!("autostart is off");
    Ok(())
}

pub fn enabled(home: &Home) -> bool {
    file(home).is_ok_and(|file| file.exists())
}

/// Returns true if autostart was on. Does not touch a running virtual machine.
pub fn remove(home: &Home) -> Result<bool> {
    launchctl("bootout", &format!("/{}", label(home)), None);
    Ok(enabled(home) && fs::remove_file(file(home)?).map(|()| true)?)
}
