//! `rw` — command line for the Remote Work agent running on this computer.
//!
//!   rw notify "Task 1 done"                     title only
//!   rw notify "Task 1 done" "Login page fixed"  title + body
//!   rw notify "Build" "Passed" --tag build      same tag replaces the previous one
//!   echo "long text" | rw notify "Report" -     body from stdin
//!   rw run -- cargo test                        run a command, then say how it went
//!   rw status                                   is the agent running?
//!   rw usage                                    data used by phones, live and this month
//!
//! Talks to the agent over localhost only; the agent refuses /api/notify
//! from other machines.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use protocol::human_bytes as human;

const USAGE: &str = "\
Usage:
  rw notify <title> [body|-] [--tag <tag>]   send a message to your phone
  rw run [--name <name>] [--] <command…>     run a command and send a message when it ends
  rw status                                  check the agent is running
  rw usage                                   data used by each session and this month

Body \"-\" reads the message text from stdin.
Env: REMOTE_WORK_PORT overrides the port from the agent settings.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("notify") | Some("n") => notify(&args[1..]),
        Some("run") => return run(&args[1..]),
        Some("status") => status(),
        Some("usage") => usage(),
        Some("-h") | Some("--help") | Some("help") | None => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Some(other) => Err(format!("unknown command \"{other}\"\n\n{USAGE}")),
    };
    match result {
        Ok(msg) => {
            println!("{msg}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("rw: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Runs a command with the terminal it was started in, then tells the phone how
/// it ended. Exits like the command did, so it can be used inside scripts.
fn run(args: &[String]) -> ExitCode {
    let (name, command) = match run_args(args) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("rw: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    // Ctrl+C is for the command; we stay to report how it ended.
    #[cfg(unix)]
    unsafe {
        extern "C" fn ignore(_: libc::c_int) {}
        // A handler, not SIG_IGN: the command would inherit that.
        libc::signal(libc::SIGINT, ignore as *const () as libc::sighandler_t);
    }
    let started = Instant::now();
    let status = std::process::Command::new(&command[0]).args(&command[1..]).status();
    let took = duration(started.elapsed().as_secs());
    let (title, code) = match &status {
        Ok(s) if s.success() => (format!("✅ {name}"), 0),
        Ok(s) => (format!("❌ {name}"), s.code().unwrap_or(130)),
        Err(e) => {
            eprintln!("rw: could not run {}: {e}", command[0]);
            return ExitCode::from(127);
        }
    };
    let body = match code {
        0 => format!("Finished in {took}"),
        _ => format!("Failed after {took} ({})", status.unwrap()),
    };
    match send(&title, &body, None) {
        Ok(_) => {}
        Err(e) => eprintln!("rw: no message sent: {e}"),
    }
    ExitCode::from((code & 0xff) as u8)
}

/// Splits `[--name <name>] [--] <command…>`.
fn run_args(args: &[String]) -> Result<(String, &[String]), String> {
    let mut rest = args;
    let mut name = None;
    if let [flag, value, more @ ..] = rest
        && flag == "--name"
    {
        name = Some(value.clone());
        rest = more;
    }
    if let [dashes, more @ ..] = rest
        && dashes == "--"
    {
        rest = more;
    }
    if rest.is_empty() {
        return Err("a command is required".into());
    }
    let name = name.unwrap_or_else(|| rest.join(" ").chars().take(80).collect());
    Ok((name, rest))
}

fn duration(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs} s"),
        60..3600 => format!("{} min {} s", secs / 60, secs % 60),
        _ => format!("{} h {} min", secs / 3600, secs % 3600 / 60),
    }
}

fn notify(args: &[String]) -> Result<String, String> {
    let mut positional = Vec::new();
    let mut tag = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--tag" | "-t" => tag = Some(it.next().ok_or("--tag needs a value")?.clone()),
            _ => positional.push(a.clone()),
        }
    }
    let title = positional.first().filter(|t| !t.trim().is_empty()).ok_or(format!("a title is required\n\n{USAGE}"))?;
    let mut body = positional.get(1..).map(|b| b.join(" ")).unwrap_or_default();
    if body == "-" {
        body.clear();
        std::io::stdin().read_to_string(&mut body).map_err(|e| e.to_string())?;
    }
    send(title, body.trim(), tag)
}

fn send(title: &str, body: &str, tag: Option<String>) -> Result<String, String> {
    let payload = serde_json::json!({ "title": title, "body": body, "tag": tag });
    let res = request("POST", "/api/notify", Some(&payload.to_string()))?;
    let v: serde_json::Value = serde_json::from_str(&res).map_err(|_| format!("unexpected reply: {res}"))?;
    let n = v["delivered_to"].as_u64().unwrap_or(0);
    Ok(match n {
        0 => "Saved. No phone is listening right now; it will get it when the app reconnects.".into(),
        1 => "Sent to 1 phone.".into(),
        n => format!("Sent to {n} phones."),
    })
}

fn status() -> Result<String, String> {
    let res = request("GET", "/api/info", None)?;
    let v: serde_json::Value = serde_json::from_str(&res).map_err(|_| format!("unexpected reply: {res}"))?;
    Ok(format!("Agent \"{}\" is running on port {}.", v["name"].as_str().unwrap_or("?"), port()))
}

fn usage() -> Result<String, String> {
    let res = request("GET", "/api/usage", None)?;
    let v: serde_json::Value = serde_json::from_str(&res).map_err(|_| format!("unexpected reply: {res}"))?;
    let num = |v: &serde_json::Value| v.as_u64().unwrap_or(0);
    let via = |v: &serde_json::Value| if v["internet"] == true { "internet" } else { "local network" };
    let mut out = Vec::new();
    for s in v["live"].as_array().into_iter().flatten() {
        let t: protocol::TrafficInfo = serde_json::from_value(s["traffic"].clone()).unwrap_or_default();
        out.push(format!(
            "● {} ({}, {} min): sent {}, received {}, now {}/s, about {}/hour",
            s["phone"].as_str().unwrap_or("?"),
            via(s),
            t.seconds / 60,
            human(t.sent),
            human(t.received),
            human(t.sent_per_sec + t.received_per_sec),
            human(t.bytes_per_hour()),
        ));
    }
    if out.is_empty() {
        out.push("No phone is connected.".into());
    }
    let m = &v["month"];
    out.push(format!(
        "This month: {} ({} through the internet)",
        human(num(&m["sent"]) + num(&m["received"])),
        human(num(&m["internet_sent"]) + num(&m["internet_received"])),
    ));
    out.push("Last sessions:".into());
    for s in v["sessions"].as_array().into_iter().flatten().rev().take(10) {
        out.push(format!(
            "  {} ({}, {} min): sent {}, received {}",
            s["phone"].as_str().unwrap_or("?"),
            via(s),
            num(&s["seconds"]) / 60,
            human(num(&s["sent"])),
            human(num(&s["received"])),
        ));
    }
    Ok(out.join("\n"))
}

/// Port from REMOTE_WORK_PORT, else the agent's saved settings, else the default.
fn port() -> u16 {
    if let Some(p) = std::env::var("REMOTE_WORK_PORT").ok().and_then(|p| p.parse().ok()) {
        return p;
    }
    let dir = std::env::var_os("REMOTE_WORK_CONFIG_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::config_dir().map(|d| d.join("remote-work")));
    dir.and_then(|d| std::fs::read(d.join("agent.json")).ok())
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v["port"].as_u64())
        .map(|p| p as u16)
        .unwrap_or(protocol::DEFAULT_PORT)
}

/// Minimal HTTP/1.1 client: one request, `Connection: close`, returns the body.
fn request(method: &str, path: &str, body: Option<&str>) -> Result<String, String> {
    let port = port();
    let mut s = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(2))
        .map_err(|_| format!("the Remote Work agent is not running (nothing on port {port})."))?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok();
    let body = body.unwrap_or("");
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut raw = String::new();
    s.read_to_string(&mut raw).map_err(|e| e.to_string())?;
    let (head, rest) = raw.split_once("\r\n\r\n").ok_or("bad reply from the agent")?;
    let status = head.split_whitespace().nth(1).unwrap_or("");
    if status != "200" {
        return Err(format!("agent answered {status}: {}", rest.trim()));
    }
    Ok(rest.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_keeps_the_command_as_written() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let check = |a: &[&str], name: &str, cmd: &[&str]| {
            assert_eq!(run_args(&v(a)).unwrap(), (name.to_string(), &v(cmd)[..]));
        };
        check(&["npm", "run", "build"], "npm run build", &["npm", "run", "build"]);
        check(&["--name", "Build", "--", "make", "--name", "x"], "Build", &["make", "--name", "x"]);
        assert!(run_args(&v(&["--"])).is_err());
    }
}
