//! T028: the workspace, project, and editor workflow against a real filesystem.

use std::fs;
use std::path::{Path, PathBuf};

use aveloop::infrastructure::{FileSystemSource, FileSystemWriter};
use aveloop::presentation::workspace::Workspace;
use gpui_kit::test::TestWindowExt;
use gpui_kit::{
    px, size, AppContext as _, Bounds, Focusable as _, Point, TestAppContext, WindowBounds,
    WindowOptions,
};

const C_SOURCE: &str = "int main(void) {\n    return 0;\n}\n";

const CPP_SOURCE: &str = "int main() {\n    return 0;\n}\n";

const ALPHA_MANIFEST: &str = r#"version = 1
mode = "standalone"
name = "alpha"

[[target]]
name = "alpha"
kind = "executable"
entry = "main.c"
sources = ["main.c"]
"#;

const BETA_MANIFEST: &str = r#"version = 1
mode = "standalone"
name = "beta"

[[target]]
name = "beta"
kind = "executable"
entry = "main.cpp"
sources = ["main.cpp", "helper.c"]
"#;

/// Two projects with their own descriptors; `beta` mixes C and C++ sources.
fn fixture_root() -> PathBuf {
    // Windows resolves the system clock to ~15 ms, so two tests starting together can read the
    // same timestamp; the counter keeps their roots apart.
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let sequence = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "aveloop-t028-{}-{stamp}-{sequence}",
        std::process::id()
    ));

    for (name, manifest, sources) in [
        ("alpha", ALPHA_MANIFEST, vec![("main.c", C_SOURCE)]),
        (
            "beta",
            BETA_MANIFEST,
            vec![("main.cpp", CPP_SOURCE), ("helper.c", C_SOURCE)],
        ),
    ] {
        let project = root.join(name);
        fs::create_dir_all(&project).expect("create project");
        fs::write(project.join("ave.toml"), manifest).expect("write manifest");
        for (file, text) in sources {
            fs::write(project.join(file), text).expect("write source");
        }
    }

    root
}

#[gpui_kit::test]
fn workspace_workflow_round_trips_on_a_real_filesystem(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);

    let root = fixture_root();
    let bounds = Bounds {
        origin: Point::default(),
        size: size(px(900.), px(600.)),
    };
    let (window_handle, workspace) = cx.update(|cx| {
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            cx,
            |window, cx| {
                cx.new(|cx| {
                    Workspace::with_ports(
                        Box::new(FileSystemSource),
                        Box::new(FileSystemWriter),
                        window,
                        cx,
                    )
                })
            },
        )
        .expect("open test window")
    });

    let _ = cx.update_window(window_handle, |_, window, cx| {
        workspace.update(cx, |workspace, cx| workspace.open_workspace(&root, cx));

        let (root, projects) = workspace.read_with(cx, |workspace, _| {
            let opened = workspace.opened_workspace().expect("workspace opened");
            assert!(
                opened.problems.is_empty(),
                "unexpected discovery problems: {:?}",
                opened.problems
            );
            let root = opened.workspace.roots()[0].clone();
            let projects: Vec<(String, Vec<PathBuf>)> = opened
                .workspace
                .projects()
                .iter()
                .map(|project| {
                    (
                        project.name.clone(),
                        project
                            .targets
                            .iter()
                            .flat_map(|target| target.sources.clone())
                            .collect(),
                    )
                })
                .collect();
            (root, projects)
        });

        assert_eq!(projects.len(), 2, "both descriptors must be discovered");
        assert_eq!(projects[0].0, "alpha");
        assert_eq!(projects[1].0, "beta");
        assert_eq!(
            projects[1].1,
            vec![PathBuf::from("main.cpp"), PathBuf::from("helper.c")],
            "beta mixes C and C++ in one target"
        );

        let c_file = root.join("alpha/main.c");
        workspace.update(cx, |workspace, cx| workspace.open_path(&c_file, window, cx));
        workspace.read_with(cx, |workspace, cx| {
            assert_eq!(workspace.document_path(), Some(c_file.as_path()));
            assert_eq!(
                workspace.editor().read(cx).language_name().as_ref(),
                "c",
                "a .c document must select the C grammar"
            );
        });

        let handle = workspace.read_with(cx, |workspace, cx| {
            workspace.editor().read(cx).focus_handle(cx)
        });
        handle.focus(window, cx);
        window.render_frame(cx);
        window.input("// edited in T028", cx);

        workspace.update(cx, |workspace, cx| workspace.save(window, cx));
        let saved = fs::read_to_string(&c_file).expect("read saved source");
        assert!(saved.contains("// edited in T028"));
        workspace.read_with(cx, |workspace, cx| assert!(!workspace.is_dirty(cx)));

        workspace.update(cx, |workspace, cx| workspace.open_path(&c_file, window, cx));
        workspace.read_with(cx, |workspace, cx| {
            assert_eq!(
                workspace.editor().read(cx).value().to_string(),
                saved,
                "reopening must show the saved text"
            );
        });

        for (name, expected) in [("beta/main.cpp", "cpp"), ("beta/helper.c", "c")] {
            let path = root.join(name);
            workspace.update(cx, |workspace, cx| workspace.open_path(&path, window, cx));
            workspace.read_with(cx, |workspace, cx| {
                assert_eq!(
                    workspace.editor().read(cx).language_name().as_ref(),
                    expected,
                    "{name} grammar"
                );
            });
        }
    });

    fs::remove_dir_all(&root).expect("clean fixture");
}

#[gpui_kit::test]
fn new_project_writes_a_manifest_and_opens_its_source(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);

    let root = fixture_root().join("created");
    let bounds = Bounds {
        origin: Point::default(),
        size: size(px(900.), px(600.)),
    };
    let (window_handle, workspace) = cx.update(|cx| {
        gpui_kit::open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            cx,
            |window, cx| {
                cx.new(|cx| {
                    Workspace::with_ports(
                        Box::new(FileSystemSource),
                        Box::new(FileSystemWriter),
                        window,
                        cx,
                    )
                })
            },
        )
        .expect("open test window")
    });

    let _ = cx.update_window(window_handle, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.create_project(&root, window, cx)
        });

        let manifest = fs::read_to_string(root.join("ave.toml")).expect("manifest written");
        assert!(manifest.contains("mode = \"standalone\""), "{manifest}");
        assert!(fs::read_to_string(root.join("main.c")).is_ok());

        workspace.read_with(cx, |workspace, _| {
            let opened = workspace
                .opened_workspace()
                .expect("created project opened");
            assert_eq!(opened.workspace.projects().len(), 1);
            assert_eq!(opened.workspace.projects()[0].name, "created");
            assert_eq!(
                workspace.document_path(),
                Some(root.join("main.c").as_path())
            );
        });
    });

    let parent = root.parent().expect("fixture parent").to_path_buf();
    fs::remove_dir_all(parent).expect("clean fixture");
}

#[test]
fn fixture_projects_are_valid_standalone_descriptors() {
    let root = fixture_root();
    for (project, target, sources) in [
        ("alpha", "alpha", vec!["main.c"]),
        ("beta", "beta", vec!["helper.c", "main.cpp"]),
    ] {
        let manifest = fs::read_to_string(root.join(project).join("ave.toml")).expect("manifest");
        assert!(manifest.contains(&format!("name = \"{target}\"")));
        for source in sources {
            assert!(Path::new(&root.join(project).join(source)).is_file());
        }
    }
    fs::remove_dir_all(root).expect("clean fixture");
}
