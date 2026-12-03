//! Ordered, provenance-bound observations of a running program.
//!
//! A datum is recorded with how it came to be known, never promoted afterwards: what was read from
//! the debugger stays `Observed`, an interpretation of those bytes stays `Derived`, and a concept
//! the adapter cannot see is recorded as `Unavailable` with the reason instead of a guess.

/// How a recorded datum came to be known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Provenance {
    Observed,
    /// Computed from the named observations by a deterministic, documented rule.
    Derived {
        rule: String,
        inputs: Vec<u64>,
    },
    Inferred {
        basis: String,
    },
    Unavailable {
        reason: String,
    },
    Unreconstructable {
        reason: String,
    },
}

/// Where a datum came from: which session, build, source, thread, and frame produced it, and which
/// request asked for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub session: u64,
    pub build: Option<String>,
    pub source: Option<String>,
    pub thread: Option<i64>,
    pub frame: Option<i64>,
    pub request: Option<i64>,
}

impl Origin {
    pub fn new(session: u64) -> Self {
        Self {
            session,
            build: None,
            source: None,
            thread: None,
            frame: None,
            request: None,
        }
    }
}

/// Which stream a line of output came from. GDB reports the debuggee's stderr as `stdout`, so Alpha
/// records `Undistinguished` rather than claiming an attribution it cannot verify.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputStream {
    Stdout,
    Stderr,
    Undistinguished,
}

/// What the adapter reported, before any language interpretation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DebuggerEvent {
    Output {
        channel: String,
        text: String,
    },
    Stopped {
        reason: String,
    },
    Breakpoint {
        reason: String,
        id: Option<i64>,
        verified: bool,
        line: Option<u32>,
    },
    Memory {
        address: u64,
        bytes: Vec<u8>,
        unreadable: usize,
    },
    Exited {
        code: Option<i32>,
    },
}

/// A recorded observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    Output {
        stream: OutputStream,
        text: String,
    },
    Stopped {
        reason: String,
    },
    Breakpoint {
        reason: String,
        id: Option<i64>,
        verified: bool,
        line: Option<u32>,
    },
    Frame {
        name: String,
        source: Option<String>,
        line: u32,
    },
    Memory {
        address: u64,
        bytes: Vec<u8>,
        unreadable: usize,
    },
    Scalar {
        value: i64,
        width: u8,
        signed: bool,
    },
    Exited {
        code: Option<i32>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub sequence: u64,
    pub origin: Origin,
    pub provenance: Provenance,
    pub payload: Payload,
}

/// A runtime concept an adapter either observes, derives, or cannot see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Concept {
    CallStack,
    Threads,
    Locals,
    Globals,
    Aggregates,
    PointerAddresses,
    RawMemoryBytes,
    /// Integers read out of observed bytes. The bytes are observed; the value is derived.
    TypedValues,
    OutputText,
    OutputAttribution,
    StreamAttribution,
    ExitStatus,
    PointerValidity,
    ObjectLifetime,
    HeapOwnership,
    Aliasing,
    DanglingPointer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coverage {
    Observed,
    Derived(&'static str),
    Unavailable(&'static str),
}

/// What one adapter can and cannot see. Recorded with every observation log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConceptCoverage {
    entries: Vec<(Concept, Coverage)>,
}

impl ConceptCoverage {
    pub fn new(entries: Vec<(Concept, Coverage)>) -> Self {
        Self { entries }
    }

    pub fn get(&self, concept: Concept) -> Option<Coverage> {
        self.entries
            .iter()
            .find(|(declared, _)| *declared == concept)
            .map(|(_, coverage)| *coverage)
    }

    pub fn is_observed(&self, concept: Concept) -> bool {
        self.get(concept) == Some(Coverage::Observed)
    }

    pub fn iter(&self) -> impl Iterator<Item = (Concept, Coverage)> + '_ {
        self.entries.iter().copied()
    }
}

/// Turns a debugger event into language-level observations and declares what it can see.
pub trait ObservationAdapter {
    fn language(&self) -> &'static str;

    fn coverage(&self) -> ConceptCoverage;

    /// `None` when the event is not a program observation, such as adapter telemetry.
    fn normalize(&self, event: &DebuggerEvent) -> Option<Payload>;
}

/// Append-only, arrival-ordered record of a debug session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservationLog {
    session: u64,
    language: &'static str,
    build: Option<String>,
    coverage: ConceptCoverage,
    observations: Vec<Observation>,
}

impl ObservationLog {
    pub fn new(session: u64, build: Option<String>, adapter: &dyn ObservationAdapter) -> Self {
        Self {
            session,
            language: adapter.language(),
            build,
            coverage: adapter.coverage(),
            observations: Vec::new(),
        }
    }

    /// Records an adapter event and returns its sequence number, or `None` when the adapter
    /// considers it telemetry.
    pub fn record(
        &mut self,
        adapter: &dyn ObservationAdapter,
        origin: &Origin,
        event: &DebuggerEvent,
    ) -> Option<u64> {
        let payload = adapter.normalize(event)?;
        Some(self.record_observed(origin, payload))
    }

    pub fn record_observed(&mut self, origin: &Origin, payload: Payload) -> u64 {
        self.push(origin, Provenance::Observed, payload)
    }

    pub fn push(&mut self, origin: &Origin, provenance: Provenance, payload: Payload) -> u64 {
        let sequence = self.observations.len() as u64;
        self.observations.push(Observation {
            sequence,
            origin: Origin {
                build: origin.build.clone().or_else(|| self.build.clone()),
                ..origin.clone()
            },
            provenance,
            payload,
        });
        sequence
    }

    /// Reads a signed or unsigned integer out of bytes that were already observed. The result is
    /// `Derived`: the bytes are what the debugger returned, this is an interpretation of them.
    ///
    /// shortcut: little-endian only; revisit for a big-endian target.
    pub fn derive_scalar(
        &mut self,
        source: u64,
        offset: usize,
        width: u8,
        signed: bool,
    ) -> Option<u64> {
        let width = usize::from(width);
        if width == 0 || width > 8 {
            return None;
        }

        let (address, origin, bytes) = match self.observations.get(source as usize) {
            Some(observation) if observation.sequence == source => match &observation.payload {
                Payload::Memory { address, bytes, .. } => (
                    *address,
                    observation.origin.clone(),
                    bytes.get(offset..offset.checked_add(width)?)?.to_vec(),
                ),
                _ => return None,
            },
            _ => return None,
        };

        let mut raw = 0u64;
        for (index, byte) in bytes.iter().enumerate() {
            raw |= u64::from(*byte) << (index * 8);
        }
        let value = if signed && width < 8 && raw & (1 << (width * 8 - 1)) != 0 {
            (raw | (u64::MAX << (width * 8))) as i64
        } else {
            raw as i64
        };

        Some(self.push(
            &Origin {
                source: Some(format!("{address:#x}")),
                ..origin
            },
            Provenance::Derived {
                rule: format!("little-endian {width}-byte integer"),
                inputs: vec![source],
            },
            Payload::Scalar {
                value,
                width: width as u8,
                signed,
            },
        ))
    }

    pub fn observations(&self) -> &[Observation] {
        &self.observations
    }

    pub fn coverage(&self) -> &ConceptCoverage {
        &self.coverage
    }

    pub fn language(&self) -> &'static str {
        self.language
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Stub {
        coverage: ConceptCoverage,
    }

    impl ObservationAdapter for Stub {
        fn language(&self) -> &'static str {
            "c"
        }

        fn coverage(&self) -> ConceptCoverage {
            self.coverage.clone()
        }

        fn normalize(&self, event: &DebuggerEvent) -> Option<Payload> {
            match event {
                DebuggerEvent::Memory {
                    address,
                    bytes,
                    unreadable,
                } => Some(Payload::Memory {
                    address: *address,
                    bytes: bytes.clone(),
                    unreadable: *unreadable,
                }),
                _ => None,
            }
        }
    }

    fn stub() -> Stub {
        Stub {
            coverage: ConceptCoverage::new(vec![
                (Concept::RawMemoryBytes, Coverage::Observed),
                (
                    Concept::PointerValidity,
                    Coverage::Unavailable("a read of a stale address still returns bytes"),
                ),
            ]),
        }
    }

    #[test]
    fn a_derived_scalar_names_its_source_and_stays_derived() {
        let mut log = ObservationLog::new(1, None, &stub());
        let origin = Origin::new(1);
        let memory = log.record(
            &stub(),
            &origin,
            &DebuggerEvent::Memory {
                address: 0x1000,
                bytes: vec![42, 0, 0, 0],
                unreadable: 0,
            },
        );

        let sequence = log.derive_scalar(memory.expect("the memory event is recorded"), 0, 4, true);
        let derived = &log.observations()[sequence.expect("the scalar is derived") as usize];

        assert_eq!(
            derived.payload,
            Payload::Scalar {
                value: 42,
                width: 4,
                signed: true
            }
        );
        assert_eq!(
            derived.provenance,
            Provenance::Derived {
                rule: "little-endian 4-byte integer".to_string(),
                inputs: vec![memory.expect("a sequence")],
            }
        );
        assert_eq!(log.observations()[0].provenance, Provenance::Observed);
    }

    #[test]
    fn a_derived_scalar_is_refused_when_the_bytes_do_not_reach_it() {
        let mut log = ObservationLog::new(1, None, &stub());
        let memory = log
            .record(
                &stub(),
                &Origin::new(1),
                &DebuggerEvent::Memory {
                    address: 0x1000,
                    bytes: vec![1, 2],
                    unreadable: 0,
                },
            )
            .expect("a sequence");

        assert_eq!(log.derive_scalar(memory, 0, 4, true), None);
        assert_eq!(log.derive_scalar(memory, 1, 2, false), None);
        assert_eq!(log.derive_scalar(99, 0, 1, false), None);
        assert_eq!(log.observations().len(), 1);
    }

    #[test]
    fn a_signed_scalar_is_sign_extended() {
        let mut log = ObservationLog::new(1, None, &stub());
        let memory = log
            .record(
                &stub(),
                &Origin::new(1),
                &DebuggerEvent::Memory {
                    address: 0x1000,
                    bytes: vec![0xff, 0xff, 0xff, 0xff],
                    unreadable: 0,
                },
            )
            .expect("a sequence");

        let sequence = log
            .derive_scalar(memory, 0, 4, true)
            .expect("a derived scalar");
        assert_eq!(
            log.observations()[sequence as usize].payload,
            Payload::Scalar {
                value: -1,
                width: 4,
                signed: true
            }
        );
    }

    #[test]
    fn sequences_follow_arrival_order_and_the_build_is_filled_in() {
        let mut log = ObservationLog::new(7, Some("debug/demo".to_string()), &stub());
        let origin = Origin::new(7);
        let first = log.record(
            &stub(),
            &origin,
            &DebuggerEvent::Memory {
                address: 1,
                bytes: vec![0],
                unreadable: 0,
            },
        );
        let second = log.record(
            &stub(),
            &origin,
            &DebuggerEvent::Memory {
                address: 2,
                bytes: vec![0],
                unreadable: 0,
            },
        );

        assert_eq!((first, second), (Some(0), Some(1)));
        assert!(log
            .observations()
            .iter()
            .all(|observation| observation.origin.build.as_deref() == Some("debug/demo")));
        assert_eq!(log.language(), "c");
    }

    #[test]
    fn a_concept_the_adapter_cannot_see_is_declared_unavailable() {
        let coverage = stub().coverage();
        assert!(coverage.is_observed(Concept::RawMemoryBytes));
        assert_eq!(
            coverage.get(Concept::PointerValidity),
            Some(Coverage::Unavailable(
                "a read of a stale address still returns bytes"
            ))
        );
        assert_eq!(coverage.get(Concept::ObjectLifetime), None);
    }
}
