//! Breakpoints, stepping, and bounded, on-demand frame, scope, and variable inspection.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::dap::DapError;
use super::session::{Session, Stop};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Breakpoint {
    pub line: u32,
    pub condition: Option<String>,
    pub hit_condition: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreakpointVerdict {
    pub id: Option<i64>,
    pub verified: bool,
    pub line: Option<u32>,
    /// Why the adapter did not verify the breakpoint. GDB reports `pending` while the program
    /// has not been loaded yet.
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Continue,
    Next,
    StepIn,
    StepOut,
}

impl Step {
    pub(crate) fn command(self) -> &'static str {
        match self {
            Self::Continue => "continue",
            Self::Next => "next",
            Self::StepIn => "stepIn",
            Self::StepOut => "stepOut",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub id: i64,
    pub name: String,
    pub source: Option<PathBuf>,
    pub line: u32,
    pub column: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub name: String,
    pub variables_reference: i64,
    pub expensive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variable {
    pub name: String,
    pub value: String,
    pub type_name: Option<String>,
    /// Zero when the variable has no children; otherwise ask for them on demand.
    pub variables_reference: i64,
}

impl Session {
    /// Replaces the breakpoints of one source file. A breakpoint the adapter has not verified yet
    /// is reported as such; it is never treated as set. Conditions and hit counts are sent as
    /// given, which both GDB and lldb-dap honor.
    pub fn set_breakpoints(
        &mut self,
        path: &Path,
        breakpoints: &[Breakpoint],
    ) -> Result<Vec<BreakpointVerdict>, DapError> {
        let requests: Vec<Value> = breakpoints
            .iter()
            .map(|breakpoint| {
                let mut request = json!({ "line": breakpoint.line });
                if let Some(condition) = &breakpoint.condition {
                    request["condition"] = json!(condition);
                }
                if let Some(hit_condition) = &breakpoint.hit_condition {
                    request["hitCondition"] = json!(hit_condition);
                }
                request
            })
            .collect();

        let body = self.transport.call(
            "setBreakpoints",
            Some(json!({
                "source": { "path": path.display().to_string() },
                "breakpoints": requests,
            })),
        )?;
        Ok(list(&body, "breakpoints")
            .into_iter()
            .map(verdict)
            .collect())
    }

    pub fn resume(&mut self, step: Step, thread_id: i64) -> Result<Stop, DapError> {
        self.transport
            .call(step.command(), Some(json!({ "threadId": thread_id })))?;
        self.wait_for_stop()
    }

    pub fn pause(&mut self, thread_id: i64) -> Result<Stop, DapError> {
        self.transport
            .call("pause", Some(json!({ "threadId": thread_id })))?;
        self.wait_for_stop()
    }

    /// At most `levels` frames. The bound is enforced here because the adapter may ignore it.
    pub fn stack_trace(&mut self, thread_id: i64, levels: u32) -> Result<Vec<Frame>, DapError> {
        let body = self.transport.call(
            "stackTrace",
            Some(json!({
                "threadId": thread_id,
                "startFrame": 0,
                "levels": levels,
            })),
        )?;
        let mut frames: Vec<Frame> = list(&body, "stackFrames").into_iter().map(frame).collect();
        frames.truncate(levels as usize);
        Ok(frames)
    }

    pub fn scopes(&mut self, frame_id: i64) -> Result<Vec<Scope>, DapError> {
        let body = self
            .transport
            .call("scopes", Some(json!({ "frameId": frame_id })))?;
        Ok(list(&body, "scopes").into_iter().map(scope).collect())
    }

    /// At most `count` variables, and their children only when their reference is asked for.
    /// The bound is enforced here because the adapter may ignore it.
    pub fn variables(
        &mut self,
        variables_reference: i64,
        count: u32,
    ) -> Result<Vec<Variable>, DapError> {
        let body = self.transport.call(
            "variables",
            Some(json!({
                "variablesReference": variables_reference,
                "start": 0,
                "count": count,
            })),
        )?;
        let mut variables: Vec<Variable> =
            list(&body, "variables").into_iter().map(variable).collect();
        variables.truncate(count as usize);
        Ok(variables)
    }
}

fn list(body: &Value, key: &str) -> Vec<Value> {
    body.get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

fn number(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or_default()
}

fn verdict(value: Value) -> BreakpointVerdict {
    BreakpointVerdict {
        id: value.get("id").and_then(Value::as_i64),
        verified: value
            .get("verified")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        line: value
            .get("line")
            .and_then(Value::as_u64)
            .map(|line| line as u32),
        message: text(&value, "message").or_else(|| text(&value, "reason")),
    }
}

fn frame(value: Value) -> Frame {
    Frame {
        id: number(&value, "id"),
        name: text(&value, "name").unwrap_or_default(),
        source: value
            .get("source")
            .and_then(|source| source.get("path"))
            .and_then(Value::as_str)
            .map(PathBuf::from),
        line: value
            .get("line")
            .and_then(Value::as_u64)
            .unwrap_or_default() as u32,
        column: value
            .get("column")
            .and_then(Value::as_u64)
            .unwrap_or_default() as u32,
    }
}

fn scope(value: Value) -> Scope {
    Scope {
        name: text(&value, "name").unwrap_or_default(),
        variables_reference: number(&value, "variablesReference"),
        expensive: value
            .get("expensive")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

fn variable(value: Value) -> Variable {
    Variable {
        name: text(&value, "name").unwrap_or_default(),
        value: text(&value, "value").unwrap_or_default(),
        type_name: text(&value, "type"),
        variables_reference: number(&value, "variablesReference"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_keep_their_source_and_line() {
        let body = json!({ "stackFrames": [
            { "id": 0, "name": "main", "line": 8, "column": 5,
              "source": { "path": "/work/main.c" } },
            { "id": 1, "name": "run" }
        ]});
        let frames: Vec<Frame> = list(&body, "stackFrames").into_iter().map(frame).collect();
        assert_eq!(frames[0].name, "main");
        assert_eq!(frames[0].line, 8);
        assert_eq!(frames[0].source.as_deref(), Some(Path::new("/work/main.c")));
        assert_eq!(frames[1].source, None);
        assert_eq!(frames[1].line, 0);
    }

    #[test]
    fn scopes_expose_the_reference_used_to_read_them() {
        let body = json!({ "scopes": [
            { "name": "Locals", "variablesReference": 1, "expensive": false },
            { "name": "Registers", "variablesReference": 2, "expensive": true }
        ]});
        let scopes: Vec<Scope> = list(&body, "scopes").into_iter().map(scope).collect();
        assert_eq!(scopes[0].name, "Locals");
        assert_eq!(scopes[0].variables_reference, 1);
        assert!(!scopes[0].expensive);
        assert!(scopes[1].expensive);
    }

    #[test]
    fn a_variable_keeps_the_reference_for_its_children() {
        let body = json!({ "variables": [
            { "name": "p", "value": "", "variablesReference": 4 },
            { "name": "ptr", "value": "0x7fffffffe250", "variablesReference": 5 },
            { "name": "sum", "value": "1", "type": "int", "variablesReference": 0 }
        ]});
        let variables: Vec<Variable> = list(&body, "variables").into_iter().map(variable).collect();
        assert_eq!(variables[0].name, "p");
        assert_eq!(variables[0].variables_reference, 4);
        assert_eq!(variables[1].value, "0x7fffffffe250");
        assert_eq!(variables[2].type_name.as_deref(), Some("int"));
        assert_eq!(variables[2].variables_reference, 0);
    }

    #[test]
    fn a_pending_breakpoint_is_reported_as_unverified_with_its_reason() {
        let body = json!({ "breakpoints": [
            { "id": 1, "verified": false, "reason": "pending" },
            { "id": 2, "verified": true, "line": 10 }
        ]});
        let verdicts: Vec<BreakpointVerdict> = list(&body, "breakpoints")
            .into_iter()
            .map(verdict)
            .collect();
        assert!(!verdicts[0].verified);
        assert_eq!(verdicts[0].id, Some(1));
        assert_eq!(verdicts[0].message.as_deref(), Some("pending"));
        assert!(verdicts[1].verified);
        assert_eq!(verdicts[1].line, Some(10));
    }
}
