//! `nebula service install | uninstall | status`: the systemd user unit.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(all(unix, not(target_os = "macos")))]
pub const UNIT_NAME: &str = "nebula.service";

#[cfg(all(unix, not(target_os = "macos")))]
pub fn unit_path() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .context("HOME is not set")?,
        )
        .join(".config"),
    };
    Ok(base.join("systemd/user").join(UNIT_NAME))
}

/// Quote a value for a systemd unit file (`ExecStart=` word or `Environment=` item).
#[cfg(all(unix, not(target_os = "macos")))]
fn unit_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The unit file text. `env` holds NEBULA_* settings to carry into the service.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn unit_text(exe: &Path, env: &[(String, String)]) -> String {
    let mut s = String::new();
    s.push_str("[Unit]\n");
    s.push_str("Description=Nebula - script relay daemon for AI coding agents\n");
    s.push_str("After=network-online.target\n");
    s.push_str("Wants=network-online.target\n");
    s.push_str("StartLimitIntervalSec=0\n\n");
    s.push_str("[Service]\n");
    s.push_str("Type=simple\n");
    s.push_str(&format!(
        "ExecStart={} daemon\n",
        unit_quote(&exe.to_string_lossy())
    ));
    for (k, v) in env {
        s.push_str(&format!(
            "Environment={}\n",
            unit_quote(&format!("{k}={v}"))
        ));
    }
    s.push_str("Restart=always\n");
    // Stopping or restarting the daemon must not kill completion hooks that
    // are still running in their detached `nebula hook-run` processes (each
    // bounded by its 30 s timeout). cloudflared dies with the daemon anyway
    // (parent-death signal).
    s.push_str("KillMode=process\n");
    s.push_str("RestartSec=2\n\n");
    s.push_str("[Install]\n");
    s.push_str("WantedBy=default.target\n");
    s
}

#[cfg(target_os = "macos")]
pub const LABEL: &str = "io.github.alter-team.nebula";

#[cfg(target_os = "macos")]
pub fn plist_path() -> Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .context("HOME is not set")?;
    Ok(PathBuf::from(home)
        .join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist")))
}

#[cfg(target_os = "macos")]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The launchd agent. `KeepAlive` + `ThrottleInterval` are systemd's
/// `Restart=always` + `RestartSec=2`; `AbandonProcessGroup` is its
/// `KillMode=process`: stopping the daemon must not kill completion hooks
/// still running in their detached `nebula hook-run` processes. cloudflared
/// dies with the daemon anyway (its `tunnel-watch`). launchd has no journal,
/// so output goes to `log` (daemon.log next to the database).
#[cfg(target_os = "macos")]
pub fn plist_text(exe: &Path, env: &[(String, String)], log: &Path) -> String {
    let string = |v: &str| format!("<string>{}</string>", xml_escape(v));
    let mut s = String::new();
    s.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    s.push_str(
        "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
    );
    s.push_str("<plist version=\"1.0\">\n<dict>\n");
    s.push_str(&format!("  <key>Label</key>\n  {}\n", string(LABEL)));
    s.push_str("  <key>ProgramArguments</key>\n  <array>\n");
    s.push_str(&format!("    {}\n", string(&exe.to_string_lossy())));
    s.push_str(&format!("    {}\n", string("daemon")));
    s.push_str("  </array>\n");
    if !env.is_empty() {
        s.push_str("  <key>EnvironmentVariables</key>\n  <dict>\n");
        for (k, v) in env {
            s.push_str(&format!("    <key>{}</key>\n    {}\n", xml_escape(k), string(v)));
        }
        s.push_str("  </dict>\n");
    }
    s.push_str("  <key>RunAtLoad</key>\n  <true/>\n");
    s.push_str("  <key>KeepAlive</key>\n  <true/>\n");
    s.push_str("  <key>ThrottleInterval</key>\n  <integer>2</integer>\n");
    s.push_str("  <key>AbandonProcessGroup</key>\n  <true/>\n");
    s.push_str("  <key>ProcessType</key>\n  <string>Background</string>\n");
    let log = log.to_string_lossy();
    s.push_str(&format!("  <key>StandardOutPath</key>\n  {}\n", string(&log)));
    s.push_str(&format!("  <key>StandardErrorPath</key>\n  {}\n", string(&log)));
    s.push_str("</dict>\n</plist>\n");
    s
}

#[cfg(target_os = "macos")]
fn gui_domain() -> String {
    format!("gui/{}", rustix::process::getuid().as_raw())
}

#[cfg(target_os = "macos")]
fn launchctl(args: &[&str], dry_run: bool) -> Result<bool> {
    println!("+ launchctl {}", args.join(" "));
    if dry_run {
        return Ok(true);
    }
    let status = Command::new("launchctl")
        .args(args)
        .status()
        .context("cannot run launchctl")?;
    Ok(status.success())
}

/// Whether the agent is loaded in this user's GUI domain.
#[cfg(target_os = "macos")]
fn loaded() -> bool {
    Command::new("launchctl")
        .args(["print", &format!("{}/{LABEL}", gui_domain())])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// `bootout` returns before the job is fully gone; a `bootstrap` right after
/// it fails ("Input/output error"). Wait for it, at most 10 s.
#[cfg(target_os = "macos")]
fn wait_unloaded() {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while loaded() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

#[cfg(target_os = "macos")]
pub fn install(dry_run: bool) -> Result<i32> {
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .context("cannot determine the path of this executable")?;
    let path = plist_path()?;
    let data = crate::db::data_dir()?;
    let log = data.join("daemon.log");
    let text = plist_text(&exe, &carried_env(), &log);
    let domain = gui_domain();
    let target = format!("{domain}/{LABEL}");
    if dry_run {
        println!("# would write {}:", path.display());
        print!("{text}");
    } else {
        let dir = path.parent().context("plist path has no parent")?;
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        // The log lives next to the database; create that directory privately
        // (and the database with it) before launchd opens the log file.
        drop(crate::db::open_in(&data)?);
        std::fs::write(&path, &text).with_context(|| format!("cannot write {}", path.display()))?;
        println!("wrote {}", path.display());
    }
    // A loaded agent keeps its old definition and binary: unload it first so
    // the new plist takes effect (systemd: daemon-reload + restart).
    if dry_run || loaded() {
        let _ = launchctl(&["bootout", &target], dry_run)?;
        if !dry_run {
            wait_unloaded();
        }
    }
    let plist = path.to_string_lossy();
    if !launchctl(&["bootstrap", &domain, &plist], dry_run)? {
        bail!("launchctl bootstrap {domain} {plist} failed");
    }
    if !dry_run {
        println!("nebula service installed (log: {}); check it with: nebula status", log.display());
    }
    Ok(0)
}

#[cfg(target_os = "macos")]
pub fn uninstall(dry_run: bool) -> Result<i32> {
    let path = plist_path()?;
    let target = format!("{}/{LABEL}", gui_domain());
    if dry_run || loaded() {
        let _ = launchctl(&["bootout", &target], dry_run)?;
        if !dry_run {
            wait_unloaded();
        }
    }
    if dry_run {
        println!("# would remove {}", path.display());
    } else if path.exists() {
        std::fs::remove_file(&path).with_context(|| format!("cannot remove {}", path.display()))?;
        println!("removed {}", path.display());
    } else {
        println!("{} does not exist, nothing to remove", path.display());
    }
    Ok(0)
}

#[cfg(target_os = "macos")]
pub fn status() -> Result<i32> {
    let path = plist_path()?;
    if !path.exists() {
        println!("not installed ({} does not exist)", path.display());
        return Ok(3);
    }
    println!("agent file: {}", path.display());
    if !loaded() {
        println!("not loaded (run `nebula service install` again)");
        return Ok(3);
    }
    let status = Command::new("launchctl")
        .args(["print", &format!("{}/{LABEL}", gui_domain())])
        .status()
        .context("cannot run launchctl")?;
    Ok(status.code().unwrap_or(1))
}

/// NEBULA_* variables set right now that the daemon should also see.
fn carried_env() -> Vec<(String, String)> {
    [
        "NEBULA_HOME",
        "NEBULA_PORT",
        "NEBULA_NO_TUNNEL",
        "NEBULA_TUNNEL_URL",
        "NEBULA_CLOUDFLARED",
    ]
    .iter()
    .filter_map(|k| {
        std::env::var(k)
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| (k.to_string(), v))
    })
    .collect()
}

#[cfg(all(unix, not(target_os = "macos")))]
fn systemctl(args: &[&str], dry_run: bool) -> Result<bool> {
    println!("+ systemctl --user {}", args.join(" "));
    if dry_run {
        return Ok(true);
    }
    let status = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()
        .context("cannot run systemctl")?;
    Ok(status.success())
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn install(dry_run: bool) -> Result<i32> {
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .context("cannot determine the path of this executable")?;
    let path = unit_path()?;
    let text = unit_text(&exe, &carried_env());
    if dry_run {
        println!("# would write {}:", path.display());
        print!("{text}");
    } else {
        let dir = path.parent().context("unit path has no parent")?;
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        std::fs::write(&path, &text).with_context(|| format!("cannot write {}", path.display()))?;
        println!("wrote {}", path.display());
    }
    // If the service is already running, `enable --now` would leave the old
    // process in place; restart it then so it picks up the new unit/binary.
    let was_active = !dry_run
        && Command::new("systemctl")
            .args(["--user", "--quiet", "is-active", UNIT_NAME])
            .status()
            .is_ok_and(|s| s.success());
    if !systemctl(&["daemon-reload"], dry_run)? {
        bail!("systemctl --user daemon-reload failed");
    }
    if !systemctl(&["enable", "--now", UNIT_NAME], dry_run)? {
        bail!("systemctl --user enable --now {UNIT_NAME} failed");
    }
    if was_active && !systemctl(&["restart", UNIT_NAME], dry_run)? {
        bail!("systemctl --user restart {UNIT_NAME} failed");
    }
    if !dry_run {
        println!("nebula service installed; check it with: nebula status");
    }
    Ok(0)
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn uninstall(dry_run: bool) -> Result<i32> {
    let path = unit_path()?;
    if path.exists() || dry_run {
        let _ = systemctl(&["disable", "--now", UNIT_NAME], dry_run)?;
    }
    if dry_run {
        println!("# would remove {}", path.display());
    } else if path.exists() {
        std::fs::remove_file(&path).with_context(|| format!("cannot remove {}", path.display()))?;
        println!("removed {}", path.display());
    } else {
        println!("{} does not exist, nothing to remove", path.display());
    }
    let _ = systemctl(&["daemon-reload"], dry_run)?;
    Ok(0)
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn status() -> Result<i32> {
    let path = unit_path()?;
    if !path.exists() {
        println!("not installed ({} does not exist)", path.display());
        return Ok(3);
    }
    println!("unit file: {}", path.display());
    let status = Command::new("systemctl")
        .args(["--user", "--no-pager", "status", UNIT_NAME])
        .status()
        .context("cannot run systemctl")?;
    Ok(status.code().unwrap_or(1))
}

#[cfg(all(test, unix, not(target_os = "macos")))]
mod tests {
    use super::*;

    #[test]
    fn unit_file() {
        let t = unit_text(
            Path::new("/home/u/bin/nebula"),
            &[("NEBULA_PORT".into(), "7500".into())],
        );
        assert!(t.contains("ExecStart=\"/home/u/bin/nebula\" daemon\n"));
        assert!(t.contains("Environment=\"NEBULA_PORT=7500\"\n"));
        assert!(t.contains("Restart=always\n"));
        assert!(t.contains("KillMode=process\n"));
        assert!(t.contains("WantedBy=default.target\n"));
    }

    #[test]
    fn quoting() {
        let t = unit_text(Path::new("/opt/my tools/100%/ne\"bula"), &[]);
        assert!(t.contains("ExecStart=\"/opt/my tools/100%%/ne\\\"bula\" daemon\n"));
    }
}

#[cfg(windows)]
pub const TASK_NAME: &str = "Nebula";

#[cfg(windows)]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(windows)]
fn conhost() -> PathBuf {
    std::env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join(r"System32\conhost.exe")
}

#[cfg(windows)]
fn task_user() -> Result<String> {
    let user = std::env::var("USERNAME")
        .ok()
        .filter(|v| !v.is_empty())
        .context("USERNAME is not set")?;
    Ok(match std::env::var("USERDOMAIN").ok().filter(|v| !v.is_empty()) {
        Some(d) => format!("{d}\\{user}"),
        None => user,
    })
}

#[cfg(windows)]
pub fn task_arguments(exe: &Path, env: &[(String, String)]) -> Result<String> {
    let mut args = format!("--headless \"{}\" service-run", exe.display());
    for (k, v) in env {
        if v.contains('"') {
            bail!("{k} contains a double quote, which cannot be passed to the scheduled task");
        }
        args.push_str(&format!(" --env \"{k}={v}\""));
    }
    Ok(args)
}

#[cfg(windows)]
pub fn task_xml(user: &str, command: &Path, arguments: &str) -> String {
    let text = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Nebula - script relay daemon for AI coding agents</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>999</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{command}</Command>
      <Arguments>{arguments}</Arguments>
    </Exec>
  </Actions>
</Task>
"#,
        user = xml_escape(user),
        command = xml_escape(&command.to_string_lossy()),
        arguments = xml_escape(arguments)
    );
    text.replace('\n', "\r\n")
}

#[cfg(windows)]
fn schtasks(args: &[&str], dry_run: bool, quiet: bool) -> Result<bool> {
    println!("+ schtasks {}", args.join(" "));
    if dry_run {
        return Ok(true);
    }
    let mut cmd = Command::new("schtasks.exe");
    cmd.args(args);
    if quiet {
        cmd.stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
    }
    let status = cmd.status().context("cannot run schtasks.exe")?;
    Ok(status.success())
}

#[cfg(windows)]
fn task_exists() -> bool {
    Command::new("schtasks.exe")
        .args(["/Query", "/TN", TASK_NAME])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(windows)]
pub fn install(dry_run: bool) -> Result<i32> {
    let exe = std::env::current_exe()
        .context("cannot determine the path of this executable")?;
    let exe = std::path::absolute(&exe).unwrap_or(exe);
    let arguments = task_arguments(&exe, &carried_env())?;
    let xml = task_xml(&task_user()?, &conhost(), &arguments);
    let file = std::env::temp_dir().join(format!("nebula-task-{}.xml", std::process::id()));
    if dry_run {
        println!("# would write the scheduled task definition {}:", file.display());
        print!("{}", xml.replace("\r\n", "\n"));
    } else {
        let mut bytes = vec![0xff, 0xfe];
        for u in xml.encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        std::fs::write(&file, &bytes)
            .with_context(|| format!("cannot write {}", file.display()))?;
    }
    let was_active = !dry_run && task_exists();
    let file_arg = file.to_string_lossy().into_owned();
    let created = schtasks(&["/Create", "/XML", &file_arg, "/TN", TASK_NAME, "/F"], dry_run, false);
    if !dry_run {
        let _ = std::fs::remove_file(&file);
    }
    if !created? {
        bail!("schtasks /Create failed");
    }
    if was_active {
        let _ = schtasks(&["/End", "/TN", TASK_NAME], dry_run, true)?;
        stop_service_processes();
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    if !schtasks(&["/Run", "/TN", TASK_NAME], dry_run, false)? {
        bail!("schtasks /Run /TN {TASK_NAME} failed");
    }
    if !dry_run {
        println!(
            "nebula scheduled task installed (starts at logon, runs hidden); log: {}; check it with: nebula status",
            log_path()?.display()
        );
    }
    Ok(0)
}

#[cfg(windows)]
fn stop_service_processes() {
    let n = crate::winproc::terminate_matching(
        |args| {
            args.first()
                .is_some_and(|a| a.to_ascii_lowercase().contains("nebula"))
                && args.iter().any(|a| a == "service-run")
        },
        crate::winproc::EXIT_TERM,
    );
    if n > 0 {
        println!("stopped {n} nebula service-run process(es) and the daemon they supervised");
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

#[cfg(windows)]
pub fn uninstall(dry_run: bool) -> Result<i32> {
    if dry_run || task_exists() {
        let _ = schtasks(&["/End", "/TN", TASK_NAME], dry_run, true)?;
        if !dry_run {
            stop_service_processes();
        }
        if !schtasks(&["/Delete", "/TN", TASK_NAME, "/F"], dry_run, false)? {
            bail!("schtasks /Delete /TN {TASK_NAME} failed");
        }
    } else {
        if !dry_run {
            stop_service_processes();
        }
        println!("scheduled task {TASK_NAME} does not exist, nothing to remove");
    }
    Ok(0)
}

#[cfg(windows)]
pub fn status() -> Result<i32> {
    if !task_exists() {
        println!("not installed (no scheduled task {TASK_NAME})");
        return Ok(3);
    }
    println!("log: {}", log_path()?.display());
    let status = Command::new("schtasks.exe")
        .args(["/Query", "/TN", TASK_NAME, "/V", "/FO", "LIST"])
        .status()
        .context("cannot run schtasks.exe")?;
    Ok(status.code().unwrap_or(1))
}

#[cfg(windows)]
pub fn log_path() -> Result<PathBuf> {
    Ok(crate::db::data_dir()?.join("daemon.log"))
}

#[cfg(windows)]
pub fn service_run(env: &[String]) -> Result<i32> {
    use std::time::{Duration, Instant};
    for pair in env {
        let (k, v) = pair
            .split_once('=')
            .with_context(|| format!("--env {pair:?} is not NAME=VALUE"))?;
        if !k.starts_with("NEBULA_") {
            bail!("--env {k}: only NEBULA_* variables are carried");
        }
        unsafe { std::env::set_var(k, v) };
    }
    let exe = std::env::current_exe().context("cannot determine the path of this executable")?;
    let log = log_path()?;
    if let Some(dir) = log.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::winproc::exit_when_parent_exits();
    let job = crate::winproc::Job::new_supervisor().ok();
    let mut delay = Duration::from_secs(2);
    loop {
        let out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
            .with_context(|| format!("cannot open {}", log.display()))?;
        let started = Instant::now();
        let mut cmd = Command::new(&exe);
        cmd.arg("daemon")
            .stdin(std::process::Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out);
        let spawned = match &job {
            Some(j) => crate::winproc::spawn_in_job(&mut cmd, j).map(|(c, _)| c),
            None => cmd.spawn(),
        };
        let status = spawned.and_then(|mut c| c.wait());
        let line = match &status {
            Ok(s) => format!("nebula service: daemon exited ({s})"),
            Err(e) => format!("nebula service: cannot start the daemon: {e}"),
        };
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&log) {
            use std::io::Write;
            let _ = writeln!(f, "{} {line}", crate::util::fmt_time(crate::util::now_ms()));
        }
        if started.elapsed() > Duration::from_secs(60) {
            delay = Duration::from_secs(2);
        }
        std::thread::sleep(delay);
        delay = (delay * 2).min(Duration::from_secs(60));
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn task_definition() {
        let exe = Path::new(r"C:\Users\u\.local\bin\nebula.exe");
        let args = task_arguments(exe, &[("NEBULA_PORT".into(), "7500".into())]).unwrap();
        assert_eq!(
            args,
            r#"--headless "C:\Users\u\.local\bin\nebula.exe" service-run --env "NEBULA_PORT=7500""#
        );
        let xml = task_xml(r"PC\u&v", Path::new(r"C:\Windows\System32\conhost.exe"), &args);
        assert!(xml.contains("<UserId>PC\\u&amp;v</UserId>"));
        assert!(xml.contains("<Command>C:\\Windows\\System32\\conhost.exe</Command>"));
        assert!(xml.contains("service-run --env &quot;NEBULA_PORT=7500&quot;</Arguments>"));
        assert!(xml.contains("<LogonTrigger>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(task_arguments(exe, &[("NEBULA_HOME".into(), "a\"b".into())]).is_err());
    }
}
