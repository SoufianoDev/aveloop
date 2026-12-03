//! T037: ordered, provenance-bound observation of a real debug session.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use aveloop::domain::observation::{
    Concept, Coverage, ObservationLog, Origin, Payload, Provenance,
};
use aveloop::domain::{
    ConfigMode, DescriptorKind, LanguageId, LanguageIdentity, Project, SourceUnit, Target,
    TargetKind,
};
use aveloop::infrastructure::debugger::{
    Adapter, Breakpoint, CLanguageAdapter, DapError, LaunchRequest, Session, Step, Stop,
    MEMORY_READ_LIMIT,
};
use aveloop::infrastructure::toolchain::{
    discover, execute, plan, BuildStatus, Cancellation, Platform,
};

const PROGRAM: &str = "\
#include <stdio.h>

int main(void) {
    int value = 42;
    int *ptr = &value;
    printf(\"before %d\\n\", *ptr);
    value = 43;
    printf(\"after %d\\n\", *ptr);
    return 7;
}
";

struct Probe {
    root: PathBuf,
    source: PathBuf,
    build: String,
}

impl Drop for Probe {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn unique_root() -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "aveloop-t037-{}-{stamp}-{sequence}",
        std::process::id()
    ))
}

fn c_project(root: &Path) -> Project {
    Project {
        name: "demo".to_string(),
        root: root.to_path_buf(),
        config_mode: Some(ConfigMode::Standalone),
        selected_target: None,
        attachments: Vec::new(),
        targets: vec![Target {
            name: "demo".to_string(),
            kind: TargetKind::Executable,
            owner: DescriptorKind::AveToml,
            entry: Some(PathBuf::from("src/main.c")),
            sources: vec![PathBuf::from("src/main.c")],
            language_hint: None,
            include_dirs: Vec::new(),
            defines: Vec::new(),
            compiler_args: Vec::new(),
            linker_args: Vec::new(),
            program_args: Vec::new(),
            working_directory: None,
            depends_on: Vec::new(),
        }],
        sources: vec![SourceUnit {
            path: PathBuf::from("src/main.c"),
            language: LanguageIdentity::Registered(LanguageId::new("c").expect("language id")),
        }],
    }
}

/// Builds the program and stops it at `line`. Returns `None` when this host has no compiler or no
/// usable adapter, so the other platforms still run.
fn stopped_at(line: u32) -> Option<(Session, Probe, i64, ObservationLog)> {
    let root = unique_root();
    std::fs::create_dir_all(root.join("src")).expect("temp dir");
    let source = root.join("src/main.c");
    std::fs::write(&source, PROGRAM).expect("source");

    let project = c_project(&root);
    let toolchain = discover(Platform::current());
    let plan = match plan(
        &project,
        &project.targets[0],
        &toolchain,
        Platform::current(),
    ) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("skipped: {error}");
            let _ = std::fs::remove_dir_all(&root);
            return None;
        }
    };
    let run = execute(&plan, &Cancellation::new());
    assert_eq!(run.status, BuildStatus::Succeeded, "{:?}", run.steps);

    let adapter = Adapter::for_toolchain(&toolchain).expect("a debugger for the selected compiler");
    let launch = LaunchRequest {
        program: plan.output.clone(),
        arguments: Vec::new(),
        working_directory: Some(root.clone()),
        stop_on_entry: false,
    };
    let mut session = match Session::open(&adapter) {
        Ok(session) => session,
        Err(DapError::Unavailable { reason }) => {
            eprintln!("skipped: {reason}");
            let _ = std::fs::remove_dir_all(&root);
            return None;
        }
        Err(error) => panic!("the adapter must open: {error}"),
    };
    session.launch(&launch).expect("launch");
    session
        .set_breakpoints(
            &source,
            &[Breakpoint {
                line,
                ..Breakpoint::default()
            }],
        )
        .expect("breakpoints");
    session.configure().expect("configurationDone");

    let mut log = ObservationLog::new(
        1,
        Some(plan.output.display().to_string()),
        &CLanguageAdapter,
    );
    let thread = match session.record_until_stop(&mut log, &CLanguageAdapter, &Origin::new(1)) {
        Ok(Stop::Stopped { thread_id, .. }) => thread_id,
        Ok(Stop::Terminated) => panic!("the program ran past the breakpoint"),
        Err(error) => panic!("the first stop must arrive: {error}"),
    };

    Some((
        session,
        Probe {
            root,
            source,
            build: plan.output.display().to_string(),
        },
        thread,
        log,
    ))
}

#[test]
fn a_session_records_output_stops_and_exit_in_arrival_order() {
    // The breakpoint sits after the first printf, so the recorded order is checkable.
    let Some((mut session, probe, thread, mut log)) = stopped_at(7) else {
        return;
    };

    let first = log.observations();
    assert!(
        first
            .iter()
            .any(|observation| matches!(observation.payload, Payload::Breakpoint { .. })),
        "the breakpoint notification must be recorded, got {first:?}"
    );
    assert!(
        first
            .iter()
            .any(|observation| matches!(observation.payload, Payload::Stopped { .. })),
        "the stop must be recorded"
    );
    assert_eq!(first[0].provenance, Provenance::Observed);
    assert_eq!(first[0].origin.session, 1);
    assert_eq!(first[0].origin.request, Some(4), "the request is recorded");
    assert_eq!(
        first[0].origin.build.as_deref(),
        Some(probe.build.as_str()),
        "every observation carries the build it came from"
    );

    let origin = Origin {
        source: Some(probe.source.display().to_string()),
        thread: Some(thread),
        ..Origin::new(1)
    };
    let stop = session
        .resume_recording(Step::Continue, thread, &mut log, &CLanguageAdapter, &origin)
        .expect("continue");
    assert_eq!(stop, Stop::Terminated);

    let observations = log.observations();
    assert!(
        observations
            .windows(2)
            .all(|pair| pair[0].sequence + 1 == pair[1].sequence),
        "sequences must follow arrival order"
    );

    let output: Vec<&str> = observations
        .iter()
        .filter_map(|observation| match &observation.payload {
            Payload::Output { text, .. } => Some(text.trim()),
            _ => None,
        })
        .collect();
    let before = output
        .iter()
        .position(|text| text.contains("before 42"))
        .expect("the program's first line must be recorded");
    let after = output
        .iter()
        .position(|text| text.contains("after 43"))
        .expect("the program's second line must be recorded");
    assert!(
        before < after,
        "the recorded order must match the program's, got {output:?}"
    );
    assert!(
        matches!(
            observations.last().map(|observation| &observation.payload),
            Some(Payload::Exited { .. })
        ),
        "the exit must be the last observation, got {observations:?}"
    );

    let exits: Vec<Option<i32>> = observations
        .iter()
        .filter_map(|observation| match &observation.payload {
            Payload::Exited { code } => Some(*code),
            _ => None,
        })
        .collect();
    assert_eq!(exits, vec![Some(7)], "the exit status must be recorded");

    assert_eq!(
        log.coverage().get(Concept::ExitStatus),
        Some(Coverage::Observed)
    );
    assert!(!log.coverage().is_observed(Concept::StreamAttribution));
    assert_eq!(log.language(), "c");
}

#[test]
fn observed_bytes_and_derived_values_stay_distinct() {
    let Some((mut session, probe, thread, mut log)) = stopped_at(6) else {
        return;
    };

    let origin = Origin {
        source: Some(probe.source.display().to_string()),
        thread: Some(thread),
        ..Origin::new(1)
    };

    let frames = session.stack_trace(thread, 1).expect("stack");
    assert_eq!(frames[0].line, 6, "the stop must be on the breakpoint line");
    log.record_observed(
        &Origin {
            frame: Some(frames[0].id),
            ..origin.clone()
        },
        Payload::Frame {
            name: frames[0].name.clone(),
            source: frames[0]
                .source
                .as_ref()
                .map(|path| path.display().to_string()),
            line: frames[0].line,
        },
    );

    let scopes = session.scopes(frames[0].id).expect("scopes");
    let locals = scopes
        .iter()
        .find(|scope| scope.name == "Locals")
        .expect("a Locals scope")
        .variables_reference;
    let variables = session.variables(locals, 100).expect("variables");
    let pointer = variables
        .iter()
        .find(|variable| variable.name == "ptr")
        .expect("ptr");
    let address =
        u64::from_str_radix(pointer.value.trim_start_matches("0x"), 16).expect("a pointer address");

    let read = session.read_memory(address, 4).expect("readMemory");
    assert_eq!(read.address, address);
    assert_eq!(
        read.bytes,
        vec![42, 0, 0, 0],
        "the value is observed as bytes"
    );
    let memory = log.record_observed(
        &origin,
        Payload::Memory {
            address: read.address,
            bytes: read.bytes.clone(),
            unreadable: read.unreadable,
        },
    );

    let derived = log
        .derive_scalar(memory, 0, 4, true)
        .expect("the bytes form an integer");
    let observation = &log.observations()[derived as usize];
    assert_eq!(
        observation.payload,
        Payload::Scalar {
            value: 42,
            width: 4,
            signed: true
        }
    );
    assert_eq!(
        observation.provenance,
        Provenance::Derived {
            rule: "little-endian 4-byte integer".to_string(),
            inputs: vec![memory],
        },
        "a derived value must name the observation it came from"
    );
    assert_eq!(
        log.observations()[memory as usize].provenance,
        Provenance::Observed
    );

    // A request over the limit must never come back with more than the limit. MinGW GDB rejects a
    // read that runs into unmapped memory where Linux GDB returns fewer bytes, so both answers are
    // recorded: bytes stay observed, a refusal stays unavailable.
    match session.read_memory(address, 100_000) {
        Ok(bounded) => assert!(
            bounded.bytes.len() <= MEMORY_READ_LIMIT as usize,
            "a memory read must stay bounded, got {} bytes",
            bounded.bytes.len()
        ),
        Err(error) => {
            let sequence = log.push(
                &origin,
                Provenance::Unavailable {
                    reason: error.to_string(),
                },
                Payload::Memory {
                    address,
                    bytes: Vec::new(),
                    unreadable: 0,
                },
            );
            assert!(matches!(
                log.observations()[sequence as usize].provenance,
                Provenance::Unavailable { .. }
            ));
        }
    }

    assert!(log.coverage().is_observed(Concept::RawMemoryBytes));
    assert!(matches!(
        log.coverage().get(Concept::PointerValidity),
        Some(Coverage::Unavailable(reason)) if !reason.is_empty()
    ));
}
