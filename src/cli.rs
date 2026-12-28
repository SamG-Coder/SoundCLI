//! The command line: `soundcli TOOL ...` in, one JSON object out. Answers go to
//! standard output, mistakes and progress to standard error.
use crate::{explain, files, mcp, param::Kind, problem, progress, record, tools};
use anyhow::{Result, ensure};
use serde_json::{Map, Value, json};
use std::io::{IsTerminal, Read};

/// Words that act on the program instead of naming a tool.
const USAGE: &str = "soundCLI, a sound studio that programs can use

  soundcli TOOL [values] [--setting value] [setting=value] ['{\"json\": ...}'] [@file.json] [-]

  soundcli help            all tools, one line each
  soundcli help TOOL       settings, ranges, defaults and an example
  soundcli guide           how to work with it, by topic
  soundcli tools           every tool as JSON Schema
  soundcli mcp             serve the same tools over the Model Context Protocol
  soundcli recorder        open the recorder, the only window

  --root FOLDER            project folder (or SOUNDCLI_ROOT)
  --strict                 limit direct file inputs to project and host-approved folders
  --pretty, --compact      layout of the JSON answer
  --quiet                  no progress on standard error

Answers are JSON on standard output. Mistakes are JSON on standard error with
exit code 1 and a hint. Existing files are never replaced.";

#[derive(Debug, Default, PartialEq)]
pub struct Request {
    pub words: Vec<String>,
    pub args: Map<String, Value>,
    pub root: Option<String>,
    pub pretty: Option<bool>,
    pub quiet: bool,
    pub help: bool,
}
/// A value typed on the command line: JSON where it is valid, else text.
fn value(text: &str) -> Result<Value> {
    if let Some(name) = text.strip_prefix('@').filter(|n| std::path::Path::new(n).is_file()) {
        let t = std::fs::read_to_string(name)?;
        return Ok(serde_json::from_str(t.trim_start_matches('\u{feff}')).unwrap_or_else(|_| json!(t.trim())));
    }
    Ok(serde_json::from_str(text).unwrap_or_else(|_| json!(text)))
}
fn object(text: &str, from: &str) -> Result<Map<String, Value>> {
    match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(Value::Object(o)) => Ok(o),
        Ok(_) => Err(problem("bad-json", format!("{from} is not a JSON object"), "Write {\"setting\": value}")),
        Err(e) => Err(problem(
            "bad-json",
            format!("{from} is not valid JSON: {e}"),
            "PowerShell drops double quotes in arguments. Use @file.json, - for standard input, or setting=value",
        )),
    }
}
/// Split the arguments. `flags` tells whether a setting stands alone.
pub fn read(list: &[String], flag: &dyn Fn(&[String], &str) -> bool, stdin: &mut dyn Read) -> Result<Request> {
    let mut r = Request::default();
    let mut it = list.iter().peekable();
    let mut only_words = false;
    while let Some(a) = it.next() {
        if only_words {
            r.words.push(a.clone());
        } else if a == "--" {
            only_words = true;
        } else if a == "-" {
            let mut t = String::new();
            stdin.read_to_string(&mut t)?;
            r.args.extend(object(&t, "Standard input")?);
        } else if a == "-h" || a == "--help" {
            r.help = true;
        } else if a == "--strict" {
            continue;
        } else if a == "--quiet" || a == "-q" {
            r.quiet = true;
        } else if a == "--pretty" || a == "--compact" {
            r.pretty = Some(a == "--pretty");
        } else if let Some(k) = a.strip_prefix("--") {
            let (k, own) = k.split_once('=').map_or((k, None), |(k, v)| (k, Some(v)));
            ensure!(!k.is_empty(), problem("bad-arguments", format!("{a} is not a setting"), "Write --setting value"));
            let k = k.replace('_', "-");
            let v = match own {
                Some(v) => value(v)?,
                None if flag(&r.words, &k) => match it.peek().map(|n| n.as_str()) {
                    Some(n @ ("true" | "false" | "yes" | "no" | "on" | "off")) => {
                        it.next();
                        json!(matches!(n, "true" | "yes" | "on"))
                    }
                    _ => json!(true),
                },
                None => match it.next_if(|n| !n.starts_with("--")) {
                    Some(v) => value(v)?,
                    None if k.starts_with("no-") => {
                        r.args.insert(k[3..].to_owned(), json!(false));
                        continue;
                    }
                    None => json!(true),
                },
            };
            if k == "root" {
                r.root = Some(v.as_str().map_or_else(|| v.to_string(), str::to_owned));
                continue;
            }
            add(&mut r.args, k, v);
        } else if let Some(name) = a.strip_prefix('@').filter(|n| n.ends_with(".json")) {
            let t = std::fs::read_to_string(name).map_err(|e| problem("no-file", format!("{name} cannot be read: {e}"), ""))?;
            r.args.extend(object(&t, name)?);
        } else if a.trim_start().starts_with('{')
            && !r.words.is_empty()
            && serde_json::from_str::<Map<String, Value>>(a).is_ok_and(|o| r.args.is_empty() && o.keys().all(|k| !k.is_empty()))
            && r.words.len() == 1
        {
            r.args.extend(object(a, "The argument")?);
        } else if let Some((k, v)) =
            a.split_once('=').filter(|(k, _)| !r.words.is_empty() && !k.is_empty() && k.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
        {
            add(&mut r.args, k.to_owned(), value(v)?);
        } else {
            r.words.push(a.clone());
        }
    }
    Ok(r)
}
/// The same setting twice makes a list.
fn add(o: &mut Map<String, Value>, k: String, v: Value) {
    match o.get_mut(&k) {
        Some(Value::Array(l)) => l.push(v),
        Some(old) => *old = json!([old.clone(), v]),
        None => {
            o.insert(k, v);
        }
    }
}
/// The tool named by the first words: "session new" and "session-new" are
/// session_new.
fn tool(words: &[String]) -> Result<(&'static tools::Tool, usize)> {
    if words.len() > 1
        && let Ok(t) = tools::find(&format!("{}_{}", words[0], words[1]))
    {
        return Ok((t, 2));
    }
    Ok((tools::find(&words[0])?, 1))
}
/// Give the words without a name to the settings that take them.
pub fn assign(t: &tools::Tool, words: &[String], args: &mut Map<String, Value>) -> Result<()> {
    let mut open = t.plain.iter().filter(|p| !args.contains_key(**p)).copied().collect::<Vec<_>>().into_iter();
    let mut rest = words;
    while !rest.is_empty() {
        let Some(name) = open.next() else {
            return Err(problem(
                "bad-arguments",
                format!("{} does not know what to do with {}", t.name, rest[0]),
                format!("Write settings as --name value. Example: {}", t.example),
            ));
        };
        let kind = t.params.iter().find(|p| p.name == name).map(|p| p.kind);
        let many = matches!(kind, Some(Kind::List)) || name == "ops";
        if many && open.len() == 0 {
            args.insert(name.into(), json!(rest));
            return Ok(());
        }
        args.insert(name.into(), if matches!(kind, Some(Kind::Data)) { value(&rest[0])? } else { json!(rest[0]) });
        rest = &rest[1..];
    }
    Ok(())
}
/// Tool and settings of a command line, without running it.
pub fn parse(list: &[String]) -> Result<(&'static tools::Tool, Map<String, Value>)> {
    let mut r = read(list, &is_flag, &mut std::io::empty())?;
    let (t, used) = tool(&r.words)?;
    assign(t, &r.words[used..], &mut r.args)?;
    Ok((t, r.args))
}
fn overview() -> String {
    let mut out = String::from("Tools\n\n");
    for t in tools::all() {
        let first = t.about.split(". ").next().unwrap_or(t.about).trim_end_matches('.');
        out.push_str(&format!("  {:<18} {first}\n", t.name));
    }
    out + "\nsoundcli help TOOL shows the settings, soundcli guide explains how to work"
}
fn is_flag(words: &[String], name: &str) -> bool {
    !words.is_empty() && tool(words).is_ok_and(|(t, _)| t.params.iter().any(|p| p.name == name && matches!(p.kind, Kind::Flag(_))))
}
/// Run the program. Returns the exit code.
pub fn main(list: Vec<String>) -> i32 {
    if let Some(code) = record::helper(&list) {
        return code;
    }
    if list.iter().take_while(|a| a.as_str() != "--").any(|a| a == "--strict") {
        files::enable_strict();
    }
    if files::strict() && list.iter().any(|a| a.starts_with('@') || a.contains("=@")) {
        return fail(&problem("outside", "Argument files are disabled in strict mode", "Pass JSON directly or on standard input"));
    }
    let r = match read(&list, &is_flag, &mut std::io::stdin()) {
        Ok(r) => r,
        Err(e) => return fail(&e),
    };
    match run(r) {
        Ok(code) => code,
        Err(e) => fail(&e),
    }
}
fn fail(e: &anyhow::Error) -> i32 {
    let o = explain(e);
    eprintln!("{}", if std::io::stderr().is_terminal() { serde_json::to_string_pretty(&o).unwrap_or_default() } else { o.to_string() });
    1
}
fn say(text: &str) {
    use std::io::Write;
    // A closed pipe, as after `| head`, is not a mistake.
    let _ = writeln!(std::io::stdout(), "{text}");
}
fn run(mut r: Request) -> Result<i32> {
    let show =
        |v: &Value| say(&if r.pretty.unwrap_or_else(|| std::io::stdout().is_terminal()) { serde_json::to_string_pretty(v).unwrap_or_default() } else { v.to_string() });
    let first = r.words.first().map(String::as_str);
    match first {
        None if r.args.contains_key("version") => {
            say(&format!("soundcli {}", env!("CARGO_PKG_VERSION")));
            return Ok(0);
        }
        None => {
            say(USAGE);
            return Ok(0);
        }
        Some("help") => {
            match r.words.get(1..).filter(|w| !w.is_empty()) {
                Some(w) => show(&tools::help(tool(w)?.0)),
                None => say(&overview()),
            }
            return Ok(0);
        }
        Some("version") => {
            say(&format!("soundcli {}", env!("CARGO_PKG_VERSION")));
            return Ok(0);
        }
        Some("tools") => {
            show(&mcp::list());
            return Ok(0);
        }
        _ => {}
    }
    files::enter(r.root.as_deref())?;
    if first == Some("mcp") {
        ensure!(r.args.is_empty() && r.words.len() == 1, problem("bad-arguments", "Unknown MCP options", "Use soundcli mcp --root FOLDER --strict"));
        return mcp::serve().map(|_| 0);
    }
    if first == Some("recorder") {
        r.words = vec!["record".into(), "open".into()];
    }
    let (t, used) = tool(&r.words)?;
    if r.help {
        show(&tools::help(t));
        return Ok(0);
    }
    assign(t, &r.words[used..], &mut r.args)?;
    if !r.quiet && std::io::stderr().is_terminal() {
        progress::listen(Some(Box::new(|share, text| {
            eprint!("\r{:>4.0}%  {:<60}{}", share * 100., text.chars().take(60).collect::<String>(), if share >= 1. { "\n" } else { "" })
        })));
    }
    let answer = tools::call(t.name, &Value::Object(std::mem::take(&mut r.args)))?;
    match answer["text"].as_str().filter(|_| t.name == "guide" && r.pretty.is_none()) {
        Some(text) => say(text.trim_end()),
        None => show(&answer),
    }
    // Some calls of a batch may have failed although it answered.
    Ok((answer["failed"].as_u64() > Some(0)) as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ask(line: &[&str], stdin: &str) -> Result<(&'static str, Value)> {
        let list: Vec<String> = line.iter().map(|s| s.to_string()).collect();
        let mut r = read(&list, &is_flag, &mut stdin.as_bytes())?;
        let (t, used) = tool(&r.words)?;
        assign(t, &r.words[used..], &mut r.args)?;
        Ok((t.name, Value::Object(r.args)))
    }
    #[test]
    fn many_ways_to_say_the_same() -> Result<()> {
        let want = ("process", json!({"fx": "high-pass freq=80 | compressor", "bits": 16, "files": ["a b.wav", "c.wav"]}));
        for (line, stdin) in [
            (vec!["process", "a b.wav", "c.wav", "--fx", "high-pass freq=80 | compressor", "--bits", "16"], ""),
            (vec!["process", "fx=high-pass freq=80 | compressor", "bits=16", "a b.wav", "c.wav"], ""),
            (vec!["process", "a b.wav", "c.wav", "-"], r#"{"fx": "high-pass freq=80 | compressor", "bits": 16}"#),
            (vec!["process", r#"{"fx": "high-pass freq=80 | compressor", "bits": 16, "files": ["a b.wav", "c.wav"]}"#], ""),
        ] {
            assert_eq!(ask(&line, stdin)?, want, "{line:?}");
        }
        assert_eq!(
            ask(&["session", "edit", "my-song", "tracks.Bass.gain = -4", "remove tracks.Pad", "--check"], "")?,
            ("session_edit", json!({"check": true, "session": "my-song", "ops": ["tracks.Bass.gain = -4", "remove tracks.Pad"]}))
        );
        assert_eq!(
            ask(&["session-render", "--stems", "x", "--only", "Bass", "--only", "Kick"], "")?,
            ("session_render", json!({"stems": true, "only": ["Bass", "Kick"], "session": "x"}))
        );
        assert_eq!(ask(&["master", "m.wav", "--loudness", "-14"], "")?, ("master", json!({"loudness": -14, "files": ["m.wav"]})));
        assert_eq!(ask(&["process", "a.wav", "--no-tail", "--fx=lofi"], "")?.1, json!({"tail": false, "fx": "lofi", "files": ["a.wav"]}));
        Ok(())
    }
    #[test]
    fn slips_are_explained() {
        let say = |l: &[&str]| format!("{}", ask(l, "").unwrap_err());
        assert!(say(&["sesion_new"]).contains("Did you mean session_new"));
        assert!(say(&["doctor", "what"]).contains("does not know what to do with what"));
        assert!(say(&["process", "@missing.json"]).contains("cannot be read"));
    }
}
