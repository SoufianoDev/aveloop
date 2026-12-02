//! Deterministic compiler command construction for one resolved build target.
//!
//! Only standalone `ave.toml` targets are built in Alpha. Nothing here runs a process; the
//! plan is data that the build executor (T031) runs step by step.

use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::domain::{ConfigMode, LanguageId, LanguageIdentity, Project, Target, TargetKind};

use super::{guidance, Compiler, CompilerFamily, Language, Platform, Toolchain};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildStep {
    pub program: PathBuf,
    pub arguments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedSource {
    /// Project-relative, as declared by the target.
    pub path: PathBuf,
    pub language: LanguageId,
}

/// What a build used, so a session can report it (FR-028).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildProvenance {
    pub config_mode: ConfigMode,
    pub target: String,
    pub entry: Option<PathBuf>,
    pub compiler_family: CompilerFamily,
    pub compiler_version: String,
    pub link_driver: PathBuf,
    pub standards: Vec<String>,
    pub sources: Vec<PlannedSource>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildPlan {
    pub target: String,
    pub steps: Vec<BuildStep>,
    /// Directories the executor must create before running the steps.
    pub directories: Vec<PathBuf>,
    pub output: PathBuf,
    pub provenance: BuildProvenance,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PlanError {
    #[error(
        "`{project}` is not a standalone `ave.toml` project; Alpha builds only standalone targets"
    )]
    NotStandalone { project: String },
    #[error("target `{target}` declares no sources")]
    NoSources { target: String },
    #[error("target `{target}` declares dependencies, which Alpha cannot build yet")]
    UnsupportedDependencies { target: String },
    #[error("target `{target}` is a {kind:?} target; Alpha builds executables, tests, and auxiliary tools")]
    UnsupportedTargetKind { target: String, kind: TargetKind },
    #[error("`{path}` is not part of the project's discovered sources")]
    SourceNotInProject { path: PathBuf },
    #[error("`{path}` is ambiguous ({candidates:?}); set a target language hint to resolve it")]
    AmbiguousLanguage {
        path: PathBuf,
        candidates: Vec<LanguageId>,
    },
    #[error("`{path}` has no registered language; unknown sources are never built")]
    UnknownLanguage { path: PathBuf },
    #[error("`{path}` is {language}; Alpha builds only C and C++ sources")]
    UnsupportedLanguage { path: PathBuf, language: String },
    #[error("no {language} compiler is available: {guidance}")]
    MissingCompiler {
        language: &'static str,
        guidance: String,
    },
    #[error(
        "the C compiler is {c:?} but the C++ compiler is {cxx:?}; a target cannot mix families"
    )]
    FamilyMismatch {
        c: CompilerFamily,
        cxx: CompilerFamily,
    },
}

/// Builds the plan for `target`. Same inputs always produce the same plan.
pub fn plan(
    project: &Project,
    target: &Target,
    toolchain: &Toolchain,
    platform: Platform,
) -> Result<BuildPlan, PlanError> {
    if project.config_mode != Some(ConfigMode::Standalone) {
        return Err(PlanError::NotStandalone {
            project: project.name.clone(),
        });
    }
    if target.sources.is_empty() {
        return Err(PlanError::NoSources {
            target: target.name.clone(),
        });
    }
    if !target.depends_on.is_empty() {
        return Err(PlanError::UnsupportedDependencies {
            target: target.name.clone(),
        });
    }
    if target.kind == TargetKind::Library {
        return Err(PlanError::UnsupportedTargetKind {
            target: target.name.clone(),
            kind: target.kind,
        });
    }

    let mut sources = Vec::with_capacity(target.sources.len());
    for path in &target.sources {
        let unit = project
            .source(path)
            .ok_or_else(|| PlanError::SourceNotInProject { path: path.clone() })?;
        let language = match &unit.language {
            LanguageIdentity::Explicit(id) | LanguageIdentity::Registered(id) => id.clone(),
            LanguageIdentity::Ambiguous(candidates) => target
                .language_hint
                .clone()
                .filter(|hint| candidates.contains(hint))
                .ok_or_else(|| PlanError::AmbiguousLanguage {
                    path: path.clone(),
                    candidates: candidates.clone(),
                })?,
            LanguageIdentity::Unknown => {
                return Err(PlanError::UnknownLanguage { path: path.clone() })
            }
        };
        if language.as_str() != "c" && language.as_str() != "cpp" {
            return Err(PlanError::UnsupportedLanguage {
                path: path.clone(),
                language: language.to_string(),
            });
        }
        sources.push(PlannedSource {
            path: path.clone(),
            language,
        });
    }

    let needs_c = sources.iter().any(|source| source.language.as_str() == "c");
    let needs_cxx = sources
        .iter()
        .any(|source| source.language.as_str() == "cpp");
    let c = if needs_c {
        Some(
            toolchain
                .selected(Language::C)
                .ok_or_else(|| PlanError::MissingCompiler {
                    language: "C",
                    guidance: guidance(platform, Language::C),
                })?,
        )
    } else {
        None
    };
    let cxx = if needs_cxx {
        Some(
            toolchain
                .selected(Language::Cxx)
                .ok_or_else(|| PlanError::MissingCompiler {
                    language: "C++",
                    guidance: guidance(platform, Language::Cxx),
                })?,
        )
    } else {
        None
    };
    if let (Some(c), Some(cxx)) = (c, cxx) {
        if c.family != cxx.family {
            return Err(PlanError::FamilyMismatch {
                c: c.family,
                cxx: cxx.family,
            });
        }
    }

    let msvc = c.map(|compiler| compiler.family) == Some(CompilerFamily::Msvc)
        || cxx.map(|compiler| compiler.family) == Some(CompilerFamily::Msvc);
    // A C++ source needs the C++ driver to link its runtime; MSVC uses one driver for both.
    let driver: &Compiler = if msvc {
        c.or(cxx).expect("at least one source selects a compiler")
    } else {
        cxx.or(c).expect("at least one source selects a compiler")
    };

    let object_dir = project.root.join("build").join("aveloop").join("obj");
    let output = project
        .root
        .join("build")
        .join("aveloop")
        .join(binary_name(&target.name, platform == Platform::Windows));

    let mut steps = Vec::with_capacity(sources.len() + 1);
    let mut objects = Vec::with_capacity(sources.len());
    let mut standards: Vec<String> = Vec::new();
    for (index, source) in sources.iter().enumerate() {
        let compiler = if source.language.as_str() == "c" {
            c.expect("C compiler was resolved")
        } else {
            cxx.expect("C++ compiler was resolved")
        };
        let object = object_dir.join(object_name(index, &source.path, msvc));
        let standard = if source.language.as_str() == "c" {
            "c17"
        } else {
            "c++20"
        };
        if !standards.iter().any(|existing| existing == standard) {
            standards.push(standard.to_string());
        }

        let mut arguments = vec![];
        if msvc {
            arguments.extend([
                "/nologo".to_string(),
                format!("/std:{standard}"),
                "/Zi".to_string(),
                "/Od".to_string(),
            ]);
            arguments.extend(
                target
                    .include_dirs
                    .iter()
                    .map(|dir| format!("/I{}", project.root.join(dir).display())),
            );
            arguments.extend(target.defines.iter().map(|define| format!("/D{define}")));
            arguments.extend(target.compiler_args.iter().cloned());
            arguments.push("/c".to_string());
            arguments.push(project.root.join(&source.path).display().to_string());
            arguments.push(format!("/Fo{}", object.display()));
        } else {
            arguments.extend([
                format!("-std={standard}"),
                "-g".to_string(),
                "-O0".to_string(),
            ]);
            arguments.extend(
                target
                    .include_dirs
                    .iter()
                    .map(|dir| format!("-I{}", project.root.join(dir).display())),
            );
            arguments.extend(target.defines.iter().map(|define| format!("-D{define}")));
            arguments.extend(target.compiler_args.iter().cloned());
            arguments.push("-c".to_string());
            arguments.push(project.root.join(&source.path).display().to_string());
            arguments.push("-o".to_string());
            arguments.push(object.display().to_string());
        }

        steps.push(BuildStep {
            program: compiler.resolved.clone(),
            arguments,
        });
        objects.push(object);
    }

    let mut link = Vec::with_capacity(objects.len() + 4 + target.linker_args.len());
    if msvc {
        link.extend(objects.iter().map(|object| object.display().to_string()));
        link.push(format!("/Fe:{}", output.display()));
        link.push("/link".to_string());
        link.push("/DEBUG".to_string());
        link.extend(target.linker_args.iter().cloned());
    } else {
        link.extend(objects.iter().map(|object| object.display().to_string()));
        link.push("-g".to_string());
        link.extend(target.linker_args.iter().cloned());
        link.push("-o".to_string());
        link.push(output.display().to_string());
    }
    steps.push(BuildStep {
        program: driver.resolved.clone(),
        arguments: link,
    });

    let output_directory = output
        .parent()
        .expect("the output is always inside the project")
        .to_path_buf();
    let mut directories = vec![object_dir];
    if output_directory != directories[0] {
        directories.push(output_directory);
    }

    Ok(BuildPlan {
        target: target.name.clone(),
        steps,
        directories,
        output,
        provenance: BuildProvenance {
            config_mode: ConfigMode::Standalone,
            target: target.name.clone(),
            entry: target.entry.clone(),
            compiler_family: driver.family,
            compiler_version: driver.version.clone(),
            link_driver: driver.resolved.clone(),
            standards,
            sources,
        },
    })
}

fn binary_name(target: &str, windows: bool) -> String {
    if windows {
        format!("{target}.exe")
    } else {
        target.to_string()
    }
}

/// Flattens a project-relative path into an object name. The index keeps `a/b.c` and `a-b.c`
/// apart, so no object silently overwrites another.
fn object_name(index: usize, path: &Path, msvc: bool) -> String {
    let flattened = path
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("-");
    format!("{index:02}-{flattened}{}", if msvc { ".obj" } else { ".o" })
}
