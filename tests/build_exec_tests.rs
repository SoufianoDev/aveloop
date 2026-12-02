//! T031: build process execution, cancellation, capture, exit status, and cleanup.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use aveloop::domain::{
    ConfigMode, DescriptorKind, LanguageId, LanguageIdentity, Project, SourceUnit, Target,
    TargetKind,
};
use aveloop::infrastructure::toolchain::{
    discover, execute, plan, BuildPlan, BuildProvenance, BuildStatus, BuildStep, Cancellation,
    CompilerFamily, Failure, Phase, Platform, Severity, StepOutcome,
};
// Used only by the bounded-capture test, which does not build on Windows.
#[cfg(unix)]
use aveloop::infrastructure::toolchain::CAPTURE_LIMIT;

fn unique_root() -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "aveloop-t031-{}-{stamp}-{sequence}",
        std::process::id()
    ))
}

fn plan_with(root: &std::path::Path, steps: Vec<BuildStep>) -> BuildPlan {
    BuildPlan {
        target: "demo".to_string(),
        steps,
        directories: vec![root.join("build")],
        output: root.join("build/demo"),
        provenance: BuildProvenance {
            config_mode: ConfigMode::Standalone,
            target: "demo".to_string(),
            entry: None,
            compiler_family: CompilerFamily::Gnu,
            compiler_version: "test".to_string(),
            link_driver: PathBuf::from("test"),
            standards: vec!["c17".to_string()],
            sources: Vec::new(),
        },
    }
}

fn step(program: &str, arguments: &[&str]) -> BuildStep {
    BuildStep {
        program: PathBuf::from(program),
        arguments: arguments
            .iter()
            .map(|argument| argument.to_string())
            .collect(),
    }
}

fn success_step() -> BuildStep {
    if cfg!(windows) {
        step("cmd", &["/C", "exit", "0"])
    } else {
        step("true", &[])
    }
}

fn failure_step() -> BuildStep {
    if cfg!(windows) {
        step("cmd", &["/C", "exit", "3"])
    } else {
        step("sh", &["-c", "exit 3"])
    }
}

fn long_running_step() -> BuildStep {
    if cfg!(windows) {
        step("cmd", &["/C", "ping", "-n", "60", "127.0.0.1"])
    } else {
        step("sleep", &["60"])
    }
}

#[test]
fn a_failing_step_stops_the_build_and_reports_its_exit_status() {
    let root = unique_root();
    let plan = plan_with(&root, vec![failure_step(), success_step()]);

    let run = execute(&plan, &Cancellation::new());

    assert_eq!(run.status, BuildStatus::Failed);
    assert_eq!(run.steps.len(), 1, "the second step must not run");
    match &run.steps[0].outcome {
        StepOutcome::Exited(status) => assert_eq!(status.code(), Some(3)),
        other => panic!("unexpected outcome: {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn stdout_and_stderr_are_captured_separately() {
    let root = unique_root();
    let step = if cfg!(windows) {
        step(
            "powershell",
            &[
                "-NoProfile",
                "-Command",
                "[Console]::Out.WriteLine('out'); [Console]::Error.WriteLine('err')",
            ],
        )
    } else {
        step("sh", &["-c", "echo out; echo err 1>&2"])
    };
    let plan = plan_with(&root, vec![step]);

    let run = execute(&plan, &Cancellation::new());

    assert_eq!(run.status, BuildStatus::Succeeded, "{:?}", run.steps);
    assert!(
        run.steps[0].stdout.contains("out"),
        "{:?}",
        run.steps[0].stdout
    );
    assert!(
        run.steps[0].stderr.contains("err"),
        "{:?}",
        run.steps[0].stderr
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn cancellation_stops_a_running_step_and_returns_promptly() {
    let root = unique_root();
    let plan = plan_with(&root, vec![long_running_step()]);
    let cancellation = Arc::new(Cancellation::new());

    let worker = {
        let plan = plan.clone();
        let cancellation = Arc::clone(&cancellation);
        std::thread::spawn(move || execute(&plan, &cancellation))
    };

    std::thread::sleep(Duration::from_millis(200));
    let cancelled_at = Instant::now();
    cancellation.cancel();
    let run = worker.join().expect("worker");

    assert_eq!(run.status, BuildStatus::Cancelled);
    assert_eq!(run.steps.len(), 1);
    assert_eq!(run.steps[0].outcome, StepOutcome::Cancelled);
    assert!(
        cancelled_at.elapsed() < Duration::from_secs(10),
        "cancellation took {:?}",
        cancelled_at.elapsed()
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_failed_build_removes_a_stale_output() {
    let root = unique_root();
    let plan = plan_with(&root, vec![failure_step()]);
    std::fs::create_dir_all(root.join("build")).expect("build dir");
    std::fs::write(&plan.output, b"stale binary").expect("stale output");

    let run = execute(&plan, &Cancellation::new());

    assert_eq!(run.status, BuildStatus::Failed);
    assert!(
        !plan.output.exists(),
        "a failed build must not leave an executable that looks current"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_program_that_cannot_start_is_reported_not_ignored() {
    let root = unique_root();
    let missing = root.join("no-such-compiler");
    let plan = plan_with(
        &root,
        vec![BuildStep {
            program: missing,
            arguments: Vec::new(),
        }],
    );

    let run = execute(&plan, &Cancellation::new());

    assert!(
        matches!(run.status, BuildStatus::CouldNotStart { .. }),
        "{:?}",
        run.status
    );
    assert_eq!(run.steps.len(), 1);
    assert!(matches!(
        run.steps[0].outcome,
        StepOutcome::CouldNotStart(_)
    ));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_plan_directories_are_created_before_the_first_step() {
    let root = unique_root();
    let plan = plan_with(&root, vec![success_step()]);
    assert!(!plan.directories[0].exists());

    let run = execute(&plan, &Cancellation::new());

    assert_eq!(run.status, BuildStatus::Succeeded, "{:?}", run.steps);
    assert!(plan.directories[0].is_dir());
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn capture_is_bounded_and_says_so() {
    let root = unique_root();
    let plan = plan_with(&root, vec![step("sh", &["-c", "yes x | head -c 3000000"])]);

    let run = execute(&plan, &Cancellation::new());

    assert_eq!(run.status, BuildStatus::Succeeded);
    let stdout = &run.steps[0].stdout;
    assert!(
        stdout.contains("[output truncated by AveLoop]"),
        "{}",
        stdout.len()
    );
    assert!(stdout.len() <= CAPTURE_LIMIT + 64, "{}", stdout.len());
    let _ = std::fs::remove_dir_all(&root);
}

fn c_project(root: &std::path::Path) -> Project {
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
fn a_real_c17_build_produces_a_runnable_binary() {
    let root = unique_root();
    std::fs::create_dir_all(root.join("src")).expect("temp dir");
    std::fs::write(
        root.join("src/main.c"),
        "#include <stdio.h>\nint main(void) { printf(\"built\\n\"); return 0; }\n",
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
    assert!(plan.output.is_file());
    let output = std::process::Command::new(&plan.output)
        .output()
        .expect("run binary");
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "built");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_real_compile_error_is_a_build_failure_with_a_located_diagnostic() {
    let root = unique_root();
    std::fs::create_dir_all(root.join("src")).expect("temp dir");
    std::fs::write(
        root.join("src/main.c"),
        "int main(void) { return unknown_identifier; }\n",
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

    assert_eq!(run.status, BuildStatus::Failed, "{:?}", run.steps);
    assert!(
        !plan.output.exists(),
        "a failed build must not leave an executable"
    );

    let failure = Failure::from_build(&run).expect("a failed build is a failure");
    assert_eq!(failure.phase, Phase::Build);
    let error = failure
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.severity == Severity::Error)
        .expect("the compiler error must be parsed");
    let location = error.location.as_ref().expect("a source location");
    assert!(location.path.ends_with("main.c"), "{:?}", location.path);
    assert_eq!(location.line, 1);

    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn cancellation_does_not_wait_for_grandchildren_holding_the_pipe() {
    let root = unique_root();
    // `sh` leaves `sleep` and `cat` running with the inherited pipe, which is what a Windows
    // compiler does with cc1/as/ld.
    let plan = plan_with(&root, vec![step("sh", &["-c", "sleep 60 | cat"])]);
    let cancellation = Arc::new(Cancellation::new());

    let worker = {
        let plan = plan.clone();
        let cancellation = Arc::clone(&cancellation);
        std::thread::spawn(move || execute(&plan, &cancellation))
    };

    std::thread::sleep(Duration::from_millis(200));
    let cancelled_at = Instant::now();
    cancellation.cancel();
    let run = worker.join().expect("worker");

    assert_eq!(run.status, BuildStatus::Cancelled);
    assert!(
        cancelled_at.elapsed() < Duration::from_secs(10),
        "cancellation took {:?}",
        cancelled_at.elapsed()
    );
    let _ = std::fs::remove_dir_all(&root);
}
