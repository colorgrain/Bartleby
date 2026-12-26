// resolve.rs — DaVinci Resolve (Studio) through its scripting API.
//
// The work is done by `resolve_bridge.py` (embedded here, written to the
// config dir at each call), run with Resolve's own Python: ResolvePython
// (Resolve ≥ 21.1) or, for older versions, a system Python 3 with the
// RESOLVE_SCRIPT_API / RESOLVE_SCRIPT_LIB / PYTHONPATH variables of Resolve's
// README. One process per request: JSON in on stdin, one JSON line out.
// External scripting needs Resolve Studio, running, with Preferences → System
// → General → External scripting using: Local.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

const BRIDGE: &str = include_str!("resolve_bridge.py");

/// Commands the bridge accepts (the JS side can ask for nothing else).
pub const COMMANDS: &[&str] = &["status", "projects", "project_info", "timeline_options", "send"];

/// An error for the Resolve window: `code` lets it pick its message
/// (`not_installed`, `not_running`, `blocked`, `not_found`, `timeout`…).
#[derive(Serialize, Debug)]
pub struct ResolveError {
    pub code: String,
    pub message: String,
}

fn err(code: &str, message: impl Into<String>) -> ResolveError {
    ResolveError { code: code.into(), message: message.into() }
}

/// Resolve's install: (ResolvePython, scripting API dir, fusionscript lib).
fn install() -> (PathBuf, PathBuf, PathBuf) {
    if cfg!(target_os = "macos") {
        let app = PathBuf::from("/Applications/DaVinci Resolve/DaVinci Resolve.app/Contents");
        (app.join("Applications/ResolvePython"),
         PathBuf::from("/Library/Application Support/Blackmagic Design/DaVinci Resolve/Developer/Scripting"),
         app.join("Libraries/Fusion/fusionscript.so"))
    } else if cfg!(target_os = "windows") {
        let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
        let pd = std::env::var("PROGRAMDATA").unwrap_or_else(|_| r"C:\ProgramData".into());
        let app = PathBuf::from(pf).join(r"Blackmagic Design\DaVinci Resolve");
        (app.join(r"ResolvePython\ResolvePython.exe"),
         PathBuf::from(pd).join(r"Blackmagic Design\DaVinci Resolve\Support\Developer\Scripting"),
         app.join("fusionscript.dll"))
    } else {
        (PathBuf::from("/opt/resolve/bin/ResolvePython"),
         PathBuf::from("/opt/resolve/Developer/Scripting"),
         PathBuf::from("/opt/resolve/libs/Fusion/fusionscript.so"))
    }
}

/// The Python to run the bridge with, and its extra environment.
fn python() -> Result<(PathBuf, Vec<(String, String)>), ResolveError> {
    let (resolve_python, api, lib) = install();
    if resolve_python.exists() {
        return Ok((resolve_python, Vec::new()));
    }
    if !lib.exists() {
        return Err(err("not_installed", "DaVinci Resolve was not found on this computer."));
    }
    // Resolve < 21.1: a system Python 3 and the README's variables.
    let modules = api.join("Modules");
    let sep = if cfg!(windows) { ";" } else { ":" };
    let pythonpath = match std::env::var("PYTHONPATH") {
        Ok(p) if !p.is_empty() => format!("{}{}{}", p, sep, modules.display()),
        _ => modules.display().to_string(),
    };
    let env = vec![
        ("RESOLVE_SCRIPT_API".to_string(), api.display().to_string()),
        ("RESOLVE_SCRIPT_LIB".to_string(), lib.display().to_string()),
        ("PYTHONPATH".to_string(), pythonpath),
    ];
    for name in if cfg!(windows) { &["python", "py"][..] } else { &["python3", "python"][..] } {
        if let Ok(p) = which(name) { return Ok((p, env)); }
    }
    Err(err("no_python", "This version of DaVinci Resolve needs Python 3 installed (Resolve 21.1 and later bring their own)."))
}

fn which(name: &str) -> Result<PathBuf, ()> {
    let path = std::env::var_os("PATH").ok_or(())?;
    let exts: &[&str] = if cfg!(windows) { &[".exe", ""] } else { &[""] };
    for dir in std::env::split_paths(&path) {
        for ext in exts {
            let p = dir.join(format!("{}{}", name, ext));
            if p.is_file() { return Ok(p); }
        }
    }
    Err(())
}

/// The bridge script, written next to settings.json when missing or changed.
fn script() -> Result<PathBuf, ResolveError> {
    let dir = crate::settings::Settings::config_dir();
    let path = dir.join("resolve_bridge.py");
    if std::fs::read_to_string(&path).ok().as_deref() != Some(BRIDGE) {
        std::fs::create_dir_all(&dir).map_err(|e| err("error", e.to_string()))?;
        std::fs::write(&path, BRIDGE).map_err(|e| err("error", e.to_string()))?;
    }
    Ok(path)
}

/// How long a command may take (an import of many clips is slow).
fn timeout_for(cmd: &str) -> Duration {
    Duration::from_secs(match cmd { "send" => 900, _ => 90 })
}

/// Runs one bridge command. Blocking: call from a blocking thread.
pub fn call(cmd: &str, args: Value) -> Result<Value, ResolveError> {
    if !COMMANDS.contains(&cmd) { return Err(err("error", format!("Unknown command {:?}", cmd))); }
    let (py, env) = python()?;
    let script = script()?;
    let mut command = Command::new(&py);
    command.arg("-B").arg(&script)
        .envs(env)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command.spawn().map_err(|e| err("no_python", format!("{}: {}", py.display(), e)))?;
    // A send imports the card's camera files only, listed here
    // (camera_files.rs), not the whole folder: no thumbnails, no camera proxies.
    let mut args = args;
    if cmd == "send" {
        if let Some(media) = args["media"].as_str().map(std::path::PathBuf::from) {
            let skip = crate::camera_files::proxy_folder(&media, args["proxy"]["folder"].as_str().unwrap_or(""));
            args["files"] = serde_json::json!(crate::camera_files::import_items(&media, Some(&skip)));
        }
    }
    let request = serde_json::json!({ "cmd": cmd, "args": args }).to_string();
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(request.as_bytes());
    }
    // Read the pipes on their own threads so a chatty process never blocks.
    let mut out = child.stdout.take().unwrap();
    let mut errp = child.stderr.take().unwrap();
    let out_t = std::thread::spawn(move || { let mut s = String::new(); let _ = out.read_to_string(&mut s); s });
    let err_t = std::thread::spawn(move || { let mut s = String::new(); let _ = errp.read_to_string(&mut s); s });
    let deadline = Instant::now() + timeout_for(cmd);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(err("timeout", "DaVinci Resolve did not answer in time (is a dialog open in Resolve?)."));
            }
        }
    }
    let stdout = out_t.join().unwrap_or_default();
    let stderr = err_t.join().unwrap_or_default();
    parse_reply(&stdout, &stderr)
}

/// The bridge's answer is its last JSON line (Resolve's module may print
/// before it).
fn parse_reply(stdout: &str, stderr: &str) -> Result<Value, ResolveError> {
    let reply = stdout.lines().rev().map(str::trim).find(|l| l.starts_with('{'))
        .and_then(|l| serde_json::from_str::<Value>(l).ok());
    let Some(reply) = reply else {
        let detail = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no answer");
        return Err(err("error", format!("The Resolve bridge failed: {}", detail.trim())));
    };
    if reply["ok"].as_bool() == Some(true) {
        Ok(reply["data"].clone())
    } else {
        Err(err(reply["code"].as_str().unwrap_or("error"),
                reply["error"].as_str().unwrap_or("Unknown error")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_are_parsed() {
        let ok = parse_reply("Resolve says hi\n{\"ok\": true, \"data\": {\"a\": 1}}\n", "").unwrap();
        assert_eq!(ok["a"], 1);
        let e = parse_reply("{\"ok\": false, \"error\": \"Resolve is not running\", \"code\": \"not_running\"}", "").unwrap_err();
        assert_eq!((e.code.as_str(), e.message.as_str()), ("not_running", "Resolve is not running"));
        let e = parse_reply("", "Traceback…\nSyntaxError: bad\n").unwrap_err();
        assert!(e.message.ends_with("SyntaxError: bad"));
    }

    /// The bridge's own tests (fake Resolve), when a Python 3 is around.
    #[test]
    fn bridge_tests_pass() {
        let Ok(py) = which("python3").or_else(|_| which("python")) else { return };
        let test = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/resolve_bridge_test.py");
        let out = Command::new(py).arg("-B").arg(&test).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    /// Against the real Resolve (running, external scripting on):
    /// `cargo test resolve_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn resolve_live() {
        println!("{:?}", call("status", serde_json::json!({})));
        println!("{:?}", call("projects", serde_json::json!({})));
    }
}
