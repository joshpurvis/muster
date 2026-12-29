//! Claude Stop guards inspect message.content, not Codex rollout rows. The
//! item_completed events also cover tools invoked inside functions.exec.
use super::super::{message, transcript_tail};
use anyhow::Result;
use serde_json::{Value, json};
use std::io::{BufWriter, Write};
use std::path::Path;
use tempfile::NamedTempFile;

/// Keep the file alive until every guard has finished. Ephemeral Codex turns
/// have no rollout. Still supply the final message and run the scripts.
pub(super) fn prepare(dir: &Path, payload: &mut Value) -> Result<NamedTempFile> {
    let mut file = tempfile::Builder::new().prefix(".codex-stop-").suffix(".jsonl").tempfile_in(dir)?;
    let mut out = BufWriter::new(file.as_file_mut());
    let mut last = None;
    if let Some(path) = payload["transcript_path"].as_str()
        && let Some(turn) = payload["turn_id"].as_str()
        && let Ok(tail) = transcript_tail(Path::new(path))
    {
        for line in tail.split(|&b| b == b'\n') {
            if !line.windows(b"item_completed".len()).any(|w| w == b"item_completed") {
                continue;
            }
            let Ok(row) = serde_json::from_slice::<Value>(line) else { continue };
            let p = &row["payload"];
            if row["type"] != "event_msg" || p["type"] != "item_completed" || p["turn_id"] != turn {
                continue;
            }
            let item = &p["item"];
            match item["type"].as_str() {
                Some("UserMessage" | "AgentMessage") => {
                    let blocks: Vec<_> = item["content"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|b| b["text"].as_str())
                        .map(|text| json!({"type":"text","text":text}))
                        .collect();
                    let user = item["type"] == "UserMessage";
                    if !user {
                        last = blocks.last().map(|b| b["text"].clone());
                    }
                    message(&mut out, if user { "user" } else { "assistant" }, blocks)?;
                }
                Some("CommandExecution") => {
                    let command = item["command"].as_array().and_then(|args| args.last());
                    tool(&mut out, item, "Bash", json!({"command":command}), &item["aggregated_output"])?;
                }
                Some("McpToolCall") => {
                    let (Some(server), Some(name)) = (item["server"].as_str(), item["tool"].as_str()) else { continue };
                    let result = item.get("result").unwrap_or(&item["error"]);
                    tool(&mut out, item, &format!("mcp__{server}__{name}"), item["arguments"].clone(), result)?;
                }
                _ => {}
            }
        }
    }
    if let Some(text) = payload["last_assistant_message"].as_str()
        && last.as_ref().and_then(Value::as_str) != Some(text)
    {
        message(&mut out, "assistant", vec![json!({"type":"text", "text":text})])?;
    }
    out.flush()?;
    drop(out);
    payload["transcript_path"] = json!(file.path());
    Ok(file)
}

fn tool(out: &mut impl Write, item: &Value, name: &str, input: Value, result: &Value) -> Result<()> {
    let id = &item["id"];
    message(out, "assistant", vec![json!({"type":"tool_use","id":id,"name":name,"input":input})])?;
    message(
        out,
        "user",
        vec![json!({"type":"tool_result","tool_use_id":id,"content":result,"is_error":item["status"]=="failed"})],
    )
}
