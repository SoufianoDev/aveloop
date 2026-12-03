//! Session lifecycle over DAP: initialize, negotiate capabilities, launch, configure, terminate.

use std::io::BufReader;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout};

use serde_json::{json, Map, Value};

use super::adapter::Adapter;
use super::dap::{DapError, Incoming, Transport};

/// What to launch. Breakpoints are set between `launch` and `configure`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LaunchRequest {
    pub program: PathBuf,
    pub arguments: Vec<String>,
    pub working_directory: Option<PathBuf>,
    pub stop_on_entry: bool,
}

impl LaunchRequest {
    fn arguments(&self) -> Value {
        let mut arguments = Map::new();
        arguments.insert(
            "program".to_string(),
            json!(self.program.display().to_string()),
        );
        arguments.insert("args".to_string(), json!(self.arguments));
        arguments.insert("stopOnEntry".to_string(), json!(self.stop_on_entry));
        if let Some(directory) = &self.working_directory {
            arguments.insert("cwd".to_string(), json!(directory.display().to_string()));
        }
        Value::Object(arguments)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    Stopped { reason: String, thread_id: i64 },
    Terminated,
}

/// What the adapter said it supports. Nothing is assumed when a capability is absent.
#[derive(Debug, Clone, PartialEq)]
pub struct Capabilities {
    raw: Value,
}

impl Capabilities {
    fn new(raw: Value) -> Self {
        Self { raw }
    }

    pub fn raw(&self) -> &Value {
        &self.raw
    }

    pub fn configuration_done(&self) -> bool {
        self.flag("supportsConfigurationDoneRequest")
    }

    pub fn terminate_request(&self) -> bool {
        self.flag("supportsTerminateRequest")
    }

    /// Reverse stepping is never used: the timeline is reconstructed from recorded stops.
    pub fn step_back(&self) -> bool {
        self.flag("supportsStepBack")
    }

    fn flag(&self, name: &str) -> bool {
        self.raw.get(name).and_then(Value::as_bool).unwrap_or(false)
    }
}

/// A live adapter process and the negotiated session in front of it.
pub struct Session {
    child: Child,
    pub(super) transport: Transport<BufReader<ChildStdout>, ChildStdin>,
    capabilities: Capabilities,
    launch_seq: i64,
}

impl Session {
    /// Spawns the adapter and negotiates capabilities.
    pub fn open(adapter: &Adapter) -> Result<Self, DapError> {
        let mut child = adapter.spawn()?;
        let stdout = child.stdout.take().ok_or_else(|| DapError::Unavailable {
            reason: "the debug adapter has no standard output".to_string(),
        })?;
        let stdin = child.stdin.take().ok_or_else(|| DapError::Unavailable {
            reason: "the debug adapter has no standard input".to_string(),
        })?;
        let mut transport = Transport::new(BufReader::new(stdout), stdin);

        let body = transport.call(
            "initialize",
            Some(json!({
                "clientID": "aveloop",
                "clientName": "AveLoop",
                "adapterID": adapter.id(),
                "linesStartAt1": true,
                "columnsStartAt1": true,
                "pathFormat": "path",
                "supportsRunInTerminalRequest": false,
            })),
        )?;
        Ok(Self {
            child,
            transport,
            capabilities: Capabilities::new(body),
            launch_seq: 0,
        })
    }

    /// GDB answers `launch` only after `configurationDone`, so its response is collected later
    /// instead of waited for. `wait_for_stop` reports a rejection if one arrives.
    pub fn launch(&mut self, launch: &LaunchRequest) -> Result<(), DapError> {
        self.launch_seq = self.transport.send("launch", Some(launch.arguments()))?;
        Ok(())
    }

    /// Ends configuration, which starts the debuggee.
    pub fn configure(&mut self) -> Result<(), DapError> {
        if self.capabilities.configuration_done() {
            self.transport.call("configurationDone", None)?;
        }
        Ok(())
    }

    pub fn start(adapter: &Adapter, launch: &LaunchRequest) -> Result<Self, DapError> {
        let mut session = Self::open(adapter)?;
        session.launch(launch)?;
        session.configure()?;
        Ok(session)
    }

    pub fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    /// The sequence number of the most recent request, for observation provenance.
    pub fn last_request(&self) -> Option<i64> {
        let sequence = self.transport.last_request_seq();
        (sequence > 0).then_some(sequence)
    }

    /// The first stop or termination after configuration. Output events are ignored here; the
    /// capture task consumes them.
    pub fn wait_for_stop(&mut self) -> Result<Stop, DapError> {
        self.read_until_stop(|_, _| {})
    }

    /// Reads until the program stops or terminates, handing every event to `on_event` first.
    pub(super) fn read_until_stop(
        &mut self,
        mut on_event: impl FnMut(&str, &Value),
    ) -> Result<Stop, DapError> {
        loop {
            match self.transport.read()? {
                Incoming::Event { event, body } => {
                    on_event(&event, &body);
                    match event.as_str() {
                        "stopped" => {
                            return Ok(Stop::Stopped {
                                reason: body
                                    .get("reason")
                                    .and_then(Value::as_str)
                                    .unwrap_or("unknown")
                                    .to_string(),
                                thread_id: body
                                    .get("threadId")
                                    .and_then(Value::as_i64)
                                    .unwrap_or_default(),
                            })
                        }
                        "terminated" | "exited" => return Ok(Stop::Terminated),
                        _ => continue,
                    }
                }
                Incoming::Response {
                    request_seq,
                    success,
                    message,
                    ..
                } if request_seq == self.launch_seq && !success => {
                    return Err(DapError::Rejected {
                        command: "launch".to_string(),
                        message: message.unwrap_or_default(),
                    })
                }
                Incoming::Response { .. } => continue,
            }
        }
    }

    /// Ends the debuggee and the adapter. Both steps are best effort; the process is killed
    /// either way so no adapter is left behind.
    pub fn terminate(&mut self) -> Result<(), DapError> {
        let command = if self.capabilities.terminate_request() {
            "terminate"
        } else {
            "disconnect"
        };
        let _ = self
            .transport
            .call(command, Some(json!({ "terminateDebuggee": true })));
        self.kill();
        Ok(())
    }

    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.kill();
    }
}
