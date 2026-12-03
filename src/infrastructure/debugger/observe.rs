//! Captures a debug session as ordered, provenance-bound observations.

use serde_json::{json, Value};

use super::dap::DapError;
use super::inspect::Step;
use super::session::{Session, Stop};
use crate::domain::observation::{
    Concept, ConceptCoverage, Coverage, DebuggerEvent, ObservationAdapter, ObservationLog, Origin,
    OutputStream, Payload,
};

/// A memory read is bounded; a caller that needs more bytes asks again.
pub const MEMORY_READ_LIMIT: u32 = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryRead {
    pub address: u64,
    pub bytes: Vec<u8>,
    /// Bytes the adapter reported as unreadable. GDB does not use this consistently: on Linux an
    /// unreadable address returns zeros with success, while MinGW rejects the whole request. Neither
    /// answer proves the address is valid.
    pub unreadable: usize,
}

/// How a C or C++ program is observed through a debug adapter.
pub struct CLanguageAdapter;

impl ObservationAdapter for CLanguageAdapter {
    fn language(&self) -> &'static str {
        "c"
    }

    fn coverage(&self) -> ConceptCoverage {
        ConceptCoverage::new(vec![
            (Concept::CallStack, Coverage::Observed),
            (Concept::Threads, Coverage::Observed),
            (Concept::Locals, Coverage::Observed),
            (
                Concept::Globals,
                Coverage::Unavailable(
                    "the adapter exposes no global scope, and reading globals needs an expression \
                     evaluator that Alpha does not use",
                ),
            ),
            (Concept::Aggregates, Coverage::Observed),
            (Concept::PointerAddresses, Coverage::Observed),
            (Concept::RawMemoryBytes, Coverage::Observed),
            (
                Concept::TypedValues,
                Coverage::Derived("an integer read out of bytes that were observed"),
            ),
            (Concept::OutputText, Coverage::Observed),
            (
                Concept::OutputAttribution,
                Coverage::Unavailable("GDB labels its own messages as program stdout"),
            ),
            (
                Concept::StreamAttribution,
                Coverage::Unavailable("GDB reports the debuggee's stderr as stdout"),
            ),
            (Concept::ExitStatus, Coverage::Observed),
            (
                Concept::PointerValidity,
                Coverage::Unavailable(
                    "a read of a stale address can return zeros without failing, so a value proves \
                     nothing about validity",
                ),
            ),
            (
                Concept::ObjectLifetime,
                Coverage::Unavailable("the adapter reports no allocation or free events over DAP"),
            ),
            (
                Concept::HeapOwnership,
                Coverage::Unavailable("ownership is not represented in the debug information"),
            ),
            (
                Concept::Aliasing,
                Coverage::Unavailable(
                    "two equal addresses do not prove one object, and two different addresses do \
                     not prove two",
                ),
            ),
            (
                Concept::DanglingPointer,
                Coverage::Unavailable(
                    "a dangling address is only known after the fact, from a fault or a crash",
                ),
            ),
        ])
    }

    fn normalize(&self, event: &DebuggerEvent) -> Option<Payload> {
        match event {
            DebuggerEvent::Output { text, .. } => Some(Payload::Output {
                stream: OutputStream::Undistinguished,
                text: text.clone(),
            }),
            DebuggerEvent::Stopped { reason } => Some(Payload::Stopped {
                reason: reason.clone(),
            }),
            DebuggerEvent::Breakpoint {
                reason,
                id,
                verified,
                line,
            } => Some(Payload::Breakpoint {
                reason: reason.clone(),
                id: *id,
                verified: *verified,
                line: *line,
            }),
            DebuggerEvent::Memory {
                address,
                bytes,
                unreadable,
            } => Some(Payload::Memory {
                address: *address,
                bytes: bytes.clone(),
                unreadable: *unreadable,
            }),
            DebuggerEvent::Exited { code } => Some(Payload::Exited { code: *code }),
        }
    }
}

impl Session {
    /// Reads at most `MEMORY_READ_LIMIT` bytes. The returned bytes are observed data; what they mean
    /// is not.
    pub fn read_memory(&mut self, address: u64, count: u32) -> Result<MemoryRead, DapError> {
        let body = self.transport.call(
            "readMemory",
            Some(json!({
                "memoryReference": format!("{address:#x}"),
                "count": count.min(MEMORY_READ_LIMIT),
            })),
        )?;

        Ok(MemoryRead {
            address: body
                .get("address")
                .and_then(Value::as_str)
                .and_then(parse_address)
                .unwrap_or(address),
            bytes: body
                .get("data")
                .and_then(Value::as_str)
                .map(decode_base64)
                .unwrap_or_default(),
            unreadable: body
                .get("unreadableBytes")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize,
        })
    }

    /// Sends a resume request and records the events that follow it.
    pub fn resume_recording(
        &mut self,
        step: Step,
        thread_id: i64,
        log: &mut ObservationLog,
        adapter: &dyn ObservationAdapter,
        origin: &Origin,
    ) -> Result<Stop, DapError> {
        self.transport
            .call(step.command(), Some(json!({ "threadId": thread_id })))?;
        self.record_until_stop(log, adapter, origin)
    }

    /// Records every event in arrival order until the program stops or terminates.
    pub fn record_until_stop(
        &mut self,
        log: &mut ObservationLog,
        adapter: &dyn ObservationAdapter,
        origin: &Origin,
    ) -> Result<Stop, DapError> {
        let request = self.last_request();
        self.read_until_stop(|event, body| {
            let Some((event, thread)) = debugger_event(event, body) else {
                return;
            };
            log.record(
                adapter,
                &Origin {
                    thread: thread.or(origin.thread),
                    request,
                    ..origin.clone()
                },
                &event,
            );
        })
    }
}

fn debugger_event(event: &str, body: &Value) -> Option<(DebuggerEvent, Option<i64>)> {
    match event {
        "output" => {
            let text = body.get("output").and_then(Value::as_str)?;
            if text.is_empty() {
                return None;
            }
            Some((
                DebuggerEvent::Output {
                    channel: body
                        .get("category")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    text: text.to_string(),
                },
                None,
            ))
        }
        "stopped" => Some((
            DebuggerEvent::Stopped {
                reason: body
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
            },
            body.get("threadId").and_then(Value::as_i64),
        )),
        "breakpoint" => {
            let breakpoint = body.get("breakpoint")?;
            Some((
                DebuggerEvent::Breakpoint {
                    reason: body
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                        .to_string(),
                    id: breakpoint.get("id").and_then(Value::as_i64),
                    verified: breakpoint
                        .get("verified")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    line: breakpoint
                        .get("line")
                        .and_then(Value::as_u64)
                        .map(|line| line as u32),
                },
                None,
            ))
        }
        "exited" => Some((
            DebuggerEvent::Exited {
                code: body
                    .get("exitCode")
                    .and_then(Value::as_i64)
                    .map(|code| code as i32),
            },
            None,
        )),
        _ => None,
    }
}

fn parse_address(text: &str) -> Option<u64> {
    let text = text.trim();
    u64::from_str_radix(text.strip_prefix("0x").unwrap_or(text), 16).ok()
}

/// The adapter encodes memory as base64; this decodes it without a dependency.
fn decode_base64(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len() * 3 / 4);
    let mut accumulator = 0u32;
    let mut bits = 0u32;

    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => continue,
        };
        accumulator = (accumulator << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((accumulator >> bits) as u8);
        }
    }

    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_decoded_from_base64() {
        assert_eq!(decode_base64("KgAAAA=="), vec![42, 0, 0, 0]);
        assert_eq!(decode_base64("AAECAwQ="), vec![0, 1, 2, 3, 4]);
        assert_eq!(decode_base64(""), Vec::<u8>::new());
    }

    #[test]
    fn an_output_event_becomes_undistinguished_text() {
        let event = DebuggerEvent::Output {
            channel: "stdout".to_string(),
            text: "hello\n".to_string(),
        };
        assert_eq!(
            CLanguageAdapter.normalize(&event),
            Some(Payload::Output {
                stream: OutputStream::Undistinguished,
                text: "hello\n".to_string(),
            })
        );
    }

    #[test]
    fn a_stop_keeps_its_thread_and_reason() {
        let body = json!({ "reason": "breakpoint", "threadId": 3 });
        let (event, thread) = debugger_event("stopped", &body).expect("a stop event");
        assert_eq!(thread, Some(3));
        assert_eq!(
            event,
            DebuggerEvent::Stopped {
                reason: "breakpoint".to_string()
            }
        );
    }

    #[test]
    fn adapter_chatter_is_not_a_program_observation() {
        assert_eq!(debugger_event("module", &json!({})), None);
        assert_eq!(
            debugger_event("output", &json!({ "category": "stdout", "output": "" })),
            None
        );
    }

    #[test]
    fn every_concept_the_adapter_cannot_see_says_why() {
        let coverage = CLanguageAdapter.coverage();
        for (concept, declared) in coverage.iter() {
            if let Coverage::Unavailable(reason) = declared {
                assert!(
                    !reason.is_empty(),
                    "{concept:?} is unavailable without a reason"
                );
            }
        }
        assert!(coverage.is_observed(Concept::CallStack));
        assert_eq!(
            coverage.get(Concept::TypedValues),
            Some(Coverage::Derived(
                "an integer read out of bytes that were observed"
            ))
        );
        assert!(!coverage.is_observed(Concept::PointerValidity));
        assert_eq!(
            coverage.get(Concept::StreamAttribution),
            Some(Coverage::Unavailable(
                "GDB reports the debuggee's stderr as stdout"
            ))
        );
    }
}
