use serde_json::{Map, Value};

use crate::event::{AgentEvent, EventAdapter};
use crate::tmux::PI_AGENT;
use crate::tool_name::CanonicalTool;

use super::{json_str, json_value_or_null, optional_str};

pub struct PiAdapter;

fn normalize_tool_name(raw: &str) -> String {
    let stripped = raw
        .strip_prefix("mcp_pi_")
        .or_else(|| raw.strip_prefix("mcp__"))
        .unwrap_or(raw);
    let canonical = match stripped {
        "bash" => CanonicalTool::Bash,
        "read" => CanonicalTool::Read,
        "write" => CanonicalTool::Write,
        "edit" | "multiedit" => CanonicalTool::Edit,
        // pi's `find` takes a glob `pattern`; `ls` lists a directory `path`.
        // Both are file-discovery tools, so they share Glob's color + label.
        "glob" | "find" | "ls" => CanonicalTool::Glob,
        "grep" => CanonicalTool::Grep,
        "powershell" => CanonicalTool::PowerShell,
        "webfetch" => CanonicalTool::WebFetch,
        "websearch" => CanonicalTool::WebSearch,
        "task" | "subagent" => CanonicalTool::Agent,
        "skill" => CanonicalTool::Skill,
        "lsp" => CanonicalTool::Lsp,
        "todowrite" => CanonicalTool::TodoWrite,
        other => return other.to_string(),
    };
    canonical.as_str().to_string()
}

fn normalize_tool_input(tool_name: &str, input: Value) -> Value {
    let Value::Object(mut map) = input else {
        return input;
    };
    let rewrites: &[(&str, &str)] = match tool_name {
        "Read" | "Write" | "Edit" => &[("filePath", "file_path"), ("path", "file_path")],
        // `ls` has only `path`; `find` already carries `pattern`.
        "Glob" => &[("path", "pattern")],
        _ => &[],
    };
    copy_keys(&mut map, rewrites);
    if tool_name == CanonicalTool::Agent.as_str()
        && !map.contains_key("description")
        && let Some(description) = subagent_description(&map)
    {
        map.insert("description".into(), Value::String(description));
    }
    Value::Object(map)
}

fn str_field<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("").trim()
}

/// Build the `description` fallback that `label_agent` shows when the
/// subagent returned no text. pi's `subagent` tool takes `{agent, task}`
/// for one child or `tasks[]` / `chain[]` of those for several.
fn subagent_description(map: &Map<String, Value>) -> Option<String> {
    for key in ["tasks", "chain"] {
        let Some(list) = map.get(key).and_then(Value::as_array) else {
            continue;
        };
        if list.is_empty() {
            continue;
        }
        let names: Vec<&str> = list
            .iter()
            .filter_map(Value::as_object)
            .map(|item| str_field(item, "agent").unwrap_or("subagent"))
            .collect();
        return Some(format!("{} {}: {}", list.len(), key, names.join(", ")));
    }
    let agent = str_field(map, "agent").or_else(|| str_field(map, "subagent_type"));
    let task = str_field(map, "task")
        .or_else(|| str_field(map, "prompt"))
        .map(first_line);
    match (agent, task) {
        (Some(a), Some(t)) => Some(format!("{a}: {t}")),
        (Some(a), None) => Some(a.to_string()),
        (None, Some(t)) => Some(t.to_string()),
        (None, None) => None,
    }
}

/// The pi extension wraps the tool result as `{isError, result: {content,
/// details}}`. Label strategies read `content` at the top level (Claude
/// shape), so lift the inner result up while keeping `isError`.
fn normalize_tool_response(response: Value) -> Value {
    let Value::Object(mut map) = response else {
        return response;
    };
    if !map.contains_key("content")
        && let Some(Value::Object(inner)) = map.remove("result")
    {
        for (k, v) in inner {
            map.entry(k).or_insert(v);
        }
    }
    Value::Object(map)
}

fn copy_keys(map: &mut Map<String, Value>, pairs: &[(&str, &str)]) {
    for (src, dst) in pairs {
        if map.contains_key(*dst) {
            continue;
        }
        if let Some(value) = map.get(*src).cloned() {
            map.insert((*dst).to_string(), value);
        }
    }
}

impl EventAdapter for PiAdapter {
    fn parse(&self, event_name: &str, input: &Value) -> Option<AgentEvent> {
        match event_name {
            "session-start" => Some(AgentEvent::SessionStart {
                agent: PI_AGENT.into(),
                cwd: json_str(input, "cwd").into(),
                permission_mode: String::new(),
                source: json_str(input, "source").into(),
                worktree: None,
                agent_id: None,
                session_id: optional_str(input, "session_id"),
            }),
            "user-prompt-submit" => Some(AgentEvent::UserPromptSubmit {
                agent: PI_AGENT.into(),
                cwd: json_str(input, "cwd").into(),
                permission_mode: String::new(),
                prompt: json_str(input, "prompt").into(),
                worktree: None,
                agent_id: None,
                session_id: optional_str(input, "session_id"),
            }),
            "notification" => Some(AgentEvent::Notification {
                agent: PI_AGENT.into(),
                cwd: json_str(input, "cwd").into(),
                permission_mode: String::new(),
                wait_reason: json_str(input, "wait_reason").into(),
                meta_only: false,
                worktree: None,
                agent_id: None,
                session_id: optional_str(input, "session_id"),
            }),
            "stop" => Some(AgentEvent::Stop {
                agent: PI_AGENT.into(),
                cwd: json_str(input, "cwd").into(),
                permission_mode: String::new(),
                last_message: json_str(input, "last_message").into(),
                response: None,
                worktree: None,
                agent_id: None,
                session_id: optional_str(input, "session_id"),
            }),
            "stop-failure" => Some(AgentEvent::StopFailure {
                agent: PI_AGENT.into(),
                cwd: json_str(input, "cwd").into(),
                permission_mode: String::new(),
                error: json_str(input, "error").into(),
                worktree: None,
                agent_id: None,
                session_id: optional_str(input, "session_id"),
            }),
            "activity-log" => {
                let raw_name = json_str(input, "tool_name");
                if raw_name.is_empty() {
                    return None;
                }
                let tool_name = normalize_tool_name(raw_name);
                let tool_input =
                    normalize_tool_input(&tool_name, json_value_or_null(input, "tool_input"));
                Some(AgentEvent::ActivityLog {
                    tool_name,
                    tool_input,
                    tool_response: normalize_tool_response(json_value_or_null(
                        input,
                        "tool_response",
                    )),
                })
            }
            "subagent-start" => {
                let agent_type = json_str(input, "agent_type");
                if agent_type.is_empty() {
                    return None;
                }
                Some(AgentEvent::SubagentStart {
                    agent_type: agent_type.into(),
                    agent_id: optional_str(input, "agent_id"),
                })
            }
            "subagent-stop" => {
                let agent_type = json_str(input, "agent_type");
                if agent_type.is_empty() {
                    return None;
                }
                Some(AgentEvent::SubagentStop {
                    agent_type: agent_type.into(),
                    agent_id: optional_str(input, "agent_id"),
                    last_message: json_str(input, "last_assistant_message").into(),
                    transcript_path: json_str(input, "agent_transcript_path").into(),
                })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn activity_log_normalizes_mcp_pi_bash() {
        let adapter = PiAdapter;
        let event = adapter
            .parse(
                "activity-log",
                &json!({
                    "tool_name": "mcp_pi_bash",
                    "tool_input": {"command": "ls"},
                }),
            )
            .unwrap();
        match event {
            AgentEvent::ActivityLog { tool_name, .. } => assert_eq!(tool_name, "Bash"),
            other => panic!("expected ActivityLog, got {:?}", other),
        }
    }

    /// Parse a pi `activity-log` payload and run it through the same label
    /// extraction the hook handler uses, returning `(tool_name, label)`.
    fn activity_label(payload: Value) -> (String, String) {
        match PiAdapter.parse("activity-log", &payload).unwrap() {
            AgentEvent::ActivityLog {
                tool_name,
                tool_input,
                tool_response,
            } => {
                let label =
                    crate::cli::label::extract_tool_label(&tool_name, &tool_input, &tool_response);
                (tool_name, label)
            }
            other => panic!("expected ActivityLog, got {:?}", other),
        }
    }

    #[test]
    fn activity_labels_for_pi_builtin_tools() {
        let cases = [
            (
                json!({"tool_name": "bash", "tool_input": {"command": "cargo test"}}),
                "Bash",
                "cargo test",
            ),
            (
                json!({"tool_name": "read", "tool_input": {"path": "/repo/src/main.rs"}}),
                "Read",
                "main.rs",
            ),
            (
                json!({"tool_name": "write", "tool_input": {"path": "/repo/a.txt", "content": "x"}}),
                "Write",
                "a.txt",
            ),
            (
                json!({"tool_name": "edit", "tool_input": {"path": "/repo/lib.rs", "edits": []}}),
                "Edit",
                "lib.rs",
            ),
            (
                json!({"tool_name": "grep", "tool_input": {"pattern": "fn main", "path": "src"}}),
                "Grep",
                "fn main",
            ),
            (
                json!({"tool_name": "find", "tool_input": {"pattern": "**/*.rs", "path": "src"}}),
                "Glob",
                "**/*.rs",
            ),
            (
                json!({"tool_name": "ls", "tool_input": {"path": "src/ui"}}),
                "Glob",
                "src/ui",
            ),
        ];
        for (payload, want_tool, want_label) in cases {
            assert_eq!(
                activity_label(payload),
                (want_tool.to_string(), want_label.to_string())
            );
        }
    }

    #[test]
    fn activity_label_subagent_prefers_wrapped_result_text() {
        let (tool, label) = activity_label(json!({
            "tool_name": "subagent",
            "tool_input": {"agent": "review-code", "task": "Review the diff\nmore"},
            "tool_response": {
                "isError": false,
                "result": {"content": [{"type": "text", "text": "No issues found"}]},
            },
        }));
        assert_eq!(tool, "Agent");
        assert_eq!(label, "No issues found");
    }

    #[test]
    fn activity_label_subagent_falls_back_to_agent_and_task() {
        let (_, single) = activity_label(json!({
            "tool_name": "subagent",
            "tool_input": {"agent": "review-code", "task": "Review the diff\nmore"},
            "tool_response": {"isError": true, "result": null},
        }));
        assert_eq!(single, "review-code: Review the diff");

        let (_, parallel) = activity_label(json!({
            "tool_name": "subagent",
            "tool_input": {"tasks": [
                {"agent": "review-code", "task": "a"},
                {"agent": "review-security", "task": "b"},
            ]},
        }));
        assert_eq!(parallel, "2 tasks: review-code, review-security");
    }

    #[test]
    fn subagent_start_round_trip() {
        let adapter = PiAdapter;
        let event = adapter
            .parse(
                "subagent-start",
                &json!({"agent_type": "review-code", "agent_id": "call-1"}),
            )
            .unwrap();
        match event {
            AgentEvent::SubagentStart {
                agent_type,
                agent_id,
            } => {
                assert_eq!(agent_type, "review-code");
                assert_eq!(agent_id.as_deref(), Some("call-1"));
            }
            other => panic!("expected SubagentStart, got {:?}", other),
        }
    }

    #[test]
    fn subagent_stop_round_trip() {
        let adapter = PiAdapter;
        let event = adapter
            .parse(
                "subagent-stop",
                &json!({
                    "agent_type": "review-code",
                    "agent_id": "call-1",
                    "last_assistant_message": "done",
                }),
            )
            .unwrap();
        match event {
            AgentEvent::SubagentStop {
                agent_type,
                agent_id,
                last_message,
                ..
            } => {
                assert_eq!(agent_type, "review-code");
                assert_eq!(agent_id.as_deref(), Some("call-1"));
                assert_eq!(last_message, "done");
            }
            other => panic!("expected SubagentStop, got {:?}", other),
        }
    }
}
