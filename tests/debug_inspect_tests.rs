//! T036: conditional and hit-count breakpoints, stepping, and bounded inspection.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use aveloop::domain::{
    ConfigMode, DescriptorKind, LanguageId, LanguageIdentity, Project, SourceUnit, Target,
    TargetKind,
};
use aveloop::infrastructure::debugger::{
    Adapter, Breakpoint, BreakpointVerdict, DapError, LaunchRequest, Session, Step, Stop,
};
use aveloop::infrastructure::toolchain::{
    discover, execute, plan, BuildStatus, Cancellation, Platform,
};

/// What the UI asks for at a time; every request is bounded even when the adapter ignores it.
const FRAME_LIMIT: u32 = 20;
const VARIABLE_LIMIT: u32 = 100;

const LOOP_PROGRAM: &str = "\
#include <stdio.h>

struct point { int x; int y; };

int main(void) {
    struct point p = {1, 2};
    int *ptr = &p.x;
    int sum = 0;
    for (int i = 0; i < 3; i++) {
        sum += i;
    }
    printf(\"%d %d\\n\", sum, *ptr);
    return 0;
}
";

struct Probe {
    root: PathBuf,
    source: PathBuf,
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
        "aveloop-t036-{}-{stamp}-{sequence}",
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

/// Builds the program, sets the breakpoints before configuration, and starts the session. Returns
/// `None` when this host has no compiler or no usable adapter, so other platforms still run.
fn launched(
    source: &str,
    breakpoints: &[Breakpoint],
) -> Option<(Session, Probe, Vec<BreakpointVerdict>)> {
    let root = unique_root();
    std::fs::create_dir_all(root.join("src")).expect("temp dir");
    let source_path = root.join("src/main.c");
    std::fs::write(&source_path, source).expect("source");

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
    let verdicts = session
        .set_breakpoints(&source_path, breakpoints)
        .expect("breakpoints");
    session.configure().expect("configurationDone");

    Some((
        session,
        Probe {
            root,
            source: source_path,
        },
        verdicts,
    ))
}

fn stopped(session: &mut Session) -> (String, i64) {
    match session.wait_for_stop().expect("a stop") {
        Stop::Stopped { reason, thread_id } => (reason, thread_id),
        Stop::Terminated => panic!("the program ran to completion instead of stopping"),
    }
}

#[test]
fn a_conditional_breakpoint_stops_where_the_condition_holds() {
    let Some((mut session, probe, verdicts)) = launched(
        LOOP_PROGRAM,
        &[Breakpoint {
            line: 10,
            condition: Some("i == 2".to_string()),
            hit_condition: None,
        }],
    ) else {
        return;
    };
    assert_eq!(verdicts.len(), 1);

    let (reason, thread_id) = stopped(&mut session);
    assert_eq!(reason, "breakpoint");

    let frames = session.stack_trace(thread_id, FRAME_LIMIT).expect("stack");
    assert_eq!(frames[0].line, 10);
    assert_eq!(frames[0].source.as_deref(), Some(probe.source.as_path()));

    let scopes = session.scopes(frames[0].id).expect("scopes");
    let locals = scopes
        .iter()
        .find(|scope| scope.name == "Locals")
        .expect("a Locals scope")
        .variables_reference;

    let variables = session
        .variables(locals, VARIABLE_LIMIT)
        .expect("variables");
    assert_eq!(
        variables
            .iter()
            .find(|variable| variable.name == "i")
            .expect("i")
            .value,
        "2"
    );
    assert_eq!(
        variables
            .iter()
            .find(|variable| variable.name == "sum")
            .expect("sum")
            .value,
        "1"
    );

    let aggregate = variables
        .iter()
        .find(|variable| variable.name == "p")
        .expect("p");
    assert!(
        aggregate.variables_reference > 0,
        "an aggregate must expose a reference for its children"
    );
    let children = session
        .variables(aggregate.variables_reference, VARIABLE_LIMIT)
        .expect("children");
    let names: Vec<&str> = children.iter().map(|child| child.name.as_str()).collect();
    assert_eq!(names, ["x", "y"]);

    let pointer = variables
        .iter()
        .find(|variable| variable.name == "ptr")
        .expect("ptr");
    assert!(
        pointer.value.starts_with("0x"),
        "a pointer reports its address, got {:?}",
        pointer.value
    );

    let bounded = session.variables(locals, 2).expect("bounded");
    assert!(bounded.len() <= 2, "inspection must stay bounded");
    assert_eq!(
        session
            .stack_trace(thread_id, 1)
            .expect("bounded stack")
            .len(),
        1
    );

    assert_eq!(
        session.resume(Step::Continue, thread_id).expect("continue"),
        Stop::Terminated
    );
}

#[test]
fn a_hit_count_breakpoint_skips_earlier_hits() {
    let Some((mut session, _probe, _)) = launched(
        LOOP_PROGRAM,
        &[Breakpoint {
            line: 10,
            hit_condition: Some("2".to_string()),
            ..Breakpoint::default()
        }],
    ) else {
        return;
    };

    let (_reason, thread_id) = stopped(&mut session);
    let frames = session.stack_trace(thread_id, FRAME_LIMIT).expect("stack");
    assert_eq!(frames[0].line, 10);

    let scopes = session.scopes(frames[0].id).expect("scopes");
    let locals = scopes
        .iter()
        .find(|scope| scope.name == "Locals")
        .expect("a Locals scope")
        .variables_reference;
    let variables = session
        .variables(locals, VARIABLE_LIMIT)
        .expect("variables");
    let i = variables
        .iter()
        .find(|variable| variable.name == "i")
        .expect("i");
    // The exact hit index is adapter-defined; what matters is that the first hit was skipped.
    assert_ne!(i.value, "0", "the hit condition must skip the first hit");
}

#[test]
fn stepping_moves_through_source_lines() {
    let Some((mut session, _probe, _)) = launched(
        LOOP_PROGRAM,
        &[Breakpoint {
            line: 8,
            ..Breakpoint::default()
        }],
    ) else {
        return;
    };

    let (_reason, thread_id) = stopped(&mut session);
    let mut lines = vec![session.stack_trace(thread_id, FRAME_LIMIT).expect("stack")[0].line];
    for _ in 0..2 {
        let stop = session.resume(Step::Next, thread_id).expect("step");
        assert!(
            matches!(stop, Stop::Stopped { .. }),
            "stepping must stop, got {stop:?}"
        );
        lines.push(session.stack_trace(thread_id, FRAME_LIMIT).expect("stack")[0].line);
    }

    assert_eq!(lines, [8, 9, 10], "next must advance one source line");
}
