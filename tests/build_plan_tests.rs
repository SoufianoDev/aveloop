//! T030: deterministic C17/C++20 compiler command construction.

use std::path::PathBuf;

use aveloop::domain::{
    ConfigMode, DescriptorKind, LanguageId, LanguageIdentity, Project, SourceUnit, Target,
    TargetKind,
};
use aveloop::infrastructure::toolchain::{
    plan, Compiler, CompilerFamily, Language, PlanError, Platform, Toolchain,
};

fn id(name: &str) -> LanguageId {
    LanguageId::new(name).expect("valid language id")
}

fn root() -> PathBuf {
    std::env::temp_dir().join("aveloop-t030-demo")
}

fn target(sources: &[&str]) -> Target {
    Target {
        name: "demo".to_string(),
        kind: TargetKind::Executable,
        owner: DescriptorKind::AveToml,
        entry: sources.first().map(PathBuf::from),
        sources: sources.iter().map(PathBuf::from).collect(),
        language_hint: None,
        include_dirs: Vec::new(),
        defines: Vec::new(),
        compiler_args: Vec::new(),
        linker_args: Vec::new(),
        program_args: Vec::new(),
        working_directory: None,
        depends_on: Vec::new(),
    }
}

fn fixture(sources: &[(&str, LanguageIdentity)]) -> Project {
    Project {
        name: "demo".to_string(),
        root: root(),
        config_mode: Some(ConfigMode::Standalone),
        selected_target: None,
        attachments: Vec::new(),
        targets: vec![target(
            &sources.iter().map(|(path, _)| *path).collect::<Vec<_>>(),
        )],
        sources: sources
            .iter()
            .map(|(path, language)| SourceUnit {
                path: PathBuf::from(path),
                language: language.clone(),
            })
            .collect(),
    }
}

fn compiler(language: Language, family: CompilerFamily, name: &str) -> Compiler {
    Compiler {
        language,
        family,
        invoked_as: PathBuf::from(name),
        resolved: PathBuf::from(format!("/toolchain/{name}")),
        version: "13.2.0".to_string(),
        target: Some("x86_64-linux-gnu".to_string()),
    }
}

fn gnu() -> Toolchain {
    Toolchain {
        compilers: vec![
            compiler(Language::C, CompilerFamily::Gnu, "gcc"),
            compiler(Language::Cxx, CompilerFamily::Gnu, "g++"),
        ],
        diagnostics: Vec::new(),
    }
}

fn msvc() -> Toolchain {
    Toolchain {
        compilers: vec![
            compiler(Language::C, CompilerFamily::Msvc, "cl.exe"),
            compiler(Language::Cxx, CompilerFamily::Msvc, "cl.exe"),
        ],
        diagnostics: Vec::new(),
    }
}

#[test]
fn plans_a_c17_compile_and_link_with_the_discovered_compiler() {
    let project = fixture(&[("src/main.c", LanguageIdentity::Registered(id("c")))]);
    let target = project.targets[0].clone();
    let plan = plan(&project, &target, &gnu(), Platform::Linux).expect("plan");

    assert_eq!(plan.steps.len(), 2);
    let compile = &plan.steps[0];
    assert_eq!(compile.program, PathBuf::from("/toolchain/gcc"));
    for expected in ["-std=c17", "-g", "-O0", "-c"] {
        assert!(
            compile.arguments.iter().any(|a| a == expected),
            "{expected}: {:?}",
            compile.arguments
        );
    }
    assert!(
        compile.arguments.iter().any(|a| a.ends_with("src/main.c")),
        "{:?}",
        compile.arguments
    );

    let link = &plan.steps[1];
    assert_eq!(link.program, PathBuf::from("/toolchain/gcc"));
    assert!(link
        .arguments
        .iter()
        .any(|a| a.ends_with("00-src-main.c.o")));

    assert_eq!(plan.output, root().join("build/aveloop/demo"));
    assert_eq!(plan.provenance.standards, ["c17"]);
    assert_eq!(plan.provenance.compiler_family, CompilerFamily::Gnu);
    assert_eq!(plan.provenance.compiler_version, "13.2.0");
}

#[test]
fn a_mixed_target_uses_each_sources_standard_and_links_with_the_cxx_driver() {
    let project = fixture(&[
        ("src/main.cpp", LanguageIdentity::Registered(id("cpp"))),
        ("src/helper.c", LanguageIdentity::Registered(id("c"))),
    ]);
    let target = project.targets[0].clone();
    let plan = plan(&project, &target, &gnu(), Platform::Linux).expect("plan");

    assert_eq!(plan.steps.len(), 3);
    assert!(plan.steps[0].arguments.iter().any(|a| a == "-std=c++20"));
    assert!(plan.steps[1].arguments.iter().any(|a| a == "-std=c17"));
    assert_eq!(
        plan.steps[2].program,
        PathBuf::from("/toolchain/g++"),
        "a C++ source requires the C++ driver at link time"
    );
    assert_eq!(plan.provenance.standards, ["c++20", "c17"]);
}

#[test]
fn msvc_uses_its_own_standard_and_debug_flags() {
    let project = fixture(&[("src/main.c", LanguageIdentity::Registered(id("c")))]);
    let target = project.targets[0].clone();
    let plan = plan(&project, &target, &msvc(), Platform::Windows).expect("plan");

    let compile = &plan.steps[0];
    for expected in ["/nologo", "/std:c17", "/Zi", "/Od", "/c"] {
        assert!(
            compile.arguments.iter().any(|a| a == expected),
            "{expected}: {:?}",
            compile.arguments
        );
    }
    assert!(
        compile
            .arguments
            .iter()
            .any(|a| a.starts_with("/Fo") && a.ends_with(".obj")),
        "{:?}",
        compile.arguments
    );

    let link = &plan.steps[1];
    assert!(link.arguments.iter().any(|a| a == "/DEBUG"));
    assert!(link
        .arguments
        .iter()
        .any(|a| a.starts_with("/Fe:") && a.ends_with("demo.exe")));
    assert!(plan.output.ends_with("build/aveloop/demo.exe"));
}

#[test]
fn an_ambiguous_source_needs_a_target_hint_and_then_resolves() {
    let ambiguous = LanguageIdentity::Ambiguous(vec![id("c"), id("cpp")]);
    let mut project = fixture(&[("include/api.h", ambiguous)]);
    let mut target = project.targets[0].clone();

    assert_eq!(
        plan(&project, &target, &gnu(), Platform::Linux),
        Err(PlanError::AmbiguousLanguage {
            path: PathBuf::from("include/api.h"),
            candidates: vec![id("c"), id("cpp")],
        })
    );

    target.language_hint = Some(id("cpp"));
    project.targets[0] = target.clone();
    let plan = plan(&project, &target, &gnu(), Platform::Linux).expect("plan");
    assert!(plan.steps[0].arguments.iter().any(|a| a == "-std=c++20"));
}

#[test]
fn unknown_and_unsupported_languages_are_rejected() {
    let project = fixture(&[("src/main.rs", LanguageIdentity::Unknown)]);
    assert_eq!(
        plan(
            &project,
            &project.targets[0].clone(),
            &gnu(),
            Platform::Linux
        ),
        Err(PlanError::UnknownLanguage {
            path: PathBuf::from("src/main.rs"),
        })
    );

    let project = fixture(&[("src/main.go", LanguageIdentity::Explicit(id("go")))]);
    assert_eq!(
        plan(
            &project,
            &project.targets[0].clone(),
            &gnu(),
            Platform::Linux
        ),
        Err(PlanError::UnsupportedLanguage {
            path: PathBuf::from("src/main.go"),
            language: "go".to_string(),
        })
    );
}

#[test]
fn only_standalone_projects_are_built() {
    let mut project = fixture(&[("src/main.c", LanguageIdentity::Registered(id("c")))]);
    project.config_mode = Some(ConfigMode::Overlay);
    assert_eq!(
        plan(
            &project,
            &project.targets[0].clone(),
            &gnu(),
            Platform::Linux
        ),
        Err(PlanError::NotStandalone {
            project: "demo".to_string(),
        })
    );
}

#[test]
fn library_targets_and_target_dependencies_are_rejected() {
    let project = fixture(&[("src/main.c", LanguageIdentity::Registered(id("c")))]);
    let mut target = project.targets[0].clone();
    target.kind = TargetKind::Library;
    assert!(matches!(
        plan(&project, &target, &gnu(), Platform::Linux),
        Err(PlanError::UnsupportedTargetKind { .. })
    ));

    let mut target = project.targets[0].clone();
    target.depends_on = vec!["core".to_string()];
    assert!(matches!(
        plan(&project, &target, &gnu(), Platform::Linux),
        Err(PlanError::UnsupportedDependencies { .. })
    ));
}

#[test]
fn an_empty_target_is_rejected() {
    let project = fixture(&[]);
    assert!(matches!(
        plan(
            &project,
            &project.targets[0].clone(),
            &gnu(),
            Platform::Linux
        ),
        Err(PlanError::NoSources { .. })
    ));
}

#[test]
fn a_missing_cxx_compiler_reports_platform_guidance() {
    let project = fixture(&[("src/main.cpp", LanguageIdentity::Registered(id("cpp")))]);
    let c_only = Toolchain {
        compilers: vec![compiler(Language::C, CompilerFamily::Gnu, "gcc")],
        diagnostics: Vec::new(),
    };
    let error = plan(
        &project,
        &project.targets[0].clone(),
        &c_only,
        Platform::Linux,
    )
    .expect_err("C++ target without a C++ compiler");
    let PlanError::MissingCompiler { language, guidance } = error else {
        panic!("unexpected error");
    };
    assert_eq!(language, "C++");
    assert!(guidance.contains("build-essential"), "{guidance}");
}

#[test]
fn mixing_compiler_families_in_one_target_is_rejected() {
    let project = fixture(&[
        ("src/main.cpp", LanguageIdentity::Registered(id("cpp"))),
        ("src/helper.c", LanguageIdentity::Registered(id("c"))),
    ]);
    let mixed = Toolchain {
        compilers: vec![
            compiler(Language::C, CompilerFamily::Gnu, "gcc"),
            compiler(Language::Cxx, CompilerFamily::Clang, "clang++"),
        ],
        diagnostics: Vec::new(),
    };
    assert_eq!(
        plan(
            &project,
            &project.targets[0].clone(),
            &mixed,
            Platform::Linux
        ),
        Err(PlanError::FamilyMismatch {
            c: CompilerFamily::Gnu,
            cxx: CompilerFamily::Clang,
        })
    );
}

#[test]
fn include_dirs_defines_and_extra_arguments_reach_the_command() {
    let project = fixture(&[("src/main.c", LanguageIdentity::Registered(id("c")))]);
    let mut target = project.targets[0].clone();
    target.include_dirs = vec![PathBuf::from("include")];
    target.defines = vec!["DEBUG_TRACE".to_string()];
    target.compiler_args = vec!["-Wall".to_string()];
    target.linker_args = vec!["-lm".to_string()];

    let plan = plan(&project, &target, &gnu(), Platform::Linux).expect("plan");
    let compile: Vec<String> = plan.steps[0]
        .arguments
        .iter()
        .map(|a| a.replace('\\', "/"))
        .collect();
    assert!(
        compile
            .iter()
            .any(|a| a.ends_with("include") && a.starts_with("-I")),
        "{compile:?}"
    );
    assert!(compile.iter().any(|a| a == "-DDEBUG_TRACE"));
    assert!(compile.iter().any(|a| a == "-Wall"));

    let link = &plan.steps[1].arguments;
    assert!(link.iter().any(|a| a == "-lm"));
    assert_eq!(
        link.last().map(String::as_str),
        Some(plan.output.display().to_string().as_str())
    );
}

#[test]
fn planning_the_same_target_twice_produces_the_same_plan() {
    let project = fixture(&[
        ("src/main.cpp", LanguageIdentity::Registered(id("cpp"))),
        ("src/helper.c", LanguageIdentity::Registered(id("c"))),
    ]);
    let target = project.targets[0].clone();
    let first = plan(&project, &target, &gnu(), Platform::Linux).expect("plan");
    let second = plan(&project, &target, &gnu(), Platform::Linux).expect("plan");
    assert_eq!(first, second);
}

#[test]
fn the_constructed_command_really_compiles_a_mixed_c17_cxx20_program() {
    use aveloop::infrastructure::toolchain::{discover, Platform};

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("aveloop-t030-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(directory.join("src")).expect("temp dir");
    std::fs::write(
        directory.join("src/main.cpp"),
        "#include <iostream>\nextern \"C\" int helper(void);\nint main() { std::cout << \"ok \" << helper() << std::endl; return 0; }\n",
    )
    .expect("c++ source");
    std::fs::write(
        directory.join("src/helper.c"),
        "int helper(void) { return 42; }\n",
    )
    .expect("c source");

    let project = Project {
        name: "demo".to_string(),
        root: directory.clone(),
        config_mode: Some(ConfigMode::Standalone),
        selected_target: None,
        attachments: Vec::new(),
        targets: vec![Target {
            entry: Some(PathBuf::from("src/main.cpp")),
            sources: vec![PathBuf::from("src/main.cpp"), PathBuf::from("src/helper.c")],
            ..target(&["src/main.cpp", "src/helper.c"])
        }],
        sources: vec![
            SourceUnit {
                path: PathBuf::from("src/main.cpp"),
                language: LanguageIdentity::Registered(id("cpp")),
            },
            SourceUnit {
                path: PathBuf::from("src/helper.c"),
                language: LanguageIdentity::Registered(id("c")),
            },
        ],
    };
    let toolchain = discover(Platform::current());
    let plan = plan(
        &project,
        &project.targets[0],
        &toolchain,
        Platform::current(),
    )
    .expect("a host C and C++ compiler are required for this test");
    assert_eq!(
        plan.provenance.standards,
        ["c++20", "c17"],
        "each source keeps its own standard"
    );

    for directory in &plan.directories {
        std::fs::create_dir_all(directory).expect("create build directory");
    }
    for step in &plan.steps {
        let output = std::process::Command::new(&step.program)
            .args(&step.arguments)
            .output()
            .expect("run compiler");
        assert!(
            output.status.success(),
            "{} {:?} failed: {} {}",
            step.program.display(),
            step.arguments,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    assert!(
        plan.output.is_file(),
        "the plan must produce {}",
        plan.output.display()
    );
    let run = std::process::Command::new(&plan.output)
        .output()
        .expect("run binary");
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "ok 42");

    std::fs::remove_dir_all(&directory).expect("clean temp dir");
}
