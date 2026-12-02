//! T029: platform C/C++ compiler discovery.

use std::path::PathBuf;

use aveloop::infrastructure::toolchain::{
    candidates, classify, discover_with, guidance, CompilerFamily, DiscoveryDiagnostic, Language,
    Overrides, Platform,
};
// Only the real-discovery tests below use it, and those do not build on Windows.
#[cfg(unix)]
use aveloop::infrastructure::toolchain::discover;

const GCC_LINUX: &str =
    "gcc (Ubuntu 13.2.0-23ubuntu4) 13.2.0\nCopyright (C) 2023 Free Software Foundation, Inc.\n";
const GCC_MINGW: &str = "gcc.exe (x86_64-win32-seh-rev0, Built by MinGW-W64 project) 13.2.0\nCopyright (C) 2023 Free Software Foundation, Inc.\n";
const APPLE_CLANG: &str =
    "Apple clang version 15.0.0 (clang-1500.3.9.4)\nTarget: arm64-apple-darwin23.0.0\n";
const CLANG: &str = "Ubuntu clang version 18.1.3 (1ubuntu1)\nTarget: x86_64-pc-linux-gnu\n";
const MSVC: &str = "Microsoft (R) C/C++ Optimizing Compiler Version 19.38.33135 for x64\nCopyright (C) Microsoft Corporation.  All rights reserved.\n\nusage: cl [ option... ] filename...\n";

#[test]
fn classifies_each_supported_family_with_its_version() {
    assert_eq!(
        classify(GCC_LINUX, "x86_64-linux-gnu-gcc-13"),
        Some((CompilerFamily::Gnu, "13.2.0".to_string()))
    );
    assert_eq!(
        classify(GCC_MINGW, "gcc"),
        Some((CompilerFamily::Mingw, "13.2.0".to_string()))
    );
    assert_eq!(
        classify(APPLE_CLANG, "clang"),
        Some((CompilerFamily::AppleClang, "15.0.0".to_string()))
    );
    assert_eq!(
        classify(CLANG, "clang"),
        Some((CompilerFamily::Clang, "18.1.3".to_string()))
    );
    assert_eq!(
        classify(MSVC, "cl"),
        Some((CompilerFamily::Msvc, "19.38.33135".to_string()))
    );
}

#[test]
fn rejects_output_that_names_no_compiler() {
    assert_eq!(classify("command not found", "cc"), None);
    assert_eq!(classify("", "cc"), None);
    assert_eq!(classify("some tool version 1.2.3", "cc"), None);
}

#[test]
fn reads_the_target_triple_and_the_msvc_target() {
    assert_eq!(
        aveloop::infrastructure::toolchain::parse_target("x86_64-linux-gnu\n"),
        Some("x86_64-linux-gnu".to_string())
    );
    assert_eq!(
        aveloop::infrastructure::toolchain::parse_target("arm64-apple-darwin23.0.0"),
        Some("arm64-apple-darwin23.0.0".to_string())
    );
    assert_eq!(
        aveloop::infrastructure::toolchain::parse_target("  \n"),
        None
    );
    assert_eq!(
        aveloop::infrastructure::toolchain::parse_msvc_target(MSVC),
        Some("x64".to_string())
    );
    assert_eq!(
        aveloop::infrastructure::toolchain::parse_msvc_target("no target here"),
        None
    );
}

#[test]
fn candidate_order_follows_the_platform_policy() {
    assert_eq!(candidates(Language::C, Platform::Linux), ["cc", "gcc"]);
    assert_eq!(candidates(Language::Cxx, Platform::Linux), ["c++", "g++"]);
    assert_eq!(candidates(Language::C, Platform::MacOs), ["clang", "cc"]);
    assert_eq!(
        candidates(Language::Cxx, Platform::MacOs),
        ["clang++", "c++"]
    );
    // MinGW-w64 is preferred over MSVC when both are complete (spec §7.2).
    assert_eq!(
        candidates(Language::C, Platform::Windows),
        ["gcc.exe", "cl.exe"]
    );
    assert_eq!(
        candidates(Language::Cxx, Platform::Windows),
        ["g++.exe", "cl.exe"]
    );
}

#[test]
fn guidance_names_an_official_installer_and_never_offers_to_install() {
    let linux = guidance(Platform::Linux, Language::C);
    assert!(linux.contains("build-essential"), "{linux}");
    assert!(linux.contains("CC"), "{linux}");

    let macos = guidance(Platform::MacOs, Language::Cxx);
    assert!(macos.contains("xcode-select --install"), "{macos}");

    let windows = guidance(Platform::Windows, Language::C);
    assert!(
        windows.contains("cl.exe") && windows.contains("gcc.exe"),
        "{windows}"
    );

    for platform in [Platform::Linux, Platform::MacOs, Platform::Windows] {
        let text = guidance(platform, Language::C);
        assert!(
            !text.to_lowercase().contains("aveloop will install"),
            "{text}"
        );
    }
}

#[test]
fn an_explicit_selection_that_fails_is_reported_not_substituted() {
    let missing = PathBuf::from("/nonexistent/aveloop-cc");
    let toolchain = discover_with(
        Platform::Linux,
        Overrides {
            cc: Some(missing.clone()),
            cxx: None,
        },
    );

    assert!(
        toolchain.selected(Language::C).is_none(),
        "an explicit CC must not fall back to a platform default"
    );
    assert!(
        toolchain
            .diagnostics
            .iter()
            .any(|diagnostic| matches!(diagnostic, DiscoveryDiagnostic::Rejected { candidate, .. } if *candidate == missing)),
        "{:?}",
        toolchain.diagnostics
    );
    assert!(
        toolchain.diagnostics.iter().any(|diagnostic| matches!(
            diagnostic,
            DiscoveryDiagnostic::Missing {
                language: Language::C,
                ..
            }
        )),
        "{:?}",
        toolchain.diagnostics
    );
}

#[cfg(unix)]
#[test]
fn discovers_a_working_compiler_and_reports_version_and_target() {
    let platform = Platform::current();
    let toolchain = discover(platform);
    let compiler = toolchain
        .selected(Language::C)
        .unwrap_or_else(|| panic!("no C compiler discovered: {:?}", toolchain.diagnostics));

    assert!(compiler.resolved.is_absolute(), "{:?}", compiler.resolved);
    assert!(!compiler.version.is_empty());
    assert!(
        matches!(
            compiler.family,
            CompilerFamily::Gnu
                | CompilerFamily::Mingw
                | CompilerFamily::Clang
                | CompilerFamily::AppleClang
        ),
        "{:?}",
        compiler.family
    );
    assert!(
        compiler.target.is_some(),
        "a discovered compiler must report its target: {compiler:?}"
    );
}

#[cfg(unix)]
#[test]
fn resolves_the_compiler_behind_an_alias() {
    use std::os::unix::fs::symlink;

    let toolchain = discover(Platform::current());
    let Some(compiler) = toolchain.selected(Language::C) else {
        panic!("no C compiler discovered: {:?}", toolchain.diagnostics);
    };

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let directory =
        std::env::temp_dir().join(format!("aveloop-t029-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("temp dir");
    let alias = directory.join("cc-alias");
    symlink(&compiler.resolved, &alias).expect("symlink");

    let aliased = discover_with(
        Platform::current(),
        Overrides {
            cc: Some(alias.clone()),
            cxx: None,
        },
    );
    let aliased = aliased
        .selected(Language::C)
        .unwrap_or_else(|| panic!("alias was not probed: {:?}", aliased.diagnostics));

    assert_eq!(aliased.invoked_as, alias);
    assert_eq!(
        aliased.resolved,
        std::fs::canonicalize(&alias).expect("canonical alias"),
        "the alias must be resolved before capabilities are reported"
    );
    assert_eq!(aliased.family, compiler.family);
    assert_eq!(aliased.version, compiler.version);

    std::fs::remove_dir_all(&directory).expect("clean temp dir");
}
