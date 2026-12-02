//! T032: compiler diagnostics with source locations, and build/launch/runtime phases.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use aveloop::infrastructure::toolchain::{
    collect, parse_line, BuildRun, BuildStatus, Failure, Phase, Severity, SourceLocation,
    StepOutcome, StepOutput,
};

fn exit_status(code: i32) -> ExitStatus {
    let mut command = if cfg!(windows) {
        let mut command = Command::new("cmd");
        command.args(["/C", "exit", &code.to_string()]);
        command
    } else {
        let mut command = Command::new("sh");
        command.args(["-c", &format!("exit {code}")]);
        command
    };
    command.status().expect("a shell is available")
}

fn step(program: &str, stdout: &str, stderr: &str) -> StepOutput {
    StepOutput {
        program: PathBuf::from(program),
        arguments: Vec::new(),
        outcome: StepOutcome::Exited(exit_status(1)),
        stdout: stdout.to_string(),
        stderr: stderr.to_string(),
    }
}

fn location(path: &str, line: u32, column: Option<u32>) -> SourceLocation {
    SourceLocation {
        path: PathBuf::from(path),
        line,
        column,
    }
}

#[test]
fn a_gcc_error_keeps_its_line_and_column() {
    let diagnostic =
        parse_line("src/main.c:12:5: error: use of undeclared identifier 'x'").expect("diagnostic");

    assert_eq!(diagnostic.severity, Severity::Error);
    assert_eq!(
        diagnostic.location,
        Some(location("src/main.c", 12, Some(5)))
    );
    assert_eq!(diagnostic.code, None);
    assert_eq!(diagnostic.message, "use of undeclared identifier 'x'");
}

#[test]
fn a_gcc_warning_without_a_column_keeps_its_line() {
    let diagnostic =
        parse_line("src/util.c:3: warning: unused variable 'scratch'").expect("diagnostic");

    assert_eq!(diagnostic.severity, Severity::Warning);
    assert_eq!(diagnostic.location, Some(location("src/util.c", 3, None)));
    assert_eq!(diagnostic.message, "unused variable 'scratch'");
}

#[test]
fn a_fatal_error_is_an_error() {
    let diagnostic = parse_line("src/main.c:1:10: fatal error: stdio.h: No such file or directory")
        .expect("diagnostic");

    assert_eq!(diagnostic.severity, Severity::Error);
    assert_eq!(
        diagnostic.location,
        Some(location("src/main.c", 1, Some(10)))
    );
}

#[test]
fn an_msvc_error_keeps_its_code_and_location() {
    let diagnostic =
        parse_line(r"C:\work\src\main.c(12,5): error C2065: 'x': undeclared identifier")
            .expect("diagnostic");

    assert_eq!(diagnostic.severity, Severity::Error);
    assert_eq!(
        diagnostic.location,
        Some(location(r"C:\work\src\main.c", 12, Some(5)))
    );
    assert_eq!(diagnostic.code.as_deref(), Some("C2065"));
    assert_eq!(diagnostic.message, "'x': undeclared identifier");
}

#[test]
fn an_msvc_warning_is_a_warning() {
    let diagnostic = parse_line(
        r"C:\work\src\main.c(4,9): warning C4101: 'unused': unreferenced local variable",
    )
    .expect("diagnostic");

    assert_eq!(diagnostic.severity, Severity::Warning);
    assert_eq!(diagnostic.code.as_deref(), Some("C4101"));
}

#[test]
fn a_windows_path_survives_parsing() {
    let diagnostic = parse_line(r"C:\src\main.c:7:2: error: expected ';'").expect("diagnostic");

    assert_eq!(
        diagnostic.location,
        Some(location(r"C:\src\main.c", 7, Some(2)))
    );
}

#[test]
fn a_linker_error_without_a_location_is_still_a_diagnostic() {
    let diagnostic = parse_line(
        "/usr/bin/ld: /tmp/main.o: in function 'main': undefined reference to 'missing'",
    )
    .expect("diagnostic");

    assert_eq!(diagnostic.severity, Severity::Error);
    assert_eq!(diagnostic.location, None);
    assert!(diagnostic.message.contains("undefined reference"));
}

#[test]
fn lines_without_a_diagnostic_are_ignored() {
    for line in [
        "gcc (Ubuntu 13.2.0-23ubuntu4) 13.2.0",
        "main.c: In function 'main':",
        "collect2: error: ld returned 1 exit status",
    ] {
        if line.contains("error:") {
            // The linker's own summary is a real error, just without a location.
            let diagnostic = parse_line(line).expect("diagnostic");
            assert_eq!(diagnostic.location, None);
        } else {
            assert_eq!(parse_line(line), None, "line: {line}");
        }
    }
}

#[test]
fn collect_reads_every_executed_step() {
    let run = BuildRun {
        status: BuildStatus::Failed,
        steps: vec![
            step(
                "cc",
                "",
                "src/a.c:1:1: warning: a warning\nsrc/a.c:2:1: error: an error",
            ),
            step("cc", "src/b.c:3:1: note: from stdout\n", ""),
        ],
    };

    let diagnostics = collect(&run);

    assert_eq!(diagnostics.len(), 3);
    assert_eq!(diagnostics[0].severity, Severity::Warning);
    assert_eq!(diagnostics[1].severity, Severity::Error);
    assert_eq!(diagnostics[2].severity, Severity::Note);
}

#[test]
fn a_failed_build_is_a_build_failure_with_diagnostics() {
    let run = BuildRun {
        status: BuildStatus::Failed,
        steps: vec![step("cc", "", "src/main.c:1:1: error: nope")],
    };

    let failure = Failure::from_build(&run).expect("failure");

    assert_eq!(failure.phase, Phase::Build);
    assert_eq!(failure.diagnostics.len(), 1);
    assert!(failure.summary.contains("cc"), "{}", failure.summary);
}

#[test]
fn a_successful_or_cancelled_build_is_not_a_failure() {
    let succeeded = BuildRun {
        status: BuildStatus::Succeeded,
        steps: vec![step("cc", "", "")],
    };
    let cancelled = BuildRun {
        status: BuildStatus::Cancelled,
        steps: vec![step("cc", "", "")],
    };

    assert_eq!(Failure::from_build(&succeeded), None);
    assert_eq!(Failure::from_build(&cancelled), None);
}

#[test]
fn a_program_that_cannot_start_is_a_launch_failure() {
    let error = Command::new(Path::new("definitely-not-a-real-program"))
        .spawn()
        .expect_err("spawning a missing program must fail");

    let failure = Failure::from_launch(&error);

    assert_eq!(failure.phase, Phase::Launch);
    assert!(failure.diagnostics.is_empty());
}

#[test]
fn a_program_that_runs_and_fails_is_a_runtime_failure() {
    let failure = Failure::from_runtime(exit_status(4)).expect("failure");

    assert_eq!(failure.phase, Phase::Runtime);
    assert!(failure.summary.contains('4'), "{}", failure.summary);
    assert_eq!(Failure::from_runtime(exit_status(0)), None);
}

#[cfg(unix)]
#[test]
fn a_real_compiler_error_becomes_a_located_diagnostic() {
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!(
        "aveloop-t032-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&root).expect("temp dir");
    let source = root.join("main.c");
    std::fs::write(&source, "int main(void) { return unknown_identifier; }\n").expect("source");

    let output = Command::new("cc")
        .arg("-fsyntax-only")
        .arg(&source)
        .output()
        .expect("a host C compiler is required for this test");
    assert!(!output.status.success(), "the sample must not compile");

    let run = BuildRun {
        status: BuildStatus::Failed,
        steps: vec![StepOutput {
            program: PathBuf::from("cc"),
            arguments: Vec::new(),
            outcome: StepOutcome::Exited(output.status),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }],
    };

    let failure = Failure::from_build(&run).expect("failure");
    assert_eq!(failure.phase, Phase::Build);

    let error = failure
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.severity == Severity::Error)
        .expect("the compiler error must be parsed");
    let location = error.location.as_ref().expect("a source location");
    assert!(location.path.ends_with("main.c"), "{:?}", location.path);
    assert_eq!(location.line, 1);
    assert!(location.column.is_some(), "{location:?}");

    let _ = std::fs::remove_dir_all(&root);
}
