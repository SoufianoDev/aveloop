//! Platform C/C++ compiler discovery.
//!
//! Nothing here installs, downloads, or substitutes a compiler. Discovery reports what the
//! platform already provides and explains what is missing.

mod diagnostics;
mod discovery;
mod exec;
mod plan;

pub use diagnostics::{collect, parse_line, Diagnostic, Failure, Phase, Severity, SourceLocation};
pub use discovery::{candidates, discover, discover_with, guidance, Overrides, Platform};
pub use exec::{
    execute, BuildRun, BuildStatus, Cancellation, StepOutcome, StepOutput, CAPTURE_LIMIT,
};
pub use plan::{plan, BuildPlan, BuildProvenance, BuildStep, PlanError, PlannedSource};

use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    C,
    Cxx,
}

impl Language {
    /// The environment variable that explicitly selects this language's compiler.
    pub fn env_var(self) -> &'static str {
        match self {
            Self::C => "CC",
            Self::Cxx => "CXX",
        }
    }
}

/// The compiler family. It decides the language-standard flag and the debugger it pairs with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompilerFamily {
    Gnu,
    Mingw,
    Clang,
    AppleClang,
    Msvc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compiler {
    pub language: Language,
    pub family: CompilerFamily,
    /// The name or path that was invoked, for example `cc`.
    pub invoked_as: PathBuf,
    /// The file behind an alias such as `cc`, resolved before capabilities are reported.
    pub resolved: PathBuf,
    pub version: String,
    /// The machine triple the compiler targets, when it reports one.
    pub target: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryDiagnostic {
    Missing {
        language: Language,
        guidance: String,
    },
    Rejected {
        candidate: PathBuf,
        reason: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Toolchain {
    /// Working compilers in preference order, at most one per language unless explicitly configured.
    pub compilers: Vec<Compiler>,
    pub diagnostics: Vec<DiscoveryDiagnostic>,
}

impl Toolchain {
    pub fn selected(&self, language: Language) -> Option<&Compiler> {
        self.compilers
            .iter()
            .find(|compiler| compiler.language == language)
    }
}

/// Classifies a version banner. `resolved_name` breaks ties when the banner is not specific.
pub fn classify(banner: &str, resolved_name: &str) -> Option<(CompilerFamily, String)> {
    let lower = banner.to_lowercase();
    let family = if lower.contains("microsoft (r) c/c++") {
        CompilerFamily::Msvc
    } else if lower.contains("apple clang") || lower.contains("apple llvm") {
        CompilerFamily::AppleClang
    } else if lower.contains("clang") {
        CompilerFamily::Clang
    } else if lower.contains("mingw") {
        CompilerFamily::Mingw
    } else if lower.contains("gcc")
        || lower.contains("g++")
        || lower.contains("free software foundation")
    {
        CompilerFamily::Gnu
    } else {
        let name = resolved_name.to_lowercase();
        if name.contains("clang") {
            CompilerFamily::Clang
        } else if name.contains("mingw") {
            CompilerFamily::Mingw
        } else if name.contains("gcc") || name.contains("g++") {
            CompilerFamily::Gnu
        } else if name == "cl" || name == "cl.exe" {
            CompilerFamily::Msvc
        } else {
            return None;
        }
    };

    Some((family, version_token(banner)?))
}

/// Reads the first line of `-dumpmachine` output. A machine triple never contains a space.
pub fn parse_target(output: &str) -> Option<String> {
    let line = output.lines().find(|line| !line.trim().is_empty())?.trim();
    (!line.contains(' ')).then(|| line.to_string())
}

/// MSVC reports its target inside the banner, as `... Compiler Version 19.38.33135 for x64`.
pub fn parse_msvc_target(banner: &str) -> Option<String> {
    let lower = banner.to_lowercase();
    let index = lower.find(" for ")?;
    let token = banner[index + " for ".len()..].split_whitespace().next()?;
    (!token.is_empty()).then(|| token.to_string())
}

fn version_token(banner: &str) -> Option<String> {
    let lower = banner.to_lowercase();
    if let Some(index) = lower.find("version") {
        if let Some(token) = banner[index + "version".len()..].split_whitespace().next() {
            let cleaned = clean(token);
            if is_version(&cleaned) {
                return Some(cleaned);
            }
        }
    }

    banner
        .lines()
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .map(clean)
        .rfind(|token| is_version(token))
}

fn clean(token: &str) -> String {
    token
        .trim_matches(|character: char| !character.is_ascii_digit() && character != '.')
        .to_string()
}

fn is_version(token: &str) -> bool {
    token.contains('.') && token.chars().all(|c| c.is_ascii_digit() || c == '.')
}
