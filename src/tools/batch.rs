//! Several calls in one, each able to use the answers before it.
use super::{Tool, call, find};
use crate::{
    explain,
    param::{Values, data, flag},
    problem, progress,
};
use anyhow::{Result, ensure};
use serde_json::{Map, Value, json};

pub const LIST: &[Tool] = &[Tool {
    name: "batch",
    about: "Run several tools in one call, one after another. A later call can use an answer of an earlier one: \"$1.file\" is the file that the first call returned, \"$last.file\" that of the call before, and \"$mix.file\" that of the call with as: mix. Stops at the first mistake unless told otherwise.",
    params: &[
        data("calls", "List such as [{\"tool\": \"clean\", \"files\": \"takes/voice.wav\"}, {\"tool\": \"process\", \"files\": \"$last.file\", \"fx\": \"vocal-lead\"}]"),
        flag("keep-going", false, "Run the calls after a mistake too"),
        flag("only-last", false, "Answer with the last result only"),
    ],
    needs: &["calls"],
    plain: &["calls"],
    example: "soundcli batch '[{\"tool\": \"listen\", \"files\": \"a.wav\"}, {\"tool\": \"clean\", \"files\": \"a.wav\"}]'",
    reads: false,
    run: batch,
}];

/// Put earlier answers into the settings of a call.
fn fill(v: &Value, known: &Map<String, Value>) -> Result<Value> {
    Ok(match v {
        Value::String(s) if s.starts_with('$') && s.len() > 1 && !s.contains(char::is_whitespace) => {
            let mut parts = s[1..].split('.');
            let name = parts.next().unwrap_or("");
            let names = || known.keys().map(|k| format!("${k}")).collect::<Vec<_>>().join(", ");
            let mut at = known.get(name).ok_or_else(|| {
                problem(
                    "unknown-name",
                    format!("{s} names no earlier call"),
                    if known.is_empty() { "The first call has nothing before it".into() } else { format!("There are {}", names()) },
                )
            })?;
            for p in parts {
                let next = match at {
                    Value::Array(l) => p.parse::<usize>().ok().and_then(|i| l.get(i)),
                    o => o.get(p),
                };
                at = next.ok_or_else(|| {
                    let has = at
                        .as_object()
                        .map(|o| o.keys().cloned().collect::<Vec<_>>().join(", "))
                        .or(at.as_array().map(|l| format!("0 to {}", l.len().saturating_sub(1))))
                        .unwrap_or_else(|| "a plain value".into());
                    problem("unknown-name", format!("{s} has no {p}"), format!("There is {has}"))
                })?;
            }
            at.clone()
        }
        Value::Array(l) => Value::Array(l.iter().map(|x| fill(x, known)).collect::<Result<_>>()?),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| Ok((k.clone(), fill(x, known)?))).collect::<Result<_>>()?),
        x => x.clone(),
    })
}
fn batch(v: &Values) -> Result<Value> {
    let calls = v
        .data("calls")
        .as_array()
        .filter(|l| !l.is_empty())
        .ok_or_else(|| problem("bad-value", "calls is not a list", "Write [{\"tool\": \"listen\", \"files\": \"a.wav\"}]"))?;
    // A slip in the last call should not show after minutes of work.
    for (i, c) in calls.iter().enumerate() {
        let name =
            c["tool"].as_str().ok_or_else(|| problem("bad-value", format!("Call {} names no tool", i + 1), "Give each call a tool, such as {\"tool\": \"listen\"}"))?;
        let t = find(name)?;
        ensure!(t.name != "batch", problem("bad-value", "A batch cannot hold another batch", "Put all calls in one list"));
        if let Some(k) =
            c.as_object().into_iter().flatten().map(|(k, _)| k).find(|k| !["tool", "as"].contains(&k.as_str()) && !t.params.iter().any(|p| p.name == k.as_str()))
        {
            return Err(problem(
                "unknown-setting",
                format!("Call {}: {} has no setting {k}", i + 1, t.name),
                format!("It has {}", t.params.iter().map(|p| p.name).collect::<Vec<_>>().join(", ")),
            ));
        }
    }
    let mut known = Map::new();
    let mut out = Vec::new();
    let mut failed = 0;
    for (i, c) in calls.iter().enumerate() {
        progress::check()?;
        let mut args = c.as_object().cloned().unwrap_or_default();
        let name = args.remove("tool").and_then(|t| t.as_str().map(str::to_owned)).unwrap_or_default();
        let own = args.remove("as").and_then(|t| t.as_str().map(str::to_owned));
        let n = calls.len() as f64;
        let answer = fill(&Value::Object(args), &known).and_then(|a| progress::within(i as f64 / n, (i + 1) as f64 / n, || call(&name, &a)));
        let mut row = json!({"call": i + 1, "tool": name});
        match answer {
            Ok(a) => {
                known.insert((i + 1).to_string(), a.clone());
                known.insert("last".into(), a.clone());
                if let Some(o) = own {
                    known.insert(o, a.clone());
                }
                row["answer"] = a;
            }
            Err(e) => {
                failed += 1;
                row["error"] = explain(&e)["error"].clone();
            }
        }
        out.push(row);
        if failed > 0 && !v.flag("keep-going") {
            break;
        }
    }
    let mut o = json!({"failed": failed});
    if calls.len() > out.len() {
        o["notRun"] = json!(calls.len() - out.len());
    }
    if v.flag("only-last") && failed == 0 {
        o["answer"] = out.pop().map(|mut r| r["answer"].take()).unwrap_or_default();
    } else {
        o["results"] = json!(out);
    }
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn answers_flow_into_later_calls() -> Result<()> {
        let o = call(
            "batch",
            &json!({"calls": [
            {"tool": "catalog", "name": "compressor", "as": "first"},
            {"tool": "catalog", "find": "$first.group"},
            {"tool": "catalog", "name": "$1.effect"}]}),
        )?;
        assert!(o["failed"] == 0 && o["results"][2]["answer"] == o["results"][0]["answer"] && o["results"][1]["answer"]["effects"].as_array().unwrap().len() > 3, "{o}");
        let o = call("batch", &json!({"only-last": true, "calls": [{"tool": "guide"}, {"tool": "catalog", "name": "warm"}]}))?;
        assert_eq!(o["answer"]["chain"], "warm");
        Ok(())
    }
    #[test]
    fn mistakes_stop_the_rest() -> Result<()> {
        let o = call("batch", &json!({"calls": [{"tool": "catalog", "name": "$2.effect"}, {"tool": "guide"}]}))?;
        assert!(o["failed"] == 1 && o["notRun"] == 1 && o["results"][0]["error"]["code"] == "unknown-name", "{o}");
        let o = call(
            "batch",
            &json!({"keep-going": true, "calls": [{"tool": "catalog", "name": "nothing-like-it"}, {"tool": "guide"}, {"tool": "guide", "topic": "$last.nope"}]}),
        )?;
        assert!(o["failed"] == 2 && o["results"][1]["answer"]["topics"].is_object(), "{o}");
        // A wrong setting shows before anything runs.
        let e = format!("{}", call("batch", &json!({"calls": [{"tool": "guide"}, {"tool": "guide", "topik": "start"}]})).unwrap_err());
        assert!(e.contains("Call 2: guide has no setting topik"), "{e}");
        Ok(())
    }
}
