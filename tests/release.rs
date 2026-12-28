//! Public CLI contract. All fixtures are generated locally.
use anyhow::Result;
use serde_json::Value;
use std::{fs, process::Command};

fn cli() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_soundcli"));
    c.env_remove("SOUNDCLI_ROOT").env_remove("SOUNDCLI_INPUT_DIRS").env_remove("SOUNDCLI_STRICT");
    c
}

#[test]
fn strict_roots_allow_only_selected_inputs() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let project = tmp.path().join("project");
    fs::create_dir(&project)?;
    let file = tmp.path().join("test.wav");
    soundcli::wav::write(&file, &[[0.1, 0.1]; 4800], 48000, 2, soundcli::wav::Width::Float)?;
    let run = || {
        let mut c = cli();
        c.current_dir(&project).args(["listen", "--strict"]).arg(&file);
        c
    };
    let denied = run().output()?;
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("outside"));
    assert!(run().env("SOUNDCLI_INPUT_DIRS", tmp.path()).output()?.status.success());
    fs::copy(&file, project.join("local.wav"))?;
    assert!(cli().current_dir(&project).args(["listen", "local.wav", "--strict"]).output()?.status.success());
    Ok(())
}

#[test]
fn strict_audition_includes_codec_probe() -> Result<()> {
    let project = tempfile::tempdir()?;
    let command = |args: &[&str]| -> Result<()> {
        let out = cli().current_dir(project.path()).arg("--strict").args(args).output()?;
        assert!(out.status.success(), "{args:?} {}", String::from_utf8_lossy(&out.stderr));
        Ok(())
    };
    command(&["session_new", "demo", "beat"])?;
    command(&["audition", "demo"])?;
    command(&["audition_sheet", "--sheet", "song-map"])
}

#[test]
fn mcp_refuses_live_capture_by_default() -> Result<()> {
    use std::io::Write;
    use std::process::Stdio;
    let root = tempfile::tempdir()?;
    let mut child =
        cli().arg("mcp").current_dir(root.path()).env_remove("SOUNDCLI_MCP_MIC").env_remove("SOUNDCLI_HEADLESS").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    child.stdin.take().unwrap().write_all(
        br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"record_start","arguments":{}}}
"#,
    )?;
    let result = child.wait_with_output()?;
    let out = String::from_utf8(result.stdout)?;
    assert!(result.status.success() && out.contains("mic-permission"), "{out}");
    assert!(!root.path().join("takes").exists());
    Ok(())
}

#[test]
fn annotations_match_permissions() {
    let tools = soundcli::mcp::list();
    let by_name = |name: &str| tools.as_array().unwrap().iter().find(|v| v["name"] == name).unwrap();
    assert_eq!(by_name("doctor")["annotations"]["readOnlyHint"], true);
    assert!(by_name("doctor")["inputSchema"]["properties"]["clear-cache"].is_null());
    for name in ["cache_clear", "batch"] {
        assert_eq!(by_name(name)["annotations"]["readOnlyHint"], false);
        assert_eq!(by_name(name)["annotations"]["destructiveHint"], true);
    }
    let listing = cli().arg("tools").output().unwrap();
    let published: Value = serde_json::from_slice(&listing.stdout).unwrap();
    assert_eq!(tools, published);
}

#[test]
fn cache_clear_is_explicit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cache = dir.path().join(".soundcli/cache");
    fs::create_dir_all(&cache)?;
    let file = cache.join("test.json");
    fs::write(&file, "{}")?;
    let checked = cli().current_dir(dir.path()).arg("doctor").output()?;
    assert!(checked.status.success() && file.is_file());
    assert!(cli().current_dir(dir.path()).arg("cache_clear").output()?.status.success());
    assert!(!file.exists());
    Ok(())
}
