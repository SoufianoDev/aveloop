//! Debug Adapter Protocol framing, message correlation, and error type.

use std::collections::VecDeque;
use std::io::{BufRead, Write};

use serde_json::Value;
use thiserror::Error;

const LENGTH_HEADER: &str = "Content-Length:";

#[derive(Debug, Error)]
pub enum DapError {
    #[error("the debug adapter closed the connection")]
    Closed,
    #[error("malformed message from the debug adapter: {0}")]
    Malformed(String),
    #[error("`{command}` was rejected by the debug adapter: {message}")]
    Rejected { command: String, message: String },
    #[error("no usable debug adapter: {reason}")]
    Unavailable { reason: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// One message from the adapter. Responses are matched to requests by sequence number; everything
/// else the adapter sends is an event.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Response {
        request_seq: i64,
        success: bool,
        message: Option<String>,
        body: Value,
    },
    Event {
        event: String,
        body: Value,
    },
}

impl Incoming {
    pub fn is_event(&self, name: &str) -> bool {
        matches!(self, Self::Event { event, .. } if event == name)
    }
}

/// Speaks DAP over any reader and writer, so tests can drive it without a process.
pub struct Transport<R, W> {
    reader: R,
    writer: W,
    next_seq: i64,
    pending: VecDeque<Incoming>,
}

impl<R: BufRead, W: Write> Transport<R, W> {
    pub fn new(reader: R, writer: W) -> Self {
        Self {
            reader,
            writer,
            next_seq: 1,
            pending: VecDeque::new(),
        }
    }

    pub fn send(&mut self, command: &str, arguments: Option<Value>) -> Result<i64, DapError> {
        let seq = self.next_seq;
        self.next_seq += 1;

        let mut message = serde_json::json!({ "seq": seq, "type": "request", "command": command });
        if let Some(arguments) = arguments {
            message["arguments"] = arguments;
        }
        let text = serde_json::to_string(&message)
            .map_err(|error| DapError::Malformed(error.to_string()))?;

        write!(self.writer, "{LENGTH_HEADER} {}\r\n\r\n", text.len())?;
        self.writer.write_all(text.as_bytes())?;
        self.writer.flush()?;
        Ok(seq)
    }

    /// Sends a request and returns its response body. Events that arrive first are kept, so a
    /// caller can read them afterwards in order.
    pub fn call(&mut self, command: &str, arguments: Option<Value>) -> Result<Value, DapError> {
        let seq = self.send(command, arguments)?;
        loop {
            match self.read_wire()? {
                Incoming::Response {
                    request_seq,
                    success,
                    message,
                    body,
                } if request_seq == seq => {
                    if success {
                        return Ok(body);
                    }
                    return Err(DapError::Rejected {
                        command: command.to_string(),
                        message: message.unwrap_or_default(),
                    });
                }
                other => self.pending.push_back(other),
            }
        }
    }

    /// Splits the transport back into its parts, so a test can inspect what was written.
    pub fn into_parts(self) -> (R, W) {
        (self.reader, self.writer)
    }

    /// The sequence number of the most recent request, or 0 when none was sent.
    pub fn last_request_seq(&self) -> i64 {
        self.next_seq - 1
    }

    pub fn read(&mut self) -> Result<Incoming, DapError> {
        if let Some(message) = self.pending.pop_front() {
            return Ok(message);
        }
        self.read_wire()
    }

    /// Reads the next message from the stream, ignoring anything already kept for the caller.
    fn read_wire(&mut self) -> Result<Incoming, DapError> {
        let mut length = None;
        loop {
            let mut line = String::new();
            if self.reader.read_line(&mut line)? == 0 {
                return Err(DapError::Closed);
            }
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                break;
            }
            if let Some(value) = line.strip_prefix(LENGTH_HEADER) {
                length = Some(
                    value
                        .trim()
                        .parse::<usize>()
                        .map_err(|_| DapError::Malformed(line.to_string()))?,
                );
            }
        }

        let length = length
            .ok_or_else(|| DapError::Malformed("missing Content-Length header".to_string()))?;
        let mut buffer = vec![0u8; length];
        self.reader.read_exact(&mut buffer)?;

        let value: Value = serde_json::from_slice(&buffer)
            .map_err(|error| DapError::Malformed(error.to_string()))?;
        incoming(value)
    }
}

fn incoming(value: Value) -> Result<Incoming, DapError> {
    match value.get("type").and_then(Value::as_str) {
        Some("response") => Ok(Incoming::Response {
            request_seq: value
                .get("request_seq")
                .and_then(Value::as_i64)
                .unwrap_or_default(),
            success: value
                .get("success")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            message: value
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string),
            body: value.get("body").cloned().unwrap_or(Value::Null),
        }),
        Some("event") => Ok(Incoming::Event {
            event: value
                .get("event")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            body: value.get("body").cloned().unwrap_or(Value::Null),
        }),
        _ => Err(DapError::Malformed(value.to_string())),
    }
}
