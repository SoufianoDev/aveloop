//! Compiler diagnostics and the phase a failure belongs to.
//!
//! Diagnostics are parsed from the captured output, not from a protocol: the same text the user
//! sees in the console is what gets a source location. The phase type lives here because the
//! first phase, build, is produced here; the launch task reuses it so a build failure can never
//! be reported as a runtime one.

use std::path::PathBuf;
use std::process::ExitStatus;

use super::exec::{BuildRun, BuildStatus, StepOutcome};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Note,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceLocation {
    pub path: PathBuf,
    pub line: u32,
    pub column: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub location: Option<SourceLocation>,
    /// The compiler's own code, such as MSVC's `C2065`, when it reports one.
    pub code: Option<String>,
    pub message: String,
}

/// Which phase of running a target failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Build,
    Launch,
    Runtime,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub phase: Phase,
    pub summary: String,
    pub diagnostics: Vec<Diagnostic>,
}

impl Failure {
    /// `None` when the build succeeded or was cancelled: cancelling is not a failure.
    pub fn from_build(run: &BuildRun) -> Option<Self> {
        let summary = match &run.status {
            BuildStatus::Succeeded | BuildStatus::Cancelled => return None,
            BuildStatus::Failed => {
                let step = run.steps.last()?;
                format!(
                    "build failed at step {}: {} {}",
                    run.steps.len(),
                    step.program.display(),
                    exit_text(&step.outcome)
                )
            }
            BuildStatus::CouldNotStart { reason } => {
                format!("the build could not start: {reason}")
            }
        };

        Some(Self {
            phase: Phase::Build,
            summary,
            diagnostics: collect(run),
        })
    }

    /// The executable could not be started, so nothing ran.
    pub fn from_launch(error: &std::io::Error) -> Self {
        Self {
            phase: Phase::Launch,
            summary: format!("the program could not start: {error}"),
            diagnostics: Vec::new(),
        }
    }

    /// The program ran and then failed. `None` for a normal exit.
    pub fn from_runtime(status: ExitStatus) -> Option<Self> {
        if status.success() {
            return None;
        }
        let detail = match status.code() {
            Some(code) => format!("exited with code {code}"),
            None => "terminated by a signal".to_string(),
        };
        Some(Self {
            phase: Phase::Runtime,
            summary: format!("the program {detail}"),
            diagnostics: Vec::new(),
        })
    }
}

/// Every diagnostic the executed steps reported, in step order.
pub fn collect(run: &BuildRun) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    for step in &run.steps {
        for line in step.stderr.lines() {
            diagnostics.extend(parse_line(line));
        }
        for line in step.stdout.lines() {
            diagnostics.extend(parse_line(line));
        }
    }
    diagnostics
}

/// Parses one line of compiler or linker output. Lines that carry no diagnostic yield nothing.
pub fn parse_line(line: &str) -> Option<Diagnostic> {
    parse_msvc(line)
        .or_else(|| parse_gnu(line))
        .or_else(|| parse_linker(line))
}

fn parse_msvc(line: &str) -> Option<Diagnostic> {
    let close = line.find("): ")?;
    let open = line[..close].rfind('(')?;
    let mut coordinates = line[open + 1..close].split(',');
    let number: u32 = coordinates.next()?.trim().parse().ok()?;
    let column = coordinates
        .next()
        .and_then(|value| value.trim().parse().ok());
    let path = line[..open].trim();
    if path.is_empty() {
        return None;
    }

    let (severity, rest) = severity_of(&line[close + 3..])?;
    let (code, message) = split_code(rest);
    Some(Diagnostic {
        severity,
        location: Some(SourceLocation {
            path: PathBuf::from(path),
            line: number,
            column,
        }),
        code,
        message,
    })
}

fn parse_gnu(line: &str) -> Option<Diagnostic> {
    const MARKERS: [(&str, Severity); 4] = [
        (": fatal error: ", Severity::Error),
        (": error: ", Severity::Error),
        (": warning: ", Severity::Warning),
        (": note: ", Severity::Note),
    ];

    let (index, severity, marker) = MARKERS
        .iter()
        .filter_map(|(marker, severity)| line.find(marker).map(|index| (index, *severity, *marker)))
        .min_by_key(|(index, _, _)| *index)?;
    let prefix = &line[..index];
    let message = line[index + marker.len()..].trim().to_string();

    Some(Diagnostic {
        severity,
        location: gnu_location(prefix),
        code: None,
        message,
    })
}

/// A GCC-style prefix is `path:line:column`, `path:line`, or just the tool name.
fn gnu_location(prefix: &str) -> Option<SourceLocation> {
    let mut parts = prefix.rsplitn(3, ':');
    let last = parts.next()?.trim();
    let middle = parts.next()?.trim();
    let rest = parts.next().map(str::trim);

    match (last.parse::<u32>(), middle.parse::<u32>()) {
        (Ok(column), Ok(line)) => rest
            .filter(|path| !path.is_empty())
            .map(|path| SourceLocation {
                path: PathBuf::from(path),
                line,
                column: Some(column),
            }),
        (Ok(line), Err(_)) => Some(SourceLocation {
            path: PathBuf::from(middle),
            line,
            column: None,
        }),
        _ => None,
    }
}

fn parse_linker(line: &str) -> Option<Diagnostic> {
    let lower = line.to_lowercase();
    if lower.contains("undefined reference") || lower.contains("unresolved external") {
        return Some(Diagnostic {
            severity: Severity::Error,
            location: None,
            code: None,
            message: line.trim().to_string(),
        });
    }
    None
}

fn severity_of(text: &str) -> Option<(Severity, &str)> {
    let lower = text.to_lowercase();
    for (prefix, severity) in [
        ("fatal error", Severity::Error),
        ("error", Severity::Error),
        ("warning", Severity::Warning),
        ("note", Severity::Note),
    ] {
        if lower.starts_with(prefix) {
            return Some((severity, text[prefix.len()..].trim_start()));
        }
    }
    None
}

fn split_code(text: &str) -> (Option<String>, String) {
    if let Some((head, tail)) = text.split_once(':') {
        let head = head.trim();
        if !head.is_empty()
            && head.starts_with(|c: char| c.is_ascii_alphabetic())
            && head.ends_with(|c: char| c.is_ascii_digit())
            && head.chars().any(|c| c.is_ascii_digit())
        {
            return (Some(head.to_string()), tail.trim().to_string());
        }
    }
    (None, text.trim().to_string())
}

fn exit_text(outcome: &StepOutcome) -> String {
    match outcome {
        StepOutcome::Exited(status) => match status.code() {
            Some(code) => format!("exited with code {code}"),
            None => "was terminated by a signal".to_string(),
        },
        StepOutcome::Cancelled => "was cancelled".to_string(),
        StepOutcome::CouldNotStart(reason) => format!("could not start: {reason}"),
    }
}
