//! Chooses the platform debug adapter and starts it with piped standard I/O.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use super::dap::DapError;
use crate::infrastructure::toolchain::{CompilerFamily, Language, Platform, Toolchain};

/// The adapter command. `gdb` speaks DAP with `--interpreter=dap`; `lldb-dap` speaks it natively.
pub struct Adapter {
    program: PathBuf,
    arguments: Vec<String>,
    id: &'static str,
}

impl Adapter {
    fn new(program: &str, arguments: &[&str], id: &'static str) -> Self {
        Self {
            program: PathBuf::from(program),
            arguments: arguments
                .iter()
                .map(|argument| argument.to_string())
                .collect(),
            id,
        }
    }

    /// MSVC has no standalone DAP server, and Alpha does not substitute a different debugger for
    /// the selected compiler.
    pub fn for_platform(
        platform: Platform,
        family: Option<CompilerFamily>,
    ) -> Result<Self, DapError> {
        match platform {
            Platform::MacOs => Ok(Self::new("lldb-dap", &[], "lldb")),
            Platform::Linux => Ok(Self::new("gdb", &["--interpreter=dap", "--quiet"], "gdb")),
            Platform::Windows => match family {
                Some(CompilerFamily::Msvc) => Err(DapError::Unavailable {
                    reason: "MSVC has no standalone Debug Adapter Protocol server; install \
                             MinGW-w64 with GDB or select a MinGW toolchain"
                        .to_string(),
                }),
                _ => Ok(Self::new("gdb", &["--interpreter=dap", "--quiet"], "gdb")),
            },
        }
    }

    /// The debugger that matches the discovered C compiler.
    pub fn for_toolchain(toolchain: &Toolchain) -> Result<Self, DapError> {
        let family = toolchain
            .compilers
            .iter()
            .find(|compiler| compiler.language == Language::C)
            .or_else(|| toolchain.compilers.first())
            .map(|compiler| compiler.family);
        Self::for_platform(Platform::current(), family)
    }

    pub fn program(&self) -> &std::path::Path {
        &self.program
    }

    pub fn id(&self) -> &'static str {
        self.id
    }

    pub(crate) fn spawn(&self) -> Result<Child, DapError> {
        Command::new(&self.program)
            .args(&self.arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| DapError::Unavailable {
                reason: format!("could not start `{}`: {error}", self.program.display()),
            })
    }
}
