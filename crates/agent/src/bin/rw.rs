//! `rw` — command line for the Remote Work agent running on this computer.
//!
//!   rw notify "Task 1 done" "Login page fixed"  a message on the phone
//!   rw ask "Deploy now?" -o Yes -o Later        a question; prints the answer
//!   rw run -- cargo test                        run a command, then say how it went
//!   rw send report.pdf                          offer a file for download
//!   rw term                                     a terminal the phone can continue in
//!   rw connect claude                           Claude Code asks and reports on the phone
//!
//! Talks to the agent over localhost only; the agent refuses these requests
//! from other machines.

#[path = "../awake.rs"]
mod awake;
#[path = "../claude_code.rs"]
mod claude_code;
#[path = "../local_api.rs"]
mod local_api;

use std::io::Read;
use std::process::ExitCode;
use std::time::Instant;

use local_api::{port, request};
use protocol::human_bytes as human;
use serde_json::{json, Value};

const USAGE: &str = "\
Messages:
  rw notify <title> [body|-]     send a message to your phone; \"-\" reads the text from stdin
      --tag <tag>                replace the previous message with the same tag
      --screenshot               attach a picture of the screen
  rw send <file…>                let the phone download files
  rw run [--name <name>] [--] <command…>
                                 run a command and send a message when it ends

Questions (wait for the phone and print the answer):
  rw ask <question> [details]
      -o, --option <text>        a button; repeat for more. Without options: free text
      --text                     allow free text besides the options
      --timeout <90s|10m|2h>     give up after this time (exit code 2)
  rw confirm <question> [details]
                                 Yes / No; exit code 0 for yes, 1 for no

Terminals (keep running when you close them; continue on the phone, or here):
  rw term [command…]             start one
  rw term --join [number]        continue one that is running
  rw term --list

  rw connect claude              let Claude Code ask and report on your phone while you are away
  rw disconnect claude
  rw open                        open the Remote Work window
  rw status                      check the agent is running
  rw usage                       data used by each session and this month

Env: REMOTE_WORK_PORT overrides the port from the agent settings.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.get(1).is_some_and(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let result = match args.first().map(String::as_str) {
        Some("notify") | Some("n") => notify(&args[1..]),
        Some("run") => return run(&args[1..]),
        Some("ask") => return ask(&args[1..], false),
        Some("confirm") => return ask(&args[1..], true),
        Some("send") => send_files(&args[1..]),
        Some("term") | Some("terminal") => return terminal::command(&args[1..]),
        Some("connect") => connect(&args[1..], true),
        Some("disconnect") => connect(&args[1..], false),
        Some("hook") => {
            hook();
            return ExitCode::SUCCESS;
        }
        Some("open") => open_window(),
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
    let _awake = awake::Awake::start(&name);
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
    match send(json!({ "title": title, "body": body })) {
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

/// Splits the arguments into flags with a value, flags without, and the rest.
struct Args {
    rest: Vec<String>,
    values: Vec<(&'static str, String)>,
    flags: Vec<&'static str>,
}

fn parse(args: &[String], with_value: &[(&str, &'static str)], alone: &[&'static str]) -> Result<Args, String> {
    let mut out = Args { rest: Vec::new(), values: Vec::new(), flags: Vec::new() };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--" {
            out.rest.extend(it.by_ref().cloned());
        } else if let Some((_, name)) = with_value.iter().find(|(flag, _)| flag == a) {
            out.values.push((name, it.next().ok_or(format!("{a} needs a value"))?.clone()));
        } else if let Some(flag) = alone.iter().find(|f| *f == a) {
            out.flags.push(flag);
        } else if a.starts_with("--") {
            return Err(format!("unknown option {a}\n\n{USAGE}"));
        } else {
            out.rest.push(a.clone());
        }
    }
    Ok(out)
}

impl Args {
    fn value(&self, name: &str) -> Option<&String> {
        self.values.iter().rev().find(|(n, _)| *n == name).map(|(_, v)| v)
    }

    fn has(&self, flag: &str) -> bool {
        self.flags.contains(&flag)
    }

    /// First argument, and the others joined (or stdin for "-").
    fn title_and_body(&self, what: &str) -> Result<(String, String), String> {
        let title = self.rest.first().filter(|t| !t.trim().is_empty());
        let title = title.ok_or(format!("a {what} is required\n\n{USAGE}"))?.clone();
        let mut body = self.rest[1..].join(" ");
        if body == "-" {
            body.clear();
            std::io::stdin().read_to_string(&mut body).map_err(|e| e.to_string())?;
        }
        Ok((title, body.trim().to_string()))
    }
}

fn notify(args: &[String]) -> Result<String, String> {
    let args = parse(args, &[("--tag", "tag"), ("-t", "tag")], &["--screenshot"])?;
    let (title, body) = args.title_and_body("title")?;
    send(json!({ "title": title, "body": body, "tag": args.value("tag"), "screenshot": args.has("--screenshot") }))
}

fn send_files(files: &[String]) -> Result<String, String> {
    if files.is_empty() {
        return Err("which file?".into());
    }
    let mut said = String::new();
    for f in files {
        // The agent runs in another folder.
        let path = std::path::absolute(f).map_err(|e| format!("{f}: {e}"))?;
        let name = path.file_name().ok_or(format!("{f} is not a file"))?.to_string_lossy().into_owned();
        said = send(json!({ "title": name, "file": path }))?;
    }
    Ok(said)
}

fn send(message: Value) -> Result<String, String> {
    let res = request("POST", "/api/notify", Some(&message))?;
    let v: Value = serde_json::from_str(&res).map_err(|_| format!("unexpected reply: {res}"))?;
    let n = v["delivered_to"].as_u64().unwrap_or(0);
    Ok(match n {
        0 => "Saved. No phone is listening right now; it will get it when the app reconnects.".into(),
        1 => "Sent to 1 phone.".into(),
        n => format!("Sent to {n} phones."),
    })
}

fn ask(args: &[String], confirm: bool) -> ExitCode {
    let question = || {
        let flags: &[&str] = if confirm { &[] } else { &["--text"] };
        let args = parse(args, &[("--option", "option"), ("-o", "option"), ("--timeout", "timeout")], flags)?;
        let (title, body) = args.title_and_body("question")?;
        let options: Vec<&str> = if confirm {
            vec!["Yes", "No"]
        } else {
            args.values.iter().filter(|(n, _)| *n == "option").map(|(_, v)| v.as_str()).collect()
        };
        let timeout = args.value("timeout").map(|t| seconds(t)).transpose()?;
        Ok(json!({ "title": title, "body": body, "options": options, "text": args.has("--text"), "timeout": timeout }))
    };
    match question().and_then(|q| answer(&q)) {
        Ok(Ok(a)) => {
            println!("{a}");
            if confirm && a != "Yes" { ExitCode::FAILURE } else { ExitCode::SUCCESS }
        }
        Ok(Err(_)) => {
            eprintln!("rw: nobody answered in time");
            ExitCode::from(2)
        }
        Err(e) => {
            eprintln!("rw: {e}");
            ExitCode::from(3)
        }
    }
}

/// The answer, or why there is none.
fn answer(question: &Value) -> Result<Result<String, String>, String> {
    let res = request("POST", "/api/ask", Some(question))?;
    let v: Value = serde_json::from_str(&res).map_err(|_| format!("unexpected reply: {res}"))?;
    Ok(v["answer"].as_str().map(String::from).ok_or_else(|| v["reason"].as_str().unwrap_or("").to_string()))
}

/// "90", "90s", "10m", "2h"
fn seconds(t: &str) -> Result<u64, String> {
    let (number, unit) = match t.find(|c: char| !c.is_ascii_digit()) {
        Some(i) => t.split_at(i),
        None => (t, "s"),
    };
    let factor = match unit {
        "s" => 1,
        "m" | "min" => 60,
        "h" => 3600,
        _ => return Err(format!("\"{t}\" is not a time; use something like 90s, 10m or 2h")),
    };
    number.parse::<u64>().map(|n| n * factor).map_err(|_| format!("\"{t}\" is not a time"))
}

fn connect(args: &[String], on: bool) -> Result<String, String> {
    if args.first().map(String::as_str) != Some("claude") {
        return Err(format!("connect what?\n\n{USAGE}"));
    }
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let path = claude_code::connect(on.then_some(&me))?;
    Ok(if on {
        format!(
            "Connected ({}).\nWhile nobody uses this computer, Claude Code asks for permission on your phone, and tells \
             you when it is finished. Sessions that are already open may need a restart.",
            path.display()
        )
    } else {
        "Disconnected.".into()
    })
}

/// Called by Claude Code. Whatever goes wrong here must not get in its way: no
/// output means that it asks in the terminal as usual.
fn hook() {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    let Ok(input) = serde_json::from_str::<Value>(&input) else { return };
    let ask = |title: &str, body: &str, options: &[String]| {
        let q = json!({ "title": title, "body": body, "options": options, "text": true, "timeout": 7000, "away_only": true });
        answer(&q).ok()?.ok()
    };
    match claude_code::understand(&input) {
        claude_code::Request::Nothing => {}
        claude_code::Request::Tell { title, body } => {
            let _ = send(json!({ "title": title, "body": body, "away_only": true }));
        }
        claude_code::Request::Permission { title, body } => {
            if let Some(a) = ask(&title, &body, &[claude_code::ALLOW.into(), claude_code::DENY.into()]) {
                println!("{}", claude_code::permission(&a));
            }
        }
        claude_code::Request::Questions(all) => {
            let given: Option<Vec<String>> = all.iter().map(|q| ask(&q.text, &q.body, &q.options)).collect();
            if let Some(given) = given {
                println!("{}", claude_code::answers(&input, &given));
            }
        }
    }
}

fn open_window() -> Result<String, String> {
    if request("POST", "/api/show", None).is_ok() {
        return Ok("Opened.".into());
    }
    let dir = std::env::current_exe().and_then(std::fs::canonicalize).map_err(|e| e.to_string())?;
    let names = ["remote-work", "Remote Work", "agent"].map(|n| format!("{n}{}", std::env::consts::EXE_SUFFIX));
    let program = names.iter().map(|n| dir.with_file_name(n)).find(|p| p.is_file());
    let program = program.ok_or("the Remote Work program is not next to rw; start it yourself")?;
    let quiet = std::process::Stdio::null;
    let started = std::process::Command::new(program).stdin(quiet()).stdout(quiet()).stderr(quiet()).spawn();
    started.map(|_| "Started.".into()).map_err(|e| e.to_string())
}

fn status() -> Result<String, String> {
    let res = request("GET", "/api/info", None)?;
    let v: Value = serde_json::from_str(&res).map_err(|_| format!("unexpected reply: {res}"))?;
    Ok(format!("Agent \"{}\" is running on port {}.", v["name"].as_str().unwrap_or("?"), port()))
}

fn usage() -> Result<String, String> {
    let res = request("GET", "/api/usage", None)?;
    let v: Value = serde_json::from_str(&res).map_err(|_| format!("unexpected reply: {res}"))?;
    let num = |v: &Value| v.as_u64().unwrap_or(0);
    let via = |v: &Value| if v["internet"] == true { "internet" } else { "local network" };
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

mod terminal {
    use std::process::ExitCode;

    use serde_json::{json, Value};

    use super::{local_api, request, USAGE};

    pub fn command(args: &[String]) -> ExitCode {
        let result = match args.first().map(String::as_str) {
            Some("--list" | "-l") => list(),
            Some("--join" | "-j") => join(args.get(1)).and_then(show),
            Some("--") => start(&args[1..]),
            Some(flag) if flag.starts_with('-') => Err(format!("unknown option {flag}\n\n{USAGE}")),
            _ => start(args),
        };
        match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("rw: {e}");
                ExitCode::FAILURE
            }
        }
    }

    fn all() -> Result<Vec<Value>, String> {
        let res = request("POST", "/api/terminal", Some(&json!({ "list": true })))?;
        serde_json::from_str(&res).map_err(|_| format!("unexpected reply: {res}"))
    }

    fn list() -> Result<(), String> {
        let all = all()?;
        if all.is_empty() {
            println!("No terminals are running. Start one with: rw term");
        }
        for t in all {
            println!("{:>3}  {}", t["id"], t["title"].as_str().unwrap_or("?"));
        }
        Ok(())
    }

    fn join(id: Option<&String>) -> Result<Value, String> {
        let id = match id {
            Some(id) => id.parse::<u32>().map_err(|_| format!("\"{id}\" is not a terminal number"))?,
            None => match &all()?[..] {
                [] => return Err("no terminals are running. Start one with: rw term".into()),
                [one] => one["id"].as_u64().unwrap_or(0) as u32,
                _ => {
                    list()?;
                    return Err("which one? rw term --join <number>".into());
                }
            },
        };
        Ok(json!({ "id": id }))
    }

    fn start(command: &[String]) -> Result<(), String> {
        show(json!({ "command": command, "dir": std::env::current_dir().ok() }))
    }

    /// Ctrl+] leaves the terminal and lets it run on.
    #[cfg(unix)]
    const LEAVE: u8 = 0x1d;

    #[cfg(not(unix))]
    fn show(_: Value) -> Result<(), String> {
        let _ = local_api::open;
        Err("not available on Windows yet. Start a terminal in the phone app instead.".into())
    }

    #[cfg(unix)]
    fn show(mut request: Value) -> Result<(), String> {
        use std::io::{Read, Write};
        use std::sync::{Arc, Mutex};

        if let Ok(id) = std::env::var("RW_TERMINAL") {
            return Err(format!("this already is terminal {id}; your phone can open it"));
        }
        let size = window_size().ok_or("this needs a terminal")?;
        request["cols"] = size.0.into();
        request["rows"] = size.1.into();
        let (status, first, mut from) = local_api::open("POST", "/api/terminal", &request.to_string(), true)?;
        if status != 101 {
            let mut reply = first;
            let _ = from.read_to_end(&mut reply);
            return Err(match status {
                404 => "the running agent is an older version. Restart Remote Work.".into(),
                _ => String::from_utf8_lossy(&reply).trim().to_string(),
            });
        }
        let raw = RawMode::start()?;
        let to = Arc::new(Mutex::new(from.try_clone().map_err(|e| e.to_string())?));

        let resizing = to.clone();
        std::thread::spawn(move || {
            let mut old = size;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(200));
                if let Some(new) = window_size().filter(|n| *n != old) {
                    old = new;
                    let msg = [&[1][..], &new.0.to_le_bytes(), &new.1.to_le_bytes()].concat();
                    if resizing.lock().unwrap().write_all(&msg).is_err() {
                        return;
                    }
                }
            }
        });
        let left = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let leaving = left.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = std::io::stdin().read(&mut buf) {
                let leave = buf[..n] == [LEAVE];
                let mut to = to.lock().unwrap();
                let msg = [&[0][..], &(n as u32).to_le_bytes(), &buf[..n]].concat();
                if leave || to.write_all(&msg).is_err() {
                    leaving.store(leave, std::sync::atomic::Ordering::Relaxed);
                    let _ = to.shutdown(std::net::Shutdown::Both);
                    return;
                }
            }
        });
        let mut out = std::io::stdout();
        let mut buf = [0u8; 16 * 1024];
        let _ = out.write_all(&first).and_then(|()| out.flush());
        while let Ok(n @ 1..) = from.read(&mut buf) {
            if out.write_all(&buf[..n]).and_then(|()| out.flush()).is_err() {
                break;
            }
        }
        drop(raw);
        if left.load(std::sync::atomic::Ordering::Relaxed) {
            println!("\r\nIt keeps running. Continue with: rw term --join");
        }
        Ok(())
    }

    #[cfg(unix)]
    fn window_size() -> Option<(u16, u16)> {
        let mut s: libc::winsize = unsafe { std::mem::zeroed() };
        let ok = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut s) } == 0;
        (ok && s.ws_col > 0).then_some((s.ws_col, s.ws_row))
    }

    /// Every key goes to the program in the terminal, also Ctrl+C.
    #[cfg(unix)]
    struct RawMode(libc::termios);

    #[cfg(unix)]
    impl RawMode {
        fn start() -> Result<Self, String> {
            unsafe {
                let mut old: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(libc::STDIN_FILENO, &mut old) != 0 {
                    return Err("this needs a terminal".into());
                }
                let mut raw = old;
                libc::cfmakeraw(&mut raw);
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &raw);
                Ok(Self(old))
            }
        }
    }

    #[cfg(unix)]
    impl Drop for RawMode {
        fn drop(&mut self) {
            // Programs that were left in the middle may have changed these:
            // full screen, mouse reports, pasting, hidden cursor, colors.
            print!("\x1b[?1049l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[?25h\x1b[0m");
            let _ = std::io::Write::flush(&mut std::io::stdout());
            unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let a = parse(&v(&["Which?", "-o", "A", "--option", "B", "more", "text"]), &[("-o", "o"), ("--option", "o")], &[]);
        let a = a.unwrap();
        assert_eq!(a.title_and_body("question").unwrap(), ("Which?".into(), "more text".into()));
        assert_eq!(a.values, [("o", "A".to_string()), ("o", "B".to_string())]);
        assert!(parse(&v(&["x", "--nope"]), &[], &[]).is_err() && parse(&v(&["-o"]), &[("-o", "o")], &[]).is_err());
        assert_eq!(parse(&v(&["--", "--x"]), &[], &[]).unwrap().rest, ["--x"]);
        assert_eq!(["90", "90s", "10m", "2h"].map(|t| seconds(t).unwrap()), [90, 90, 600, 7200]);
        assert!(seconds("soon").is_err() && seconds("").is_err());
    }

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
