use std::path::{Path, PathBuf};

use gpui_kit::base::StyledExt;
use gpui_kit::component::{
    input::{Editor, EditorState, InputEvent},
    slider::{SliderEvent, SliderState},
    status_bar::StatusBar,
    tag::Tag,
    ActiveTheme,
};
use gpui_kit::*;
use gpui_kit_material::components::{
    ButtonVariant, MaterialButton, MaterialMenu, MaterialMenuItem, MaterialSlider, MenuPopup,
};

use crate::application::discovery::{self, Discovery};
use crate::application::launch::{LaunchConsent, DISCLOSURE};
use crate::application::ports::{ProjectSource, ProjectWriter};
use crate::domain::{ExecutionPoint, ExecutionTrace, LanguageRegistry, SessionState, StopReason};
use crate::infrastructure::{FileSystemSource, FileSystemWriter};

actions!(aveloop_workspace, [SaveDocument]);

const KEY_CONTEXT: &str = "AveLoopWorkspace";

/// The demo buffer is C++; an untitled document has no extension to infer from.
const DEMO_LANGUAGE: &str = "cpp";

const NEW_PROJECT_SOURCE: &str = r#"#include <stdio.h>

int main(void) {
    printf("Hello from AveLoop\n");
    return 0;
}
"#;

const DEMO_SOURCE: &str = r#"#include <iostream>

int main() {
    int sum = 0;
    for (int i = 0; i < 3; ++i) {
        sum += i;
    }
    std::cout << "Sum: " << sum << std::endl;
    return 0;
}
"#;

#[cfg(not(target_os = "macos"))]
const SAVE_KEY: &str = "ctrl-s";
#[cfg(target_os = "macos")]
const SAVE_KEY: &str = "cmd-s";

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new(SAVE_KEY, SaveDocument, Some(KEY_CONTEXT))]);
}

/// Alpha has Tree-sitter grammars for C and C++ only; any other extension stays plain text.
/// `.h` is ambiguous, and the C++ grammar also parses C headers.
fn language_for_path(path: &Path) -> Option<&'static str> {
    match path.extension().and_then(|extension| extension.to_str()) {
        Some("c") => Some("c"),
        Some("h" | "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx") => Some("cpp"),
        _ => None,
    }
}

/// The five regions the Alpha workspace composes. Each one owns a later task; T024 only
/// establishes the layout, the labels, and the shared theme surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    Editor,
    Inspector,
    Transport,
    Visualization,
    Output,
}

impl Region {
    pub const ALL: [Self; 5] = [
        Self::Editor,
        Self::Inspector,
        Self::Transport,
        Self::Visualization,
        Self::Output,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Editor => "Editor",
            Self::Inspector => "Inspector",
            Self::Transport => "Transport",
            Self::Visualization => "Visualization",
            Self::Output => "Output",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InspectorTab {
    Vars,
    Stack,
    Heap,
    Trace,
}

impl InspectorTab {
    const ALL: [Self; 4] = [Self::Vars, Self::Stack, Self::Heap, Self::Trace];

    fn label(self) -> &'static str {
        match self {
            Self::Vars => "Vars",
            Self::Stack => "Stack",
            Self::Heap => "Heap",
            Self::Trace => "Trace",
        }
    }
}

pub struct Workspace {
    editor: Entity<EditorState>,
    // Dropping the subscription would stop the header and status bar repainting on edits.
    _editor_events: Subscription,
    document: Document,
    source: Box<dyn ProjectSource>,
    writer: Box<dyn ProjectWriter>,
    notice: Option<String>,
    consent: LaunchConsent,
    opened: Option<Discovery>,
    demo_trace: ExecutionTrace,
    session_state: SessionState,
    slider: Entity<SliderState>,
    _slider_events: Subscription,
    inspector: InspectorTab,
}

struct Document {
    path: Option<PathBuf>,
    saved: String,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::with_ports(
            Box::new(FileSystemSource),
            Box::new(FileSystemWriter),
            window,
            cx,
        )
    }

    pub fn with_ports(
        source: Box<dyn ProjectSource>,
        writer: Box<dyn ProjectWriter>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let demo_trace = demo_trace();
        let last_step = demo_trace.points().len().saturating_sub(1) as f32;

        let editor =
            cx.new(|cx| EditorState::new(window, cx).default_value(DEMO_SOURCE.to_string()));
        editor.update(cx, |state, cx| state.set_highlighter(DEMO_LANGUAGE, cx));
        let slider = cx.new(|_| {
            SliderState::new()
                .min(0.)
                .max(last_step)
                .step(1.)
                .default_value(last_step)
        });

        Self {
            _editor_events: cx.subscribe(&editor, |_, _, _: &InputEvent, cx| cx.notify()),
            editor,
            document: Document {
                path: None,
                saved: DEMO_SOURCE.to_string(),
            },
            source,
            writer,
            notice: None,
            consent: LaunchConsent::new(),
            opened: None,
            demo_trace,
            session_state: SessionState::Idle,
            _slider_events: cx.subscribe(&slider, |this, _, event: &SliderEvent, cx| {
                if let SliderEvent::Change(value) = event {
                    this.seek_to(value.end().max(0.) as usize);
                    cx.notify();
                }
            }),
            slider,
            inspector: InspectorTab::Vars,
        }
    }

    pub fn editor(&self) -> &Entity<EditorState> {
        &self.editor
    }

    pub fn document_path(&self) -> Option<&Path> {
        self.document.path.as_deref()
    }

    pub fn is_dirty(&self, cx: &App) -> bool {
        self.editor.read(cx).value() != self.document.saved
    }

    pub fn open_path(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        match self.source.read_text(path) {
            Ok(text) => self.set_document(Some(path.to_path_buf()), text, window, cx),
            Err(error) => self.notice = Some(error.to_string()),
        }
        cx.notify();
    }

    pub fn launch_consent(&self) -> LaunchConsent {
        self.consent
    }

    pub fn grant_launch_consent(&mut self, cx: &mut Context<Self>) {
        self.consent.grant();
        cx.notify();
    }

    pub fn opened_workspace(&self) -> Option<&Discovery> {
        self.opened.as_ref()
    }

    /// Loads a directory as a workspace. Discovery only: nothing is written.
    pub fn open_workspace(&mut self, root: &Path, cx: &mut Context<Self>) {
        let opened = discovery::open_workspace(
            self.source.as_ref(),
            &LanguageRegistry::alpha(),
            vec![root.to_path_buf()],
            Vec::new(),
        );
        match opened {
            Ok(opened) => {
                self.notice = (!opened.problems.is_empty())
                    .then(|| format!("{} discovery problem(s)", opened.problems.len()));
                self.opened = Some(opened);
            }
            Err(error) => self.notice = Some(error.to_string()),
        }
        cx.notify();
    }

    /// Creates a standalone project with one C target, then opens it.
    pub fn create_project(&mut self, root: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let name = root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("project")
            .to_string();
        let manifest = format!(
            "version = 1\nmode = \"standalone\"\nname = \"{name}\"\n\n[[target]]\nname = \"{name}\"\nkind = \"executable\"\nentry = \"main.c\"\nsources = [\"main.c\"]\n"
        );
        let created = self
            .writer
            .create_dir_all(root)
            .and_then(|()| self.writer.write_text(&root.join("ave.toml"), &manifest))
            .and_then(|()| {
                self.writer
                    .write_text(&root.join("main.c"), NEW_PROJECT_SOURCE)
            });
        match created {
            Ok(()) => {
                self.open_workspace(root, cx);
                self.open_path(&root.join("main.c"), window, cx);
            }
            Err(error) => self.notice = Some(error.to_string()),
        }
        cx.notify();
    }

    fn open_workspace_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open Workspace".into()),
        });
        cx.spawn_in(window, async move |workspace, cx| {
            let outcome = receiver.await;
            let _ = workspace.update_in(cx, |workspace, _window, cx| match outcome {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        workspace.open_workspace(&path, cx);
                    }
                }
                Ok(Ok(None)) => {}
                Ok(Err(error)) => {
                    workspace.notice = Some(error.to_string());
                    cx.notify();
                }
                Err(error) => {
                    workspace.notice = Some(error.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn new_project_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let directory = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let receiver = cx.prompt_for_new_path(&directory, Some("untitled"));
        cx.spawn_in(window, async move |workspace, cx| {
            let outcome = receiver.await;
            let _ = workspace.update_in(cx, |workspace, window, cx| match outcome {
                Ok(Ok(Some(path))) => workspace.create_project(&path, window, cx),
                Ok(Ok(None)) => {}
                Ok(Err(error)) => {
                    workspace.notice = Some(error.to_string());
                    cx.notify();
                }
                Err(error) => {
                    workspace.notice = Some(error.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.document.path.clone() else {
            self.save_as_dialog(window, cx);
            return;
        };
        self.write(&path, cx);
    }

    pub fn save_as(&mut self, path: &Path, cx: &mut Context<Self>) {
        if path.as_os_str().is_empty() {
            return;
        }
        self.write(path, cx);
    }

    /// Opens the operating system's file chooser and adopts the selected path.
    fn open_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open File".into()),
        });
        cx.spawn_in(window, async move |workspace, cx| {
            let outcome = receiver.await;
            let _ = workspace.update_in(cx, |workspace, window, cx| match outcome {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        workspace.open_path(&path, window, cx);
                    }
                }
                Ok(Ok(None)) => {}
                Ok(Err(error)) => {
                    workspace.notice = Some(error.to_string());
                    cx.notify();
                }
                Err(error) => {
                    workspace.notice = Some(error.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Opens the operating system's save panel and writes to the chosen path.
    fn save_as_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let directory = self
            .document
            .path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let suggested = self
            .document
            .path
            .as_deref()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .unwrap_or("main.c")
            .to_string();
        let receiver = cx.prompt_for_new_path(&directory, Some(&suggested));
        cx.spawn_in(window, async move |workspace, cx| {
            let outcome = receiver.await;
            let _ = workspace.update_in(cx, |workspace, _window, cx| match outcome {
                Ok(Ok(Some(path))) => workspace.save_as(&path, cx),
                Ok(Ok(None)) => {}
                Ok(Err(error)) => {
                    workspace.notice = Some(error.to_string());
                    cx.notify();
                }
                Err(error) => {
                    workspace.notice = Some(error.to_string());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn write(&mut self, path: &Path, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value().to_string();
        match self.writer.write_text(path, &text) {
            Ok(()) => {
                self.document = Document {
                    path: Some(path.to_path_buf()),
                    saved: text,
                };
                self.notice = None;
            }
            Err(error) => self.notice = Some(error.to_string()),
        }
        cx.notify();
    }

    fn set_document(
        &mut self,
        path: Option<PathBuf>,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let language = path.as_deref().and_then(language_for_path);
        let editor = cx.new(|cx| EditorState::new(window, cx).default_value(text.clone()));
        if let Some(language) = language {
            editor.update(cx, |state, cx| state.set_highlighter(language, cx));
        }
        self._editor_events = cx.subscribe(&editor, |_, _, _: &InputEvent, cx| cx.notify());
        self.editor = editor;
        self.document = Document { path, saved: text };
        self.notice = None;
    }

    /// Returns the synthetic trace shown in the integration preview.
    pub fn trace(&self) -> &ExecutionTrace {
        &self.demo_trace
    }

    pub fn session_state(&self) -> SessionState {
        self.session_state
    }

    /// Region order, top to bottom and left to right as composed in [`Render`].
    pub fn regions() -> [Region; 5] {
        Region::ALL
    }

    fn seek_to(&mut self, index: usize) {
        while self
            .demo_trace
            .current()
            .is_some_and(|point| point.step_index > index)
            && self.demo_trace.step_backward()
        {}
        while self
            .demo_trace
            .current()
            .is_some_and(|point| point.step_index < index)
            && self.demo_trace.step_forward()
        {}
    }

    fn sync_slider(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let index = self
            .demo_trace
            .current()
            .map(|point| point.step_index)
            .unwrap_or(0) as f32;
        self.slider
            .update(cx, |slider, cx| slider.set_value(index, window, cx));
    }

    fn step_forward(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.demo_trace.step_forward() {
            self.sync_slider(window, cx);
            cx.notify();
        }
    }

    fn step_backward(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.demo_trace.step_backward() {
            self.sync_slider(window, cx);
            cx.notify();
        }
    }

    fn seek(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.seek_to(index);
        self.sync_slider(window, cx);
        cx.notify();
    }

    fn reset_demo(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.set_document(None, DEMO_SOURCE.to_string(), window, cx);
        self.seek_to(0);
        self.sync_slider(window, cx);
        self.session_state = SessionState::Idle;
        cx.notify();
    }

    fn focus_editor(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.editor.read(cx).focus_handle(cx);
        handle.focus(window, cx);
    }

    fn region_title(&self, label: &'static str, trailing: Option<AnyElement>, cx: &App) -> Div {
        let mut title = div()
            .flex()
            .items_center()
            .justify_between()
            .px(px(12.))
            .h(px(28.))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .text_xs()
                    .font_bold()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            );
        if let Some(trailing) = trailing {
            title = title.child(trailing);
        }
        title
    }

    fn file_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let open = cx.entity().downgrade();
        let save = open.clone();
        let save_as = open.clone();
        let open_workspace = open.clone();
        let new_project = open.clone();

        let menu = MaterialMenu::new("file-menu-items")
            .width(220.)
            .item(
                MaterialMenuItem::new("Open Workspace…").on_click(move |_, window, cx| {
                    if let Some(workspace) = open_workspace.upgrade() {
                        workspace.update(cx, |workspace, cx| {
                            workspace.open_workspace_dialog(window, cx)
                        });
                    }
                }),
            )
            .item(
                MaterialMenuItem::new("New Project…").on_click(move |_, window, cx| {
                    if let Some(workspace) = new_project.upgrade() {
                        workspace
                            .update(cx, |workspace, cx| workspace.new_project_dialog(window, cx));
                    }
                }),
            )
            .item(
                MaterialMenuItem::new("Open File…").on_click(move |_, window, cx| {
                    if let Some(workspace) = open.upgrade() {
                        workspace.update(cx, |workspace, cx| workspace.open_file(window, cx));
                    }
                }),
            )
            .item(
                MaterialMenuItem::new("Save").on_click(move |_, window, cx| {
                    if let Some(workspace) = save.upgrade() {
                        workspace.update(cx, |workspace, cx| workspace.save(window, cx));
                    }
                }),
            )
            .item(
                MaterialMenuItem::new("Save As…").on_click(move |_, window, cx| {
                    if let Some(workspace) = save_as.upgrade() {
                        workspace.update(cx, |workspace, cx| workspace.save_as_dialog(window, cx));
                    }
                }),
            );

        MenuPopup::new(
            "file-menu",
            MaterialButton::new("file-menu-trigger")
                .variant(ButtonVariant::Text)
                .child("File"),
            menu,
        )
    }

    fn workspace_region(&self, cx: &mut Context<Self>) -> Div {
        let mut body = div().flex().flex_col().gap(px(2.)).p(px(8.));
        match &self.opened {
            Some(opened) => {
                for project in opened.workspace.projects() {
                    body = body.child(
                        div()
                            .text_xs()
                            .font_bold()
                            .text_color(cx.theme().foreground)
                            .child(project.name.clone()),
                    );
                    for target in &project.targets {
                        body = body.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(target.name.clone()),
                        );
                        for source in &target.sources {
                            let path = project.root.join(source);
                            body =
                                body.child(
                                    MaterialButton::new(SharedString::from(format!(
                                        "source-{}",
                                        path.display()
                                    )))
                                    .variant(ButtonVariant::Text)
                                    .child(source.display().to_string())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_path(&path, window, cx);
                                    })),
                                );
                        }
                    }
                }
            }
            None => {
                body = body.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(
                        "File → Open Workspace… loads a folder. File → New Project… creates one.",
                    ),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .w(px(220.))
            .h_full()
            .overflow_hidden()
            .border_r_1()
            .border_color(cx.theme().border)
            .child(self.region_title("Workspace", None, cx))
            .child(body)
    }

    fn editor_region(&self, cx: &mut Context<Self>) -> Div {
        let dirty = self.is_dirty(cx);
        let name = self
            .document
            .path
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "main.c".to_string());

        div()
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .overflow_hidden()
            .border_r_1()
            .border_color(cx.theme().border)
            .child(
                self.region_title(
                    Region::Editor.label(),
                    Some(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child("C")
                            .into_any_element(),
                    ),
                    cx,
                ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(30.))
                    .px(px(12.))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().tab_active)
                    .child(div().text_xs().child(name))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().primary)
                            .child(if dirty { "●" } else { "" }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.))
                    .child(Editor::new(&self.editor).bordered(false).h_full()),
            )
    }

    fn inspector_region(&self, cx: &mut Context<Self>) -> Div {
        let current = self.demo_trace.current();
        let step_idx = current.map(|point| point.step_index).unwrap_or(0);
        let current_line = current.map(|point| point.line).unwrap_or(0);
        let reason = current
            .map(|point| point.reason.clone())
            .unwrap_or(StopReason::Step);

        let tabs = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .px(px(8.))
            .h(px(40.))
            .border_b_1()
            .border_color(cx.theme().border)
            .children(InspectorTab::ALL.into_iter().map(|tab| {
                let active = self.inspector == tab;
                MaterialButton::new(("inspector-tab", tab as usize))
                    .variant(if active {
                        ButtonVariant::Tonal
                    } else {
                        ButtonVariant::Text
                    })
                    .child(tab.label())
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.inspector = tab;
                        cx.notify();
                    }))
            }));

        let body = match self.inspector {
            InspectorTab::Vars => div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .p(px(12.))
                .child(row(
                    "Step",
                    format!("{} / {}", step_idx + 1, self.demo_trace.points().len()),
                ))
                .child(row("Line", format!("{}", current_line)))
                .child(row("Reason", format!("{:?}", reason))),
            InspectorTab::Stack => div()
                .p(px(12.))
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("Stack frames appear when a debugger session records them."),
            InspectorTab::Heap => div()
                .p(px(12.))
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("Heap allocations appear when a debugger session records them."),
            InspectorTab::Trace => div().flex().flex_col().gap(px(4.)).p(px(12.)).children(
                self.demo_trace.points().iter().map(|point| {
                    let selected = point.step_index == step_idx;
                    div()
                        .text_xs()
                        .text_color(if selected {
                            cx.theme().foreground
                        } else {
                            cx.theme().muted_foreground
                        })
                        .child(format!(
                            "{} · line {} · {:?}",
                            point.step_index + 1,
                            point.line,
                            point.reason
                        ))
                }),
            ),
        };

        div()
            .flex()
            .flex_col()
            .w(px(320.))
            .h_full()
            .bg(cx.theme().secondary)
            .child(tabs)
            .child(body)
    }

    fn transport_region(&self, cx: &mut Context<Self>, step_idx: usize, total_steps: usize) -> Div {
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .w_full()
            .h(px(48.))
            .px(px(16.))
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().tab_bar)
            .child(
                MaterialButton::new("btn-first")
                    .variant(ButtonVariant::Text)
                    .child("First")
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.seek(0, window, cx)),
                    ),
            )
            .child(
                MaterialButton::new("btn-step-back")
                    .variant(ButtonVariant::Text)
                    .child("Prev")
                    .on_click(cx.listener(Self::step_backward)),
            )
            .child(
                MaterialButton::new("btn-step-fwd")
                    .child("Next")
                    .on_click(cx.listener(Self::step_forward)),
            )
            .child(
                MaterialButton::new("btn-last")
                    .variant(ButtonVariant::Text)
                    .child("Last")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.seek(this.demo_trace.points().len().saturating_sub(1), window, cx)
                    })),
            )
            .child(
                div().flex().flex_1().min_w(px(120.)).child(
                    MaterialSlider::new(&self.slider, "Execution step")
                        .stops(true)
                        .value_indicator(true),
                ),
            )
            .child(
                div()
                    .text_xs()
                    .child(format!("{} / {}", step_idx + 1, total_steps)),
            )
    }

    fn visualization_region(&self, cx: &mut Context<Self>) -> Div {
        let selected = self.demo_trace.current().cloned();

        div()
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .border_r_1()
            .border_color(cx.theme().border)
            .child(self.region_title(
                "Stack & memory",
                Some(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(legend("pointer", cx.theme().primary))
                        .child(legend("changed", cx.theme().warning))
                        .into_any_element(),
                ),
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .flex_1()
                    .p(px(12.))
                    .child(
                        div().text_xs().text_color(cx.theme().muted_foreground).child(
                            "Recorded stops of the demo trace; the shared visualization engine is a later task.",
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .children(self.demo_trace.points().iter().map(|point| {
                                let current = selected
                                    .as_ref()
                                    .is_some_and(|stop| stop.step_index == point.step_index);
                                div()
                                    .w(px(18.))
                                    .h(px(6.))
                                    .rounded(px(3.))
                                    .bg(if current {
                                        cx.theme().foreground
                                    } else {
                                        cx.theme().border
                                    })
                            })),
                    ),
            )
    }

    fn output_region(&self, cx: &mut Context<Self>) -> Div {
        let disclosure = if self.consent.is_granted() {
            div()
                .p(px(12.))
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(
                    "Launched programs run locally with your OS permissions; Alpha is not a sandbox.",
                )
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .p(px(12.))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().foreground)
                        .child(DISCLOSURE),
                )
                .child(
                    MaterialButton::new("accept-launch-consent")
                        .child("I understand")
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.grant_launch_consent(cx)
                            }),
                        ),
                )
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .child(self.region_title("Console", None, cx))
            .child(disclosure)
            .child(
                div().p(px(12.)).text_xs().text_color(cx.theme().muted_foreground).child(
                    "No program output yet. Standard output and standard error appear here after a run.",
                ),
            )
    }
}

impl Render for Workspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let step_idx = self
            .demo_trace
            .current()
            .map(|point| point.step_index)
            .unwrap_or(0);
        let total_steps = self.demo_trace.points().len();

        let state_label = match self.session_state {
            SessionState::Idle => "IDLE",
            SessionState::Compiling => "COMPILING",
            SessionState::Debugging => "DEBUGGING",
            SessionState::Paused => "PAUSED",
            SessionState::Terminated => "TERMINATED",
        };

        let bg_color = cx.theme().background;
        let border_color = cx.theme().border;

        div()
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(|this, _: &SaveDocument, window, cx| this.save(window, cx)))
            .flex()
            .flex_col()
            .size_full()
            .bg(bg_color)
            .text_color(cx.theme().foreground)
            .child(
                div()
                    .flex()
                    .h(px(48.))
                    .w_full()
                    .items_center()
                    .justify_between()
                    .px(px(16.))
                    .border_b_1()
                    .border_color(border_color)
                    .bg(cx.theme().tab_bar)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(div().text_sm().font_bold().child("AveLoop"))
                            .child(self.file_menu(cx))
                            .child(Tag::info().child("DEMO PREVIEW"))
                            .child(Tag::info().child(state_label)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(MaterialButton::new("btn-run").child("Run").on_click(
                                cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.seek(0, window, cx)
                                }),
                            ))
                            .child(
                                MaterialButton::new("btn-edit-code")
                                    .variant(ButtonVariant::Outlined)
                                    .child("Edit code")
                                    .on_click(cx.listener(Self::focus_editor)),
                            )
                            .child(
                                MaterialButton::new("btn-reset-demo")
                                    .variant(ButtonVariant::Text)
                                    .child("Reset demo")
                                    .on_click(cx.listener(Self::reset_demo)),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .w_full()
                    .overflow_hidden()
                    .child(self.workspace_region(cx))
                    .child(self.editor_region(cx))
                    .child(self.visualization_region(cx))
                    .child(self.inspector_region(cx)),
            )
            .child(self.transport_region(cx, step_idx, total_steps))
            .child(
                div()
                    .flex()
                    .w_full()
                    .h(px(180.))
                    .overflow_hidden()
                    .child(self.output_region(cx)),
            )
            .child(
                StatusBar::new()
                    .left(
                        self.document
                            .path
                            .as_ref()
                            .map(|path| path.display().to_string())
                            .unwrap_or_else(|| "main.c".to_string()),
                    )
                    .right(
                        self.notice
                            .clone()
                            .unwrap_or_else(|| "GPUI Fast | Material 3 | Night Owl".to_string()),
                    ),
            )
    }
}

fn row(label: &'static str, value: String) -> Div {
    div()
        .flex()
        .justify_between()
        .text_xs()
        .child(label)
        .child(value)
}

fn legend(label: &'static str, color: Hsla) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .text_xs()
        .child(div().size(px(6.)).rounded(px(3.)).bg(color))
        .child(label)
}

fn demo_trace() -> ExecutionTrace {
    // Synthetic fixture for the UI preview, independent of debugger sessions.
    let mut trace = ExecutionTrace::new();
    for (line, column) in [(4, 9), (5, 19), (6, 9), (5, 29), (6, 9)] {
        trace.push(ExecutionPoint {
            step_index: trace.points().len(),
            file: "main.cpp".into(),
            line,
            column,
            reason: StopReason::Step,
        });
    }
    trace.push(ExecutionPoint {
        step_index: trace.points().len(),
        file: "main.cpp".into(),
        line: 8,
        column: 5,
        reason: StopReason::Step,
    });
    trace.push(ExecutionPoint {
        step_index: trace.points().len(),
        file: "main.cpp".into(),
        line: 9,
        column: 5,
        reason: StopReason::Exited(0),
    });
    trace
}

#[cfg(test)]
mod tests {
    use super::language_for_path;
    use std::path::Path;

    #[test]
    fn selects_the_alpha_grammar_by_extension() {
        assert_eq!(language_for_path(Path::new("main.c")), Some("c"));
        assert_eq!(language_for_path(Path::new("main.h")), Some("cpp"));
        assert_eq!(language_for_path(Path::new("main.cpp")), Some("cpp"));
        assert_eq!(language_for_path(Path::new("main.cc")), Some("cpp"));
        assert_eq!(language_for_path(Path::new("main.cxx")), Some("cpp"));
        assert_eq!(language_for_path(Path::new("main.hpp")), Some("cpp"));
        assert_eq!(language_for_path(Path::new("main.rs")), None);
        assert_eq!(language_for_path(Path::new("Makefile")), None);
    }
}
