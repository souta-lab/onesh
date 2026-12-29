//! Fixed system prompt and tool definition (release-unit snapshot).
//! Do not inject runtime state (date, CWD, git, model, child depth, tool list).

use serde_json::{json, Value};

pub const PROMPT_VERSION: &str = "onesh-v0.1";

pub const SYSTEM_PROMPT: &str = "\
You are an agent in a minimal loop: the harness sends this conversation, executes your tool calls, and appends results. Nothing else is prescribed. Complete the task efficiently and accurately.
Tool: bash (persistent Bash shell; optional timeout_s).
Helpers: instructions, agent, search.
Each result appends a [m] meter: turn, ctx/cache, totals/cost, elapsed.
Be concise; batch commands and stop once provided tests pass, without extra stress tests.
A reply without a tool call ends the task; state briefly what was produced and where.";

pub const TOOL_NAME: &str = "bash";

pub const TOOL_DESCRIPTION: &str = "\
Run a command in the persistent Bash shell; state (cwd, variables, functions, background jobs) persists.";

pub fn bash_tool_definition() -> Value {
    json!({
        "type": "function",
        "function": {
            "name": TOOL_NAME,
            "description": TOOL_DESCRIPTION,
            "parameters": {
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Bash command text."
                    },
                    "timeout_s": {
                        "type": "integer",
                        "description": "Optional timeout in seconds (1-86400)."
                    }
                },
                "required": ["command"],
                "additionalProperties": false
            }
        }
    })
}

pub fn system_message() -> Value {
    json!({"role": "system", "content": SYSTEM_PROMPT})
}

/// Rough token estimate used only for tests/status; not a tokenizer.
pub fn estimated_overhead_tokens() -> usize {
    let tool = bash_tool_definition().to_string();
    let total_bytes = SYSTEM_PROMPT.len() + tool.len();
    total_bytes.div_ceil(4) + 8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overhead_estimate_is_within_target() {
        let n = estimated_overhead_tokens();
        eprintln!("estimated system+bash tool tokens (heuristic): {n}");
        // Byte-based heuristic over-counts JSON punctuation; the live API
        // measurement in STATUS.md is authoritative for the 200-token target.
        assert!(
            n <= 260,
            "estimated fixed overhead {n} tokens exceeds 260 heuristic ceiling"
        );
    }

    #[test]
    fn snapshot_is_stable() {
        assert!(SYSTEM_PROMPT.contains("persistent Bash shell"));
        assert!(SYSTEM_PROMPT.contains("[m] meter"));
        assert_eq!(bash_tool_definition()["function"]["name"], TOOL_NAME);
        let tool = bash_tool_definition();
        let props = tool["function"]["parameters"]["properties"]
            .as_object()
            .unwrap();
        assert_eq!(props.len(), 2);
        assert_eq!(props["timeout_s"]["type"], "integer");
    }
}
