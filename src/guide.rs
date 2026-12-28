//! The guide. The same files are the documentation of the project, so what an
//! agent reads here is what people read there.
pub struct Topic {
    pub name: &'static str,
    pub about: &'static str,
    pub text: &'static str,
}
pub const TOPICS: &[Topic] = &[
    Topic { name: "start", about: "How to work: the loop from idea to finished sound", text: include_str!("../docs/start.md") },
    Topic { name: "sessions", about: "The session format: tracks, notes, chords, rhythms, clips, buses, master", text: include_str!("../docs/sessions.md") },
    Topic { name: "mixing", about: "Levels, space and tone that work, with ready chains and numbers to aim for", text: include_str!("../docs/mixing.md") },
    Topic { name: "audition", about: "Finding out what is wrong with a mix, and repairing it", text: include_str!("../docs/audition.md") },
    Topic { name: "files", about: "Single files: measure, repair, effects, mastering, formats, video", text: include_str!("../docs/files.md") },
    Topic { name: "recording", about: "Recording a person with the only window there is", text: include_str!("../docs/recording.md") },
    Topic { name: "problems", about: "Every error code and what to do", text: include_str!("../docs/problems.md") },
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cli, clock::Clock, fx, param::Values, session, tools};
    use serde_json::{Value, json};
    /// Code blocks of one kind.
    fn blocks<'a>(text: &'a str, kind: &str) -> Vec<&'a str> {
        text.split("```").skip(1).step_by(2).filter_map(|b| b.strip_prefix(kind)?.strip_prefix('\n')).collect()
    }
    /// Words of a command line as a shell would split them.
    fn split(line: &str) -> Vec<String> {
        let (mut out, mut word, mut quote) = (Vec::new(), None::<String>, None::<char>);
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            match (quote, c) {
                (Some(q), c) if c == q => quote = None,
                (Some('"'), '\\') => word.get_or_insert_default().extend(chars.next()),
                (Some(_), c) => word.get_or_insert_default().push(c),
                (None, '"' | '\'') => {
                    quote = Some(c);
                    word.get_or_insert_default();
                }
                (None, c) if c.is_whitespace() => out.extend(word.take()),
                (None, c) => word.get_or_insert_default().push(c),
            }
        }
        out.extend(word);
        out
    }
    fn try_line(line: &str) {
        let words = split(line);
        assert_eq!(words[0], "soundcli", "{line}");
        if ["guide", "help", "tools", "mcp", "recorder", "version"].contains(&words[1].as_str()) && words.len() < 4 {
            return;
        }
        let (tool, args) = cli::parse(&words[1..]).unwrap_or_else(|e| panic!("{line}: {e:#}"));
        let v = Values::read(tool.name, tool.params, &args, &[], &Clock::plain()).unwrap_or_else(|e| panic!("{line}: {e:#}"));
        assert!(tool.needs.iter().all(|n| v.given(n)), "{line} lacks a setting");
        if args.contains_key("fx") {
            fx::parse(&args["fx"], &Clock::steady(120.)).unwrap_or_else(|e| panic!("{line}: {e:#}"));
        }
    }
    #[test]
    fn every_example_is_right() {
        for t in TOPICS.iter().map(|t| t.text).chain([include_str!("../README.md"), include_str!("../AGENTS.md")]) {
            blocks(t, "sh").iter().flat_map(|b| b.lines()).filter(|l| l.starts_with("soundcli ")).for_each(try_line);
            for b in blocks(t, "json") {
                let v: Value = serde_json::from_str(b).unwrap_or_else(|e| panic!("{e} in {b}"));
                // A track, a part or a whole session.
                let whole = if v["soundcli"].is_string() {
                    v
                } else if v["mcpServers"].is_object() || v["error"].is_object() {
                    continue;
                } else {
                    let track = if v["name"].is_string() { v } else { json!({"name": "T", "instrument": "piano", "parts": [v]}) };
                    json!({"soundcli": session::SCHEMA, "tempo": 120, "key": "A minor", "tracks": [track], "buses": [{"name": "Room"}]})
                };
                session::Song::read(&whole).unwrap_or_else(|e| panic!("{e:#} in {b}"));
            }
        }
        tools::all().iter().for_each(|t| try_line(t.example));
    }
    #[test]
    fn nothing_is_left_out() {
        let (readme, problems) = (include_str!("../README.md"), include_str!("../docs/problems.md"));
        for t in tools::all() {
            assert!(readme.contains(&format!("`{}`", t.name)), "The README does not name {}", t.name);
        }
        for k in crate::audition::issues::KINDS {
            let audition = include_str!("../docs/audition.md");
            assert!(audition.split(|c: char| !c.is_alphanumeric() && c != '-').any(|w| w == k.0), "The guide does not name {}", k.0);
        }
        // Codes as they are written in the source.
        let mut folders = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
        while let Some(d) = folders.pop() {
            for e in std::fs::read_dir(d).unwrap().map(|e| e.unwrap().path()) {
                if e.is_dir() {
                    folders.push(e);
                } else {
                    let text = std::fs::read_to_string(&e).unwrap();
                    for c in text.split("problem(").skip(1).filter_map(|t| t.trim_start().strip_prefix('"')?.split_once('"')) {
                        let code = c.0.chars().all(|c| c.is_ascii_lowercase() || c == '-');
                        assert!(!code || problems.contains(&format!("`{}`", c.0)), "The guide does not explain {} of {}", c.0, e.display());
                    }
                }
            }
        }
    }
    #[test]
    fn templates_are_right() {
        for t in [include_str!("../examples/song.json"), include_str!("../examples/beat.json")] {
            let s = session::Song::read(&serde_json::from_str(t).unwrap()).unwrap();
            assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        }
        session::Song::read(&serde_json::from_str(include_str!("../examples/podcast.json")).unwrap()).unwrap();
    }
}
