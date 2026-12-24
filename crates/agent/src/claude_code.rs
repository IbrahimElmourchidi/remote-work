//! Lets Claude Code reach the phone: its questions and permission requests
//! while nobody is at the computer, and a message when it is finished. Shared by
//! `rw` and the agent's window.
//!
//! Claude Code runs a command ("hook") when these things happen and reads the
//! decision from what it prints: <https://code.claude.com/docs/en/hooks>.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

/// (event, only for this tool, seconds to wait at most)
const HOOKS: [(&str, &str, u64); 3] =
    [("PermissionRequest", "", 7200), ("PreToolUse", "AskUserQuestion", 7200), ("Stop", "", 20)];

/// Recognizes our own entries, also those of an older version elsewhere.
const MARK: &str = "hook claude";

pub fn settings_path() -> Option<PathBuf> {
    let dir = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from);
    Some(dir.or_else(|| Some(dirs::home_dir()?.join(".claude")))?.join("settings.json"))
}

fn read(path: &Path) -> Result<Value, String> {
    match std::fs::read_to_string(path) {
        Ok(s) if s.trim().is_empty() => Ok(json!({})),
        Ok(s) => serde_json::from_str(&s).map_err(|e| format!("{} can't be read: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn is_ours(group: &Value) -> bool {
    let commands = group["hooks"].as_array().into_iter().flatten();
    commands.filter_map(|h| h["command"].as_str()).any(|c| c.ends_with(MARK))
}

#[allow(dead_code)] // `rw` does not ask
pub fn connected() -> bool {
    let Some(settings) = settings_path().and_then(|p| read(&p).ok()) else { return false };
    HOOKS.iter().all(|(event, ..)| settings["hooks"][event].as_array().is_some_and(|g| g.iter().any(is_ours)))
}

/// Whether Claude Code is used on this computer.
#[allow(dead_code)]
pub fn found() -> bool {
    settings_path().and_then(|p| Some(p.parent()?.is_dir())).unwrap_or(false)
}

/// Adds or removes our entries and leaves everything else as it is.
pub fn set(settings: &mut Value, rw: Option<&str>) -> Result<(), String> {
    let root = settings.as_object_mut().ok_or("the settings are not a JSON object")?;
    let hooks = root.entry("hooks").or_insert_with(|| json!({}));
    let hooks = hooks.as_object_mut().ok_or("\"hooks\" in the settings is not a JSON object")?;
    for (event, tool, seconds) in HOOKS {
        let mut groups = match hooks.shift_remove(event) {
            Some(Value::Array(a)) => a,
            None => Vec::new(),
            Some(_) => return Err(format!("\"{event}\" in the settings is not a list")),
        };
        groups.retain(|g| !is_ours(g));
        if let Some(rw) = rw {
            let hook = json!({ "type": "command", "command": format!("\"{rw}\" {MARK}"), "timeout": seconds });
            let mut group = Map::new();
            if !tool.is_empty() {
                group.insert("matcher".into(), tool.into());
            }
            group.insert("hooks".into(), json!([hook]));
            groups.push(group.into());
        }
        if !groups.is_empty() {
            hooks.insert(event.into(), groups.into());
        }
    }
    if hooks.is_empty() {
        root.shift_remove("hooks");
    }
    Ok(())
}

/// `rw`: the command to call, or `None` to disconnect.
pub fn connect(rw: Option<&Path>) -> Result<PathBuf, String> {
    let path = settings_path().ok_or("no home folder")?;
    // Dotfile managers link this file to somewhere else: write there.
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    let old = read(&path)?;
    let mut new = old.clone();
    // Claude Code runs hooks in a Unix shell on Windows too.
    let rw = rw.map(|p| p.display().to_string().replace('\\', "/"));
    set(&mut new, rw.as_deref())?;
    if new == old {
        return Ok(path);
    }
    let save = || {
        std::fs::create_dir_all(path.parent().ok_or(std::io::ErrorKind::NotFound)?)?;
        if path.exists() {
            std::fs::copy(&path, path.with_extension("json.before-remote-work"))?;
        }
        let part = path.with_extension("json.part");
        std::fs::write(&part, serde_json::to_string_pretty(&new)? + "\n")?;
        std::fs::rename(&part, &path)
    };
    save().map_err(|e: std::io::Error| format!("could not save {}: {e}", path.display()))?;
    Ok(path)
}

/// What a hook wants from the phone.
#[derive(Debug, PartialEq)]
#[allow(dead_code)] // the agent only connects
pub enum Request {
    Nothing,
    Tell { title: String, body: String },
    /// Title, details. Allow, deny, or say what to do instead.
    Permission { title: String, body: String },
    Questions(Vec<Question>),
}

#[derive(Debug, PartialEq)]
#[allow(dead_code)]
pub struct Question {
    pub text: String,
    pub body: String,
    pub options: Vec<String>,
}

#[allow(dead_code)]
pub fn understand(input: &Value) -> Request {
    let text = |v: &Value| v.as_str().unwrap_or("").trim().to_string();
    let project = Path::new(input["cwd"].as_str().unwrap_or("")).file_name().map(|n| n.to_string_lossy().into_owned());
    let place = project.map(|p| format!(" · {p}")).unwrap_or_default();
    let (tool, args) = (text(&input["tool_name"]), &input["tool_input"]);
    match input["hook_event_name"].as_str() {
        Some("Stop") if input["stop_hook_active"] != true => {
            Request::Tell { title: format!("Claude finished{place}"), body: text(&input["last_assistant_message"]) }
        }
        // Asked through the other hook, with its options.
        Some("PermissionRequest") if tool == "AskUserQuestion" => Request::Nothing,
        Some("PermissionRequest") => {
            let (what, detail) = match tool.as_str() {
                "Bash" => ("run a command".to_string(), text(&args["command"])),
                "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => ("change a file".into(), text(&args["file_path"])),
                "Read" => ("read a file".into(), text(&args["file_path"])),
                "WebFetch" => ("open a page".into(), text(&args["url"])),
                "WebSearch" => ("search the web".into(), text(&args["query"])),
                "ExitPlanMode" => ("start with this plan".into(), text(&args["plan"])),
                _ => (format!("use {tool}"), serde_json::to_string_pretty(args).unwrap_or_default()),
            };
            let why = text(&args["description"]);
            let body = [detail, why].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n\n");
            Request::Permission { title: format!("Claude wants to {what}{place}"), body }
        }
        Some("PreToolUse") if tool == "AskUserQuestion" => {
            let all = args["questions"].as_array().cloned().unwrap_or_default();
            // Several answers to one question don't fit on buttons.
            if all.is_empty() || all.iter().any(|q| q["multiSelect"] == true || q["question"].as_str().is_none()) {
                return Request::Nothing;
            }
            let question = |q: &Value| {
                let options = q["options"].as_array().cloned().unwrap_or_default();
                let describe = |o: &Value| {
                    let (label, more) = (text(&o["label"]), text(&o["description"]));
                    if more.is_empty() { format!("• {label}") } else { format!("• {label}: {more}") }
                };
                Question {
                    text: text(&q["question"]),
                    body: options.iter().map(describe).collect::<Vec<_>>().join("\n"),
                    options: options.iter().map(|o| text(&o["label"])).collect(),
                }
            };
            Request::Questions(all.iter().map(question).collect())
        }
        _ => Request::Nothing,
    }
}

#[allow(dead_code)]
pub const ALLOW: &str = "Allow";
#[allow(dead_code)]
pub const DENY: &str = "Deny";

/// What to print for the answer to a permission request.
#[allow(dead_code)]
pub fn permission(answer: &str) -> Value {
    let decision = match answer {
        ALLOW => json!({ "behavior": "allow" }),
        DENY => json!({ "behavior": "deny", "message": "The user denied this from their phone." }),
        other => json!({ "behavior": "deny", "message": format!("The user answered from their phone: {other}") }),
    };
    json!({ "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": decision } })
}

/// What to print when all questions are answered, in the same order.
#[allow(dead_code)]
pub fn answers(input: &Value, given: &[String]) -> Value {
    let questions = &input["tool_input"]["questions"];
    let texts = questions.as_array().into_iter().flatten().filter_map(|q| q["question"].as_str());
    let answers: Map<String, Value> = texts.zip(given).map(|(q, a)| (q.to_string(), a.clone().into())).collect();
    let updated = json!({ "questions": questions, "answers": answers });
    json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "allow", "updatedInput": updated } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_settings_stay_untouched() {
        let before = json!({
            "model": "opus",
            "hooks": {
                "Stop": [{ "hooks": [{ "type": "command", "command": "say done" }] }],
                "SessionStart": [{ "hooks": [] }]
            },
            "env": { "A": "1" }
        });
        let mut s = before.clone();
        set(&mut s, Some("/old/rw")).unwrap();
        set(&mut s, Some("/opt/my app/rw")).unwrap();
        assert_eq!(s["hooks"]["Stop"].as_array().unwrap().len(), 2, "ours is there once");
        assert_eq!(s["hooks"]["Stop"][1]["hooks"][0]["command"], "\"/opt/my app/rw\" hook claude");
        assert_eq!(s["hooks"]["PreToolUse"][0]["matcher"], "AskUserQuestion");
        assert_eq!(s.as_object().unwrap().keys().collect::<Vec<_>>(), ["model", "hooks", "env"]);
        set(&mut s, None).unwrap();
        assert_eq!(s, before);

        let mut empty = json!({});
        set(&mut empty, Some("rw")).unwrap();
        set(&mut empty, None).unwrap();
        assert_eq!(empty, json!({}));
        assert!(set(&mut json!({ "hooks": { "Stop": 1 } }), Some("rw")).is_err());
    }

    #[test]
    fn understands_what_claude_wants() {
        let bash = json!({ "hook_event_name": "PermissionRequest", "cwd": "/home/me/shop", "tool_name": "Bash",
            "tool_input": { "command": "rm -rf dist", "description": "Remove the build" } });
        assert_eq!(
            understand(&bash),
            Request::Permission {
                title: "Claude wants to run a command · shop".into(),
                body: "rm -rf dist\n\nRemove the build".into()
            }
        );
        assert_eq!(permission(ALLOW)["hookSpecificOutput"]["decision"]["behavior"], "allow");
        let other = permission("use git clean")["hookSpecificOutput"]["decision"].clone();
        assert!(other["behavior"] == "deny" && other["message"].as_str().unwrap().ends_with("use git clean"));

        let ask = json!({ "hook_event_name": "PreToolUse", "tool_name": "AskUserQuestion", "tool_input": { "questions": [
            { "question": "Which color?", "options": [{ "label": "Red", "description": "Warm" }, { "label": "Blue" }] }
        ] } });
        let Request::Questions(q) = understand(&ask) else { panic!() };
        assert_eq!((q[0].text.as_str(), q[0].options.len()), ("Which color?", 2));
        let out = answers(&ask, &["Blue".into()]);
        assert_eq!(out["hookSpecificOutput"]["updatedInput"]["answers"], json!({ "Which color?": "Blue" }));

        assert_eq!(understand(&json!({ "hook_event_name": "Stop", "stop_hook_active": true })), Request::Nothing);
        assert_eq!(understand(&json!({})), Request::Nothing);
    }
}
