//! The same tools over the Model Context Protocol: one JSON-RPC message per
//! line on standard input and output, for one local client.
use crate::{explain, files, guide, progress, tools};
use anyhow::{Result, anyhow};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    fs::File,
    io::{self, BufRead, Read, Write},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};

const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const INSTRUCTIONS: &str = "A sound studio. Compose, arrange, mix, master, repair and measure sound, all by numbers. Read the resource guide://start or call guide once before the first production. Files are written inside the project folder and never replace existing ones. Results name files by path. Fix what warnings and issues report, then measure again. Levels are LUFS and dBTP, times are seconds or bars such as \"9.3\".";
const MAX_LINE: u64 = 4 * 1024 * 1024;
const MAX_ATTACHMENT: u64 = 8 * 1024 * 1024;

/// Pictures and short sounds travel with the answer. Only what the program
/// itself has written is sent, and larger files stay reachable by their path.
fn read_preview(path: &str) -> Option<Vec<u8>> {
    let root = Path::new(".").canonicalize().ok()?;
    let file = Path::new(path).canonicalize().ok()?;
    if !file.is_file() || ![files::HOME, files::OUT].iter().any(|d| file.starts_with(root.join(d))) {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(file).ok()?.take(MAX_ATTACHMENT + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_ATTACHMENT).then_some(bytes)
}

fn inline_audio(bytes: &[u8]) -> Option<Value> {
    if !bytes.starts_with(b"RIFF") || bytes.get(8..12)? != b"WAVE" {
        return None;
    }
    Some(json!({"type": "audio", "mimeType":"audio/wav", "data": STANDARD.encode(bytes)}))
}

fn inline_image(bytes: &[u8]) -> Option<Value> {
    let mime = if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else {
        return None;
    };
    Some(json!({"type": "image", "mimeType": mime, "data": STANDARD.encode(bytes)}))
}

fn tool_result(outcome: Result<Value>, version: &str) -> Value {
    match outcome {
        Ok(value) => {
            // Some calls of a batch may have failed although it answered.
            let mut result = json!({"isError": value["failed"].as_u64() > Some(0)});
            let mut content = vec![json!({"type":"text", "text":value.to_string()})];
            let named = |key: &str| value[key].as_str().and_then(read_preview);
            content.extend(named("picture").or_else(|| named("review")).and_then(|b| inline_image(&b)));
            if version >= "2025-03-26" {
                content.extend(named("clip").and_then(|b| inline_audio(&b)));
            }
            result["content"] = Value::Array(content);
            if version >= "2025-06-18" && value.is_object() {
                result["structuredContent"] = value;
            }
            result
        }
        Err(err) => json!({"isError":true, "content":[{"type":"text", "text":explain(&err).to_string()}]}),
    }
}

fn success(id: &Value, result: Value) -> Value {
    let mut response = json!({"jsonrpc":"2.0", "id":id});
    response["result"] = result;
    response
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "error":{"code":code, "message":message}})
}

struct Job {
    id: Value,
    name: String,
    args: Value,
    version: &'static str,
    cancelled: Arc<AtomicBool>,
    /// Present when the client wants to hear how far a long measurement is.
    token: Option<Value>,
}

/// Run a job and pass its progress on while it lasts.
fn work(job: &Job, output: &Mutex<impl Write + Send>, call: impl Fn(&str, &Value) -> Result<Value>) -> Result<Value> {
    let Some(token) = &job.token else {
        return call(&job.name, &job.args);
    };
    let (tx, rx) = mpsc::channel::<(f64, String)>();
    thread::scope(|scope| {
        scope.spawn(move || {
            // The protocol asks for a value that only grows.
            let mut most = 0;
            let mut last: Option<std::time::Instant> = None;
            for (done, text) in rx {
                let percent = (done * 100.).round() as u64;
                if percent <= most || (percent < 100 && last.is_some_and(|t| t.elapsed().as_millis() < 250)) {
                    continue;
                }
                (most, last) = (percent, Some(std::time::Instant::now()));
                let note = json!({"jsonrpc":"2.0", "method":"notifications/progress",
                                  "params":{"progressToken":token, "progress":percent, "total":100, "message":text}});
                if write_line(output, note).is_err() {
                    break;
                }
            }
        });
        progress::listen(Some(Box::new(move |done, text| {
            let _ = tx.send((done, text.into()));
        })));
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| call(&job.name, &job.args)));
        // Drops the sender, which ends the loop above before the reply.
        progress::listen(None);
        outcome.unwrap_or_else(|_| Err(anyhow!("The tool failed unexpectedly")))
    })
}

/// All tools with their input as JSON Schema.
pub fn list() -> Value {
    json!(
        tools::all()
            .iter()
            .map(|t| json!({
                "name": t.name,
                "description": format!("{} Example on the command line: {}", t.about, t.example),
                "inputSchema": tools::schema(t),
                "annotations": {"readOnlyHint": t.reads, "destructiveHint": matches!(t.name,"cache_clear"|"batch"), "openWorldHint": matches!(t.name,"record_open"|"record_start"|"batch")},
            }))
            .collect::<Vec<_>>()
    )
}

struct Session {
    tools: Value,
    version: Option<&'static str>,
    tx: mpsc::Sender<Job>,
    pending: Vec<(Value, Arc<AtomicBool>)>,
}

impl Session {
    fn handle(&mut self, message: Value) -> Option<Value> {
        let null = &Value::Null;
        let Some(method) = message["method"].as_str() else {
            return Some(error(null, -32600, "Missing method"));
        };
        if message["jsonrpc"] != "2.0" {
            return Some(error(null, -32600, "Expected JSON-RPC 2.0"));
        }
        let empty = json!({});
        let params = message.get("params").unwrap_or(&empty);
        let Some(id) = message.get("id") else {
            // Notifications never invoke a tool or receive a response.
            if method == "notifications/cancelled" {
                for (target, flag) in &self.pending {
                    if *target == params["requestId"] {
                        flag.store(true, Ordering::Release);
                        // Tools run in order, so the first one still held is
                        // the one at work.
                        if self.pending.iter().find(|p| Arc::strong_count(&p.1) > 1).is_some_and(|p| Arc::ptr_eq(&p.1, flag)) {
                            progress::stop(true);
                        }
                    }
                }
            }
            return None;
        };
        if !(id.is_string() || id.is_i64() || id.is_u64()) {
            return Some(error(null, -32600, "Expected a string or integer ID"));
        }
        if !params.is_object() {
            return Some(error(id, -32602, "Expected an object for params"));
        }
        match method {
            "ping" => Some(success(id, json!({}))),
            "initialize" => {
                let Some(version) = params["protocolVersion"].as_str() else {
                    return Some(error(id, -32602, "Missing protocolVersion"));
                };
                if self.version.is_some() {
                    return Some(error(id, -32602, "Already initialized"));
                }
                self.version = Some(VERSIONS.into_iter().find(|v| *v == version).unwrap_or(VERSIONS[0]));
                Some(success(
                    id,
                    json!({
                        "protocolVersion":self.version,
                        "capabilities":{"tools":{"listChanged":false}, "resources":{"listChanged":false}},
                        "serverInfo":{"name":"soundcli", "version":env!("CARGO_PKG_VERSION")},
                        "instructions":INSTRUCTIONS
                    }),
                ))
            }
            _ if self.version.is_none() => Some(error(id, -32002, "Initialize first")),
            "tools/list" => Some(success(id, json!({"tools":self.tools}))),
            "resources/templates/list" => Some(success(id, json!({"resourceTemplates":[]}))),
            "resources/list" => Some(success(
                id,
                json!({"resources":guide::TOPICS.iter().map(|t| json!({
                "uri":format!("guide://{}", t.name), "name":t.name, "description":t.about, "mimeType":"text/markdown"})).collect::<Vec<_>>()}),
            )),
            "resources/read" => {
                let uri = params["uri"].as_str().unwrap_or_default();
                match guide::TOPICS.iter().find(|t| uri.strip_prefix("guide://") == Some(t.name)) {
                    Some(t) => Some(success(id, json!({"contents":[{"uri":uri, "mimeType":"text/markdown", "text":t.text}]}))),
                    None => Some(error(id, -32002, "Unknown resource. See resources/list")),
                }
            }
            "tools/call" => {
                let name = params["name"].as_str().unwrap_or_default();
                if !self.tools.as_array()?.iter().any(|t| t["name"] == name) {
                    return Some(error(id, -32602, "Unknown tool. See tools/list"));
                }
                let args = params.get("arguments").unwrap_or(&empty);
                if !args.is_object() {
                    return Some(error(id, -32602, "Expected an object for arguments"));
                }
                // The worker drops the second reference after writing its response.
                self.pending.retain(|(_, flag)| Arc::strong_count(flag) > 1);
                if self.pending.len() >= 8 || self.pending.iter().any(|(other, _)| other == id) {
                    return Some(error(id, -32000, "Duplicate ID or full queue"));
                }
                let cancelled = Arc::new(AtomicBool::new(false));
                let job = Job {
                    id: id.clone(),
                    name: name.into(),
                    args: args.clone(),
                    version: self.version?,
                    cancelled: cancelled.clone(),
                    token: Some(&params["_meta"]["progressToken"]).filter(|t| t.is_string() || t.is_i64() || t.is_u64()).cloned(),
                };
                if self.tx.send(job).is_err() {
                    return Some(error(id, -32603, "Tool worker unavailable"));
                }
                self.pending.push((id.clone(), cancelled));
                None
            }
            _ => Some(error(id, -32601, "Method not found")),
        }
    }
}

fn write_line(out: &Mutex<impl Write>, response: Value) -> Result<()> {
    let mut line = serde_json::to_vec(&response)?;
    line.push(b'\n');
    let mut output = out.lock().map_err(|_| anyhow!("MCP output closed"))?;
    output.write_all(&line)?;
    output.flush()?;
    Ok(())
}

fn run(mut input: impl BufRead, output: impl Write + Send, tools: Value, call: impl Fn(&str, &Value) -> Result<Value> + Send) -> Result<()> {
    anyhow::ensure!(tools.is_array(), "Expected a tool registry array");
    let output = &Mutex::new(output);
    thread::scope(|scope| {
        let (tx, rx) = mpsc::channel::<Job>();
        let mut session = Session { tools, version: None, tx, pending: Vec::new() };
        // Serial execution keeps large jobs bounded. The reader can still answer
        // pings and cancel queued work while an already-started render finishes.
        let worker = scope.spawn(move || -> Result<()> {
            for job in rx {
                progress::stop(false);
                if job.cancelled.load(Ordering::Acquire) {
                    continue;
                }
                let outcome =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&job, output, &call))).unwrap_or_else(|_| Err(anyhow!("The tool failed unexpectedly")));
                if !job.cancelled.load(Ordering::Acquire) {
                    write_line(output, success(&job.id, tool_result(outcome, job.version)))?;
                }
            }
            Ok(())
        });
        let mut line = Vec::new();
        loop {
            line.clear();
            let count = (&mut input).take(MAX_LINE + 1).read_until(b'\n', &mut line)?;
            if count == 0 {
                break;
            }
            let reply = if count as u64 > MAX_LINE {
                if !line.ends_with(b"\n") {
                    input.skip_until(b'\n')?;
                }
                Some(error(&Value::Null, -32600, "Request exceeds 4 MiB"))
            } else {
                match serde_json::from_slice(&line) {
                    Ok(request) => session.handle(request),
                    Err(_) => Some(error(&Value::Null, -32700, "Invalid JSON")),
                }
            };
            if let Some(reply) = reply {
                write_line(output, reply)?;
            }
        }
        drop(session);
        worker.join().map_err(|_| anyhow!("MCP worker failed"))?
    })
}

/// Serve a single local client. No listener, connection setup or API key required.
static SERVER: std::sync::atomic::AtomicBool = AtomicBool::new(false);
pub(crate) fn microphone_permitted() -> bool {
    !SERVER.load(Ordering::Relaxed) || std::env::var("SOUNDCLI_MCP_MIC").as_deref() == Ok("1")
}
pub fn serve() -> Result<()> {
    SERVER.store(true, Ordering::Relaxed);
    run(io::stdin().lock(), io::stdout(), list(), tools::call)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn initialize(version: &str) -> String {
        let init = json!({"jsonrpc":"2.0", "id":0, "method":"initialize",
                          "params":{"protocolVersion":version,"capabilities":{},
                                    "clientInfo":{"name":"test","version":"1"}}});
        let ready = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        format!("{init}\n{ready}\n")
    }

    fn exchange(input: &str) -> Vec<Value> {
        let mut out = Vec::new();
        let tools = json!([{"name":"frame","inputSchema":{"type":"object"}}]);
        run(input.as_bytes(), &mut out, tools, |name, args| {
            assert_eq!(name, "frame");
            if args["fail"] == true {
                anyhow::bail!("Invalid crop");
            }
            if args["wait"] == true {
                thread::sleep(std::time::Duration::from_millis(100));
            }
            if args["long"] == true {
                progress::say(0.5, "halfway there");
                progress::say(1., "finished here");
            }
            Ok(args.clone())
        })
        .unwrap();
        String::from_utf8(out).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect()
    }

    #[test]
    fn progress_reaches_a_client_that_asks_for_it() {
        let call = |meta: &str| {
            initialize("2025-11-25")
                + &format!(r#"{{"jsonrpc":"2.0","method":"tools/call","id":7,"params":{{"name":"frame",{meta}"arguments":{{"long":true}}}}}}"#)
                + "\n"
        };
        let rows = exchange(&call(r#""_meta":{"progressToken":"t1"},"#));
        let notes: Vec<_> = rows.iter().filter(|r| r["method"] == "notifications/progress").collect();
        // Other tests may report progress at the same moment.
        let own = |words: &str| notes.iter().any(|n| n["params"]["message"].as_str().unwrap().contains(words));
        assert!(own("finished here"), "{rows:?}");
        assert!(notes.iter().all(|n| n["params"]["progressToken"] == "t1"));
        assert!(notes.windows(2).all(|w| w[0]["params"]["progress"].as_u64() < w[1]["params"]["progress"].as_u64()));
        assert_eq!(rows.last().unwrap()["id"], 7);
        assert!(exchange(&call("")).iter().all(|r| r["method"].is_null()));
    }

    #[test]
    fn initialize_list_and_call() {
        let rows = exchange(
            &(initialize("2025-06-18")
                + r#"{"jsonrpc":"2.0","method":"tools/list","id":1}
{"jsonrpc":"2.0","method":"tools/call","id":"still","params":{"name":"frame","arguments":{"name":"Café\n🎵"}}}
"#),
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(rows[1]["result"]["tools"][0]["name"], "frame");
        assert_eq!(rows[2]["id"], "still");
        let result = &rows[2]["result"];
        assert_eq!(result["structuredContent"]["name"], "Café\n🎵");
        let echoed: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(echoed, result["structuredContent"]);
    }

    #[test]
    fn invalid_inputs_and_legacy_protocol() {
        let input = String::from("invalid\n{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"tools/list\"}\n")
            + &initialize("2024-11-05")
            + r#"{"jsonrpc":"2.0","method":"tools/call","id":1,"params":{"name":"missing"}}
{"jsonrpc":"2.0","method":"tools/call","id":2,"params":{"name":"frame","arguments":[]}}
{"jsonrpc":"2.0","method":"tools/call","params":{"name":"frame"}}
{"jsonrpc":"2.0","method":"tools/call","id":3,"params":{"name":"frame","arguments":{"fail":true}}}
{"jsonrpc":"2.0","method":"tools/call","id":4,"params":{"name":"frame"}}
"#;
        let rows = exchange(&input);
        assert_eq!(rows.len(), 7);
        assert_eq!(rows[0]["error"]["code"], -32700);
        assert_eq!(rows[1]["error"]["code"], -32002);
        assert_eq!(rows[2]["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(rows[3]["error"]["code"], -32602);
        assert_eq!(rows[4]["error"]["code"], -32602);
        assert_eq!(rows[5]["result"]["isError"], true);
        assert!(rows[5]["result"]["content"][0]["text"].as_str().unwrap().contains("Invalid crop"));
        assert_eq!(rows[6]["result"]["isError"], false);
        assert!(rows[6]["result"].get("structuredContent").is_none());
    }

    #[test]
    fn ping_during_work_and_cancel_queued_job() {
        let rows = exchange(
            &(initialize("unknown")
                + r#"{"jsonrpc":"2.0","method":"tools/call","id":1,"params":{"name":"frame","arguments":{"wait":true}}}
{"jsonrpc":"2.0","method":"tools/call","id":2,"params":{"name":"frame"}}
{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":2}}
{"jsonrpc":"2.0","method":"ping","id":3}
"#),
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["result"]["protocolVersion"], VERSIONS[0]);
        assert_eq!(rows[1]["id"], 3);
        assert_eq!(rows[2]["id"], 1);
    }

    #[test]
    fn oversized_request_does_not_desynchronize_stream() {
        let rows = exchange(&("x".repeat(MAX_LINE as usize + 1024) + "\n" + &initialize(VERSIONS[0])));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["error"]["code"], -32600);
        assert_eq!(rows[1]["result"]["protocolVersion"], VERSIONS[0]);
    }

    #[test]
    fn the_guide_is_a_resource() {
        let rows = exchange(
            &(initialize("2025-06-18")
                + r#"{"jsonrpc":"2.0","method":"resources/list","id":1}
{"jsonrpc":"2.0","method":"resources/read","id":2,"params":{"uri":"guide://start"}}
{"jsonrpc":"2.0","method":"resources/read","id":3,"params":{"uri":"file:///etc/passwd"}}
"#),
        );
        assert!(rows[1]["result"]["resources"].as_array().unwrap().len() >= 3);
        assert!(rows[2]["result"]["contents"][0]["text"].as_str().unwrap().len() > 500);
        assert_eq!(rows[3]["error"]["code"], -32002);
    }

    #[test]
    fn attachment_is_image_only() {
        let bytes = b"\xff\xd8\xff\xe0\x00\x00\xff\xd9";
        let image = inline_image(bytes).unwrap();
        assert_eq!(image["mimeType"], "image/jpeg");
        assert_eq!(STANDARD.decode(image["data"].as_str().unwrap()).unwrap(), bytes);
        assert!(inline_image(b"not an image").is_none());
        assert!(read_preview("Cargo.toml").is_none());
    }

    #[test]
    fn wav_requires_both_signatures() {
        let bytes = b"RIFF\x24\x00\x00\x00WAVEfmt ";
        let audio = inline_audio(bytes).unwrap();
        assert_eq!(audio["type"], "audio");
        assert_eq!(audio["mimeType"], "audio/wav");
        assert_eq!(STANDARD.decode(audio["data"].as_str().unwrap()).unwrap(), bytes);
        assert!(inline_audio(b"RIFF").is_none());
        assert!(inline_audio(b"RIFF\x24\x00\x00\x00AVI ").is_none());
        assert!(inline_audio(b"xxxx\x24\x00\x00\x00WAVE").is_none());
    }
}
