//! Claude Stop guards inspect message.content, not Codex rollout rows. The
//! item_completed events also cover tools invoked inside functions.exec.
use super::super::{RowTime, message, transcript_tail, utc};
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
    let mut at = RowTime::new([]);
    if let Some(path) = payload["transcript_path"].as_str()
        && let Some(turn) = payload["turn_id"].as_str().filter(|turn| !turn.is_empty())
        && let Ok(tail) = transcript_tail(Path::new(path))
    {
        // Every row of the turn has a time to go by. Only completed items have content (else null).
        let rows: Vec<(Option<String>, Value)> = tail
            .split(|&b| b == b'\n')
            .filter(|line| line.windows(turn.len()).any(|w| w == turn.as_bytes()))
            .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
            .filter(|row| in_turn(&row["payload"], turn))
            .map(|mut row| {
                let completed = row["type"] == "event_msg" && row["payload"]["type"] == "item_completed";
                (utc(&row["timestamp"]), if completed { row["payload"]["item"].take() } else { Value::Null })
            })
            .collect();
        at = RowTime::new(rows.iter().map(|(time, _)| time.clone()));
        for (time, item) in rows {
            at.see(time);
            let id = item["id"].as_str().unwrap_or_default();
            let failed = matches!(item["status"].as_str(), Some("failed" | "declined" | "cancelled"));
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
                    message(&mut out, if user { "user" } else { "assistant" }, &at, blocks)?;
                }
                Some("CommandExecution") => {
                    let command = item["command"].as_array().and_then(|args| args.last());
                    tool(&mut out, &at, id, "Bash", json!({"command":command}), &text(&item["aggregated_output"]), failed)?;
                }
                Some("McpToolCall") => {
                    let (Some(server), Some(name)) = (item["server"].as_str(), item["tool"].as_str()) else { continue };
                    let result = &item["result"];
                    let content = if let Some(error) = item.get("error").filter(|v| !v.is_null()) {
                        text(error.get("message").unwrap_or(error))
                    } else if let Some(parts) = result["content"].as_array().filter(|a| !a.is_empty()) {
                        parts.iter().map(|p| text(p.get("text").unwrap_or(p))).collect::<Vec<_>>().join("\n")
                    } else {
                        text(result)
                    };
                    let error =
                        failed || !item["error"].is_null() || result["isError"] == true || result["is_error"] == true;
                    tool(&mut out, &at, id, &format!("mcp__{server}__{name}"), item["arguments"].clone(), &content, error)?;
                }
                Some("FileChange") => {
                    let Some(changes) = item["changes"].as_object() else { continue };
                    let outcome =
                        format!("{}\n{}{}", text(&item["status"]), text(&item["stdout"]), text(&item["stderr"]));
                    // A single patch has one outcome but may describe several tool
                    // uses. Give every path a unique id and a matching result.
                    for (i, (path, change)) in changes.iter().enumerate() {
                        if !change.is_object() {
                            continue;
                        }
                        let name = if change["type"] == "add" { "Write" } else { "Edit" };
                        for (j, target) in
                            [Some(path.as_str()), change["move_path"].as_str()].into_iter().flatten().enumerate()
                        {
                            let mut input = change.clone();
                            input["file_path"] = json!(target);
                            let id = format!("{id}-{i}-{j}");
                            tool(&mut out, &at, &id, name, input, &outcome, failed)?;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(text) = payload["last_assistant_message"].as_str()
        && last.as_ref().and_then(Value::as_str) != Some(text)
    {
        message(&mut out, "assistant", &at, vec![json!({"type":"text", "text":text})])?;
    }
    out.flush()?;
    drop(out);
    payload["transcript_path"] = json!(file.path());
    Ok(file)
}

/// Does a rollout row say it is `turn`'s? Response items say so in their metadata.
fn in_turn(payload: &Value, turn: &str) -> bool {
    payload["turn_id"] == turn || payload["internal_chat_message_metadata_passthrough"]["turn_id"] == turn
}

fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn tool(
    out: &mut impl Write, at: &RowTime, id: &str, name: &str, input: Value, result: &str, failed: bool,
) -> Result<()> {
    message(out, "assistant", at, vec![json!({"type":"tool_use","id":id,"name":name,"input":input})])?;
    message(out, "user", at, vec![json!({"type":"tool_result","tool_use_id":id,"content":result,"is_error":failed})])
}
