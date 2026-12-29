//! Translate patch operations without opening model-supplied paths. A move
//! affects two paths. Separate replacement hunks must not be joined together.
use super::{Config, GuardMode, run};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Instant;

pub(super) fn check(config: &Config, payload: &mut Value, mode: GuardMode, until: Instant) -> Result<Option<String>> {
    let write = !config.matching("Write").is_empty();
    let edit = !config.matching("Edit").is_empty();
    if !write && !edit {
        return Ok(None);
    }
    let input = payload["tool_input"].take();
    let mut lines = input["command"].as_str().context("missing patch")?.trim().lines().peekable();
    ensure!(lines.next() == Some("*** Begin Patch"), "unsupported patch header");
    // Deletions and moves have no direct Claude equivalent. Check both
    // aliases so a path protected by either policy remains protected.
    const BOTH: &[&str] = &["Edit", "Write"];
    let mut check_file = |file: &str, tools: &[&str], old: &str, new: &str| -> Result<Option<String>> {
        ensure!(!file.trim().is_empty(), "empty patch path");
        let path = Path::new(&config.cwd).join(file.trim());
        for &tool in tools {
            if (tool == "Edit" && !edit) || (tool == "Write" && !write) {
                continue;
            }
            ensure!(Instant::now() < until, "patch guard deadline exceeded");
            payload["tool_name"] = json!(tool);
            payload["tool_input"] = if tool == "Write" {
                json!({"file_path":path,"content":new})
            } else {
                json!({"file_path":path,"old_string":old,"new_string":new,"replace_all":false})
            };
            if let Some(reason) = run(config, payload, mode, until) {
                return Ok(Some(reason));
            }
        }
        Ok(None)
    };
    while let Some(header) = lines.next() {
        if header == "*** End Patch" && lines.peek().is_none() {
            return Ok(None);
        }
        if let Some(path) = header.strip_prefix("*** Delete File: ") {
            if let Some(reason) = check_file(path, BOTH, "", "")? {
                return Ok(Some(reason));
            }
        } else if let Some(path) = header.strip_prefix("*** Add File: ") {
            let mut content = String::new();
            while let Some(line) = lines.next_if(|s| s.starts_with('+')) {
                content.push_str(&line[1..]);
                content.push('\n');
            }
            if let Some(reason) = check_file(path, &["Write"], "", &content)? {
                return Ok(Some(reason));
            }
        } else if let Some(path) = header.strip_prefix("*** Update File: ") {
            let dest = lines.next_if(|s| s.starts_with("*** Move to: ")).and_then(|s| s.strip_prefix("*** Move to: "));
            let tools = if dest.is_some() { BOTH } else { &["Edit"] };
            loop {
                lines.next_if(|s| *s == "@@" || s.starts_with("@@ "));
                let (mut old, mut new) = (String::new(), String::new());
                while let Some(line) = lines.next_if(|s| !s.starts_with("*** ") && !s.starts_with("@@")) {
                    let (prefix, text) = if line.is_empty() {
                        (" ", "")
                    } else {
                        line.split_at_checked(1).context("invalid patch line")?
                    };
                    ensure!(matches!(prefix, " " | "+" | "-"), "invalid patch line");
                    if prefix != "+" {
                        old.push_str(text);
                        old.push('\n');
                    }
                    if prefix != "-" {
                        new.push_str(text);
                        new.push('\n');
                    }
                }
                ensure!(dest.is_some() || !old.is_empty() || !new.is_empty(), "empty update");
                for file in [Some(path), dest].into_iter().flatten() {
                    if let Some(reason) = check_file(file, tools, &old, &new)? {
                        return Ok(Some(reason));
                    }
                }
                lines.next_if_eq(&"*** End of File");
                if !lines.peek().is_some_and(|s| *s == "@@" || s.starts_with("@@ ")) {
                    break;
                }
            }
        } else {
            bail!("unsupported patch operation");
        }
    }
    bail!("missing patch terminator")
}
