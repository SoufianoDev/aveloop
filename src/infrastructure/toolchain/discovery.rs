//! Candidate order and process probing. The only place that runs a compiler.

use std::path::{Path, PathBuf};
use std::process::Command;

use super::{
    classify, parse_msvc_target, parse_target, Compiler, CompilerFamily, DiscoveryDiagnostic,
    Language, Toolchain,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Linux,
    MacOs,
    Windows,
}

impl Platform {
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

/// Explicit selection, normally from `CC`/`CXX`. It is never silently replaced by a default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides {
    pub cc: Option<PathBuf>,
    pub cxx: Option<PathBuf>,
}

impl Overrides {
    pub fn from_env() -> Self {
        Self {
            cc: std::env::var_os("CC")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from),
            cxx: std::env::var_os("CXX")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from),
        }
    }

    fn for_language(&self, language: Language) -> Option<&PathBuf> {
        match language {
            Language::C => self.cc.as_ref(),
            Language::Cxx => self.cxx.as_ref(),
        }
    }
}

/// The platform default order. `cc`/`c++` come first so the alias is resolved before use.
///
/// On macOS `clang` is Apple's `/usr/bin` shim: it resolves the active Xcode or Command Line
/// Tools toolchain and supplies the SDK sysroot. The toolchain binary that `xcrun --find`
/// reports must not be invoked directly, because without the shim's sysroot flags the standard
/// C++ headers are not found.
pub fn candidates(language: Language, platform: Platform) -> Vec<&'static str> {
    match (platform, language) {
        (Platform::Linux, Language::C) => vec!["cc", "gcc"],
        (Platform::Linux, Language::Cxx) => vec!["c++", "g++"],
        (Platform::MacOs, Language::C) => vec!["clang", "cc"],
        (Platform::MacOs, Language::Cxx) => vec!["clang++", "c++"],
        (Platform::Windows, Language::C) => vec!["gcc.exe", "cl.exe"],
        (Platform::Windows, Language::Cxx) => vec!["g++.exe", "cl.exe"],
    }
}

/// Official installation guidance. AveLoop never installs or downloads anything.
pub fn guidance(platform: Platform, language: Language) -> String {
    let role = match language {
        Language::C => "C",
        Language::Cxx => "C++",
    };
    let variable = language.env_var();
    match platform {
        Platform::Linux => format!(
            "No {role} compiler found. Install GCC/G++ (for example `sudo apt install build-essential`) or select one with {variable}."
        ),
        Platform::MacOs => format!(
            "No Apple Clang found for {role}. Install the Xcode Command Line Tools with `xcode-select --install`."
        ),
        Platform::Windows => format!(
            "No {role} compiler found. Install Visual Studio Build Tools (MSVC `cl.exe`) or MinGW-w64 (`gcc.exe`), then open a developer prompt, or select one with {variable}."
        ),
    }
}

pub fn discover(platform: Platform) -> Toolchain {
    discover_with(platform, Overrides::from_env())
}

pub fn discover_with(platform: Platform, overrides: Overrides) -> Toolchain {
    let mut toolchain = Toolchain::default();
    for language in [Language::C, Language::Cxx] {
        discover_language(language, platform, &overrides, &mut toolchain);
    }
    toolchain
}

fn discover_language(
    language: Language,
    platform: Platform,
    overrides: &Overrides,
    toolchain: &mut Toolchain,
) {
    if let Some(explicit) = overrides.for_language(language) {
        match probe(explicit, language) {
            Ok(compiler) => toolchain.compilers.push(compiler),
            Err(reason) => {
                // An explicit selection is never silently replaced by a platform default.
                toolchain.diagnostics.push(DiscoveryDiagnostic::Rejected {
                    candidate: explicit.clone(),
                    reason,
                });
                toolchain.diagnostics.push(DiscoveryDiagnostic::Missing {
                    language,
                    guidance: guidance(platform, language),
                });
            }
        }
        return;
    }

    for candidate in candidates(language, platform) {
        match probe(Path::new(candidate), language) {
            Ok(compiler) => {
                toolchain.compilers.push(compiler);
                return;
            }
            Err(reason) => toolchain.diagnostics.push(DiscoveryDiagnostic::Rejected {
                candidate: PathBuf::from(candidate),
                reason,
            }),
        }
    }

    toolchain.diagnostics.push(DiscoveryDiagnostic::Missing {
        language,
        guidance: guidance(platform, language),
    });
}

fn probe(candidate: &Path, language: Language) -> Result<Compiler, String> {
    let resolved = resolve(candidate)?;
    let name = resolved
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_string();
    let msvc = name.eq_ignore_ascii_case("cl") || name.eq_ignore_ascii_case("cl.exe");

    let banner = if msvc {
        run(&resolved, &[])?
    } else {
        run(&resolved, &["--version"])?
    };
    let (family, version) = classify(&banner, &name)
        .ok_or_else(|| format!("unrecognized version output from `{}`", resolved.display()))?;

    let target = if family == CompilerFamily::Msvc {
        parse_msvc_target(&banner)
    } else {
        run(&resolved, &["-dumpmachine"])
            .ok()
            .and_then(|output| parse_target(&output))
    };

    Ok(Compiler {
        language,
        family,
        invoked_as: candidate.to_path_buf(),
        resolved,
        version,
        target,
    })
}

fn run(executable: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new(executable)
        .args(args)
        .output()
        .map_err(|error| format!("could not run `{}`: {error}", executable.display()))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    if text.trim().is_empty() {
        return Err(format!("`{}` produced no output", executable.display()));
    }
    Ok(text)
}

fn resolve(candidate: &Path) -> Result<PathBuf, String> {
    let found = if candidate.components().count() > 1 || candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        search_path(candidate)
            .ok_or_else(|| format!("`{}` was not found on PATH", candidate.display()))?
    };
    let resolved = std::fs::canonicalize(&found)
        .map_err(|error| format!("could not resolve `{}`: {error}", found.display()))?;
    Ok(match resolved.to_str().and_then(strip_verbatim_prefix) {
        Some(simplified) => PathBuf::from(simplified),
        None => resolved,
    })
}

/// Windows canonical paths carry a `\\?\` verbatim prefix. Compilers derive their own install
/// prefix from the path they were invoked with, and MinGW then cannot find `cc1`.
fn strip_verbatim_prefix(text: &str) -> Option<String> {
    let rest = text.strip_prefix(r"\\?\")?;
    Some(match rest.strip_prefix(r"UNC\") {
        Some(unc) => format!(r"\\{unc}"),
        None => rest.to_string(),
    })
}

fn search_path(name: &Path) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let mut names = vec![name.to_path_buf()];
    if cfg!(target_os = "windows") && name.extension().is_none() {
        names.push(name.with_extension("exe"));
    }
    for directory in std::env::split_paths(&path) {
        for name in &names {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::strip_verbatim_prefix;

    #[test]
    fn a_drive_path_loses_its_verbatim_prefix() {
        assert_eq!(
            strip_verbatim_prefix(r"\\?\C:\mingw64\bin\gcc.exe").as_deref(),
            Some(r"C:\mingw64\bin\gcc.exe")
        );
    }

    #[test]
    fn a_verbatim_unc_path_becomes_a_network_path() {
        assert_eq!(
            strip_verbatim_prefix(r"\\?\UNC\server\share\cl.exe").as_deref(),
            Some(r"\\server\share\cl.exe")
        );
    }

    #[test]
    fn an_ordinary_path_is_left_alone() {
        assert_eq!(strip_verbatim_prefix(r"C:\msys64\bin\gcc.exe"), None);
        assert_eq!(strip_verbatim_prefix("/usr/bin/cc"), None);
    }
}
