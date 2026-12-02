//! Runs a `BuildPlan` step by step, capturing output and honoring cancellation.
//!
//! The build is blocking; call it from a background executor. Cancellation is an explicit
//! handle so the UI can stop a build that is already running.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::BuildPlan;

/// Output kept per stream. A compiler that emits more is truncated, not buffered without bound.
pub const CAPTURE_LIMIT: usize = 1 << 20;

const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// How long to wait for a pipe to reach end-of-file after the child is gone.
const DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Debug, Default)]
pub struct Cancellation {
    cancelled: AtomicBool,
}

impl Cancellation {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepOutcome {
    Exited(ExitStatus),
    Cancelled,
    CouldNotStart(String),
}

#[derive(Debug, Clone)]
pub struct StepOutput {
    pub program: PathBuf,
    pub arguments: Vec<String>,
    pub outcome: StepOutcome,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildStatus {
    Succeeded,
    Failed,
    Cancelled,
    CouldNotStart { reason: String },
}

#[derive(Debug, Clone)]
pub struct BuildRun {
    pub status: BuildStatus,
    /// Executed steps, in order. The last one is the step that failed or was cancelled.
    pub steps: Vec<StepOutput>,
}

impl BuildRun {
    pub fn succeeded(&self) -> bool {
        self.status == BuildStatus::Succeeded
    }
}

/// Runs every step until one fails or the build is cancelled.
///
/// A run that does not succeed removes `plan.output`, so a stale executable can never look like
/// the result of this build.
pub fn execute(plan: &BuildPlan, cancellation: &Cancellation) -> BuildRun {
    for directory in &plan.directories {
        if let Err(error) = std::fs::create_dir_all(directory) {
            return BuildRun {
                status: BuildStatus::CouldNotStart {
                    reason: format!(
                        "could not create build directory `{}`: {error}",
                        directory.display()
                    ),
                },
                steps: Vec::new(),
            };
        }
    }

    let mut steps = Vec::with_capacity(plan.steps.len());
    let mut status = BuildStatus::Succeeded;

    for step in &plan.steps {
        if cancellation.is_cancelled() {
            status = BuildStatus::Cancelled;
            break;
        }

        let output = run_step(step, cancellation);
        let stop = match &output.outcome {
            StepOutcome::Exited(exit) if exit.success() => false,
            StepOutcome::Exited(_) => {
                status = BuildStatus::Failed;
                true
            }
            StepOutcome::Cancelled => {
                status = BuildStatus::Cancelled;
                true
            }
            StepOutcome::CouldNotStart(reason) => {
                status = BuildStatus::CouldNotStart {
                    reason: reason.clone(),
                };
                true
            }
        };
        steps.push(output);
        if stop {
            break;
        }
    }

    if status != BuildStatus::Succeeded && plan.output.exists() {
        let _ = std::fs::remove_file(&plan.output);
    }

    BuildRun { status, steps }
}

fn run_step(step: &super::BuildStep, cancellation: &Cancellation) -> StepOutput {
    let mut child = match Command::new(&step.program)
        .args(&step.arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            return StepOutput {
                program: step.program.clone(),
                arguments: step.arguments.clone(),
                outcome: StepOutcome::CouldNotStart(error.to_string()),
                stdout: String::new(),
                stderr: String::new(),
            }
        }
    };

    let stdout = child.stdout.take().map(read_pipe);
    let stderr = child.stderr.take().map(read_pipe);

    let outcome = loop {
        if cancellation.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            break StepOutcome::Cancelled;
        }
        match child.try_wait() {
            Ok(Some(status)) => break StepOutcome::Exited(status),
            Ok(None) => std::thread::sleep(POLL_INTERVAL),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                break StepOutcome::CouldNotStart(error.to_string());
            }
        }
    };

    StepOutput {
        program: step.program.clone(),
        arguments: step.arguments.clone(),
        outcome,
        stdout: stdout.as_ref().map(drain).unwrap_or_default(),
        stderr: stderr.as_ref().map(drain).unwrap_or_default(),
    }
}

struct Capture {
    buffer: Vec<u8>,
    truncated: bool,
    finished: bool,
}

/// Drains a pipe on its own thread so a full pipe can never block the child.
fn read_pipe(mut pipe: impl Read + Send + 'static) -> Arc<Mutex<Capture>> {
    let capture = Arc::new(Mutex::new(Capture {
        buffer: Vec::new(),
        truncated: false,
        finished: false,
    }));

    let writer = Arc::clone(&capture);
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => {
                    if let Ok(mut capture) = writer.lock() {
                        let room = CAPTURE_LIMIT.saturating_sub(capture.buffer.len());
                        let take = read.min(room);
                        capture.buffer.extend_from_slice(&chunk[..take]);
                        if take < read {
                            capture.truncated = true;
                        }
                    }
                }
                Err(_) => break,
            }
        }
        if let Ok(mut capture) = writer.lock() {
            capture.finished = true;
        }
    });

    capture
}

/// Takes what was captured, waiting briefly for end-of-file.
///
/// shortcut: on Windows, killing a child does not kill its children, and a grandchild keeps the
/// inherited pipe open. The reader is therefore detached after the drain window instead of
/// joined, so a cancelled build returns promptly. Upgrade to a job object when the compiler's
/// children must be killed too.
fn drain(capture: &Arc<Mutex<Capture>>) -> String {
    let deadline = Instant::now() + DRAIN_TIMEOUT;
    loop {
        let finished = capture
            .lock()
            .map(|capture| capture.finished)
            .unwrap_or(true);
        if finished || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }

    let Ok(capture) = capture.lock() else {
        return String::new();
    };
    let mut text = String::from_utf8_lossy(&capture.buffer).into_owned();
    if capture.truncated {
        text.push_str("\n[output truncated by AveLoop]");
    }
    text
}
