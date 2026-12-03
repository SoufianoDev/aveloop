//! T035: DAP framing, request correlation, adapter selection, and a real session lifecycle.

use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use aveloop::domain::{
    ConfigMode, DescriptorKind, LanguageId, LanguageIdentity, Project, SourceUnit, Target,
    TargetKind,
};
use aveloop::infrastructure::debugger::{
    Adapter, DapError, Incoming, LaunchRequest, Session, Stop, Transport,
};
use aveloop::infrastructure::toolchain::{
    discover, execute, plan, BuildStatus, Cancellation, CompilerFamily, Platform,
};

fn frame(message: serde_json::Value) -> Vec<u8> {
    let text = serde_json::to_string(&message).expect("json");
    format!("Content-Length: {}\r\n\r\n{text}", text.len()).into_bytes()
}

fn transport(input: Vec<u8>) -> Transport<BufReader<Cursor<Vec<u8>>>, Vec<u8>> {
    Transport::new(BufReader::new(Cursor::new(input)), Vec::new())
}

fn unique_root() -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "aveloop-t035-{}-{stamp}-{sequence}",
        std::process::id()
    ))
}

#[test]
fn a_request_is_framed_with_its_byte_length() {
    let mut transport = transport(Vec::new());
    let seq = transport
        .send(
            "initialize",
            Some(serde_json::json!({ "clientID": "aveloop" })),
        )
        .expect("send");

    let (_, written) = transport.into_parts();
    let text = String::from_utf8(written).expect("utf8");
    let (header, body) = text.split_once("\r\n\r\n").expect("framed message");
    let length: usize = header
        .strip_prefix("Content-Length: ")
        .expect("length header")
        .parse()
        .expect("length");
    assert_eq!(length, body.len());

    let message: serde_json::Value = serde_json::from_str(body).expect("json body");
    assert_eq!(message["seq"], seq);
    assert_eq!(message["type"], "request");
    assert_eq!(message["command"], "initialize");
    assert_eq!(message["arguments"]["clientID"], "aveloop");
}

#[test]
fn a_response_is_matched_to_its_request_and_events_are_kept() {
    let input = [
        frame(serde_json::json!({
            "seq": 1, "type": "event", "event": "output",
            "body": { "category": "stdout", "output": "hello\n" }
        })),
        frame(serde_json::json!({
            "seq": 2, "type": "response", "request_seq": 1, "success": true,
            "command": "initialize", "body": { "supportsConfigurationDoneRequest": true }
        })),
    ]
    .concat();

    let mut transport = transport(input);
    let body = transport.call("initialize", None).expect("response");
    assert_eq!(body["supportsConfigurationDoneRequest"], true);

    match transport.read().expect("kept event") {
        Incoming::Event { event, body } => {
            assert_eq!(event, "output");
            assert_eq!(body["output"], "hello\n");
        }
        other => panic!("expected the event to be kept, got {other:?}"),
    }
}

#[test]
fn a_rejected_request_reports_the_adapter_message() {
    let input = frame(serde_json::json!({
        "seq": 1, "type": "response", "request_seq": 1, "success": false,
        "command": "launch", "message": "no such program"
    }));

    let mut transport = transport(input);
    match transport.call("launch", None) {
        Err(DapError::Rejected { command, message }) => {
            assert_eq!(command, "launch");
            assert_eq!(message, "no such program");
        }
        other => panic!("expected a rejection, got {other:?}"),
    }
}

#[test]
fn a_closed_stream_is_reported_rather_than_hanging() {
    let mut transport = transport(Vec::new());
    assert!(matches!(
        transport.call("initialize", None),
        Err(DapError::Closed)
    ));
}

#[test]
fn the_adapter_matches_the_platform_and_compiler_family() {
    assert_eq!(
        Adapter::for_platform(Platform::Linux, None)
            .expect("gdb on Linux")
            .program(),
        Path::new("gdb")
    );
    assert_eq!(
        Adapter::for_platform(Platform::MacOs, None)
            .expect("lldb-dap on macOS")
            .program(),
        Path::new("lldb-dap")
    );
    assert_eq!(
        Adapter::for_platform(Platform::Windows, Some(CompilerFamily::Mingw))
            .expect("gdb on MinGW")
            .program(),
        Path::new("gdb")
    );

    let msvc = Adapter::for_platform(Platform::Windows, Some(CompilerFamily::Msvc));
    assert!(
        matches!(msvc, Err(DapError::Unavailable { .. })),
        "MSVC has no standalone DAP server, and no other debugger may be substituted"
    );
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

#[test]
fn a_real_adapter_initializes_launches_and_terminates() {
    let root = unique_root();
    std::fs::create_dir_all(root.join("src")).expect("temp dir");
    std::fs::write(
        root.join("src/main.c"),
        "#include <stdio.h>\nint main(void) { printf(\"debugged\\n\"); return 0; }\n",
    )
    .expect("source");

    let project = c_project(&root);
    let toolchain = discover(Platform::current());
    let plan = plan(
        &project,
        &project.targets[0],
        &toolchain,
        Platform::current(),
    )
    .expect("a host C compiler is required for this test");
    let run = execute(&plan, &Cancellation::new());
    assert_eq!(run.status, BuildStatus::Succeeded, "{:?}", run.steps);

    let adapter = Adapter::for_toolchain(&toolchain).expect("a debugger for the selected compiler");
    let launch = LaunchRequest {
        program: plan.output.clone(),
        arguments: Vec::new(),
        working_directory: Some(root.clone()),
        stop_on_entry: true,
    };

    let mut session = match Session::start(&adapter, &launch) {
        Ok(session) => session,
        Err(DapError::Unavailable { reason }) => {
            eprintln!("skipped: {reason}");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        Err(error) => panic!("the adapter must complete the lifecycle: {error}"),
    };

    assert!(session.capabilities().raw().is_object());
    assert!(
        !session.capabilities().step_back(),
        "reverse execution must never be assumed"
    );

    match session.wait_for_stop().expect("a stop or termination") {
        Stop::Stopped { reason, .. } => assert!(!reason.is_empty()),
        Stop::Terminated => {
            eprintln!("the adapter ran to completion instead of stopping on entry");
        }
    }

    session.terminate().expect("terminate");
    let _ = std::fs::remove_dir_all(&root);
}
