//! The open note's editor and its bar of formatting: the editor is an island of its own (`public/notes/editor.js`,
//! which writes the note's Markdown as its words look), mounted here; the bar floats at the note's foot, above
//! Polybius's own keyboard while it is up, and slides sideways under the finger: a task list, the text's colour and
//! highlight, its style and size, undo and redo, bold, italic, underline and strikethrough, numbered and bulleted lists,
//! alignment, and the line's indent. A colour, a style, a size or an alignment opens its choices in the bar itself, in
//! place of its buttons, with a way back: nothing there takes the focus from the note, so the keyboard and the words
//! chosen stay.

use std::rc::Rc;

use gloo_timers::future::TimeoutFuture;
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::spawn_local;

use crate::{i18n::tr, rich, ui::icon};

/// What the bar shows lit where the caret is (the editor's `onState`).
#[derive(Clone, Debug, PartialEq)]
pub struct Looks {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub kind: String,
    pub align: String,
    pub color: String,
    pub mark: String,
    pub size: u32,
    pub undo: bool,
    pub redo: bool,
}

impl Default for Looks {
    fn default() -> Self {
        Self {
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            kind: "p".into(),
            align: "left".into(),
            color: String::new(),
            mark: String::new(),
            size: 16,
            undo: false,
            redo: false,
        }
    }
}

impl Looks {
    fn read(value: &JsValue) -> Self {
        let get = |name: &str| js_sys::Reflect::get(value, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED);
        let flag = |name: &str| get(name).as_bool().unwrap_or(false);
        let words = |name: &str, or: &str| get(name).as_string().unwrap_or_else(|| or.to_owned());
        Self {
            bold: flag("bold"),
            italic: flag("italic"),
            underline: flag("underline"),
            strike: flag("strike"),
            kind: words("kind", "p"),
            align: words("align", "left"),
            color: words("color", ""),
            mark: words("mark", ""),
            size: get("size").as_f64().map_or(16, |px| px as u32),
            undo: flag("undo"),
            redo: flag("redo"),
        }
    }
}

/// The editor once mounted (its handle, for its commands).
#[derive(Clone, Copy)]
pub struct Editor {
    handle: Signal<Option<JsValue>>,
    pub looks: Signal<Looks>,
}

impl Editor {
    pub fn new() -> Self {
        Self { handle: create_signal(None), looks: create_signal(Looks::default()) }
    }

    /// Mounts the editor into `host` with the note's `text`; `changed` hears its Markdown after each change.
    pub fn mount(self, host: NodeRef, text: String, placeholder: &'static str, changed: impl Fn(String) + 'static) {
        let handle = self.handle;
        let looks = self.looks;
        let changed = Rc::new(changed);
        type Callbacks = (Closure<dyn FnMut(JsValue)>, Closure<dyn FnMut(JsValue)>);
        let kept: Rc<std::cell::RefCell<Option<Callbacks>>> = Rc::default();
        let held = Rc::clone(&kept);
        on_mount(move || {
            let Some(element) = host.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) else { return };
            let held = Rc::clone(&held);
            spawn_local(async move {
                // (The island loads beside the app.)
                let mut api = JsValue::UNDEFINED;
                for _ in 0..200 {
                    if !handle.is_alive() {
                        return;
                    }
                    api = web_sys::window()
                        .and_then(|w| js_sys::Reflect::get(&w, &JsValue::from_str("polybiusNoteEditor")).ok())
                        .unwrap_or(JsValue::UNDEFINED);
                    if api.is_object() {
                        break;
                    }
                    TimeoutFuture::new(50).await;
                }
                let Some(mount) = js_sys::Reflect::get(&api, &JsValue::from_str("mount"))
                    .ok()
                    .and_then(|f| f.dyn_into::<js_sys::Function>().ok())
                else {
                    return;
                };
                let options = js_sys::Object::new();
                let set = |name: &str, value: &JsValue| {
                    let _ = js_sys::Reflect::set(&options, &JsValue::from_str(name), value);
                };
                set("text", &JsValue::from_str(&text));
                set("placeholder", &JsValue::from_str(placeholder));
                let on_change = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                    if let Some(text) = value.as_string() {
                        changed(text);
                    }
                });
                let on_state = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                    if looks.is_alive() {
                        looks.set(Looks::read(&value));
                    }
                });
                set("onChange", on_change.as_ref().unchecked_ref());
                set("onState", on_state.as_ref().unchecked_ref());
                let Ok(editor) = mount.call2(&api, &element, &options) else { return };
                if !handle.is_alive() {
                    call(&editor, "destroy", None);
                    return;
                }
                handle.set(Some(editor));
                // (Its callbacks live as long as it does.)
                *held.borrow_mut() = Some((on_change, on_state));
            });
        });
        on_cleanup(move || {
            if let Some(editor) = handle.get_clone_untracked() {
                call(&editor, "destroy", None);
            }
            kept.borrow_mut().take();
        });
    }

    /// Runs one of the editor's commands (`bold`, `kind` with `ul`…).
    pub fn run(self, name: &str, value: Option<JsValue>) {
        if let Some(editor) = self.handle.get_clone_untracked() {
            let command = js_sys::Reflect::get(&editor, &JsValue::from_str("command")).ok();
            if let Some(command) = command.and_then(|f| f.dyn_into::<js_sys::Function>().ok()) {
                let _ = command.call2(&editor, &JsValue::from_str(name), &value.unwrap_or(JsValue::UNDEFINED));
            }
        }
    }

    pub fn focus(self) {
        if let Some(editor) = self.handle.get_clone_untracked() {
            call(&editor, "focus", None);
        }
    }
}

/// While the view calling it stands, the phone's back closes it (`close`): a step of its own in the page's history
/// (index.html, `polybiusLayer`), taken back unseen if the view closes otherwise.
pub fn back_closes(close: impl FnOnce() + 'static) {
    let Some(layer) = web_sys::window().and_then(|w| js_sys::Reflect::get(&w, &JsValue::from_str("polybiusLayer")).ok()) else {
        return;
    };
    if !layer.is_object() {
        return;
    }
    let close = Closure::once_into_js(close);
    let open =
        js_sys::Reflect::get(&layer, &JsValue::from_str("open")).ok().and_then(|f| f.dyn_into::<js_sys::Function>().ok());
    let Some(number) = open.and_then(|open| open.call1(&layer, &close).ok()) else { return };
    on_cleanup(move || call(&layer, "done", Some(&number)));
}

fn call(target: &JsValue, name: &str, value: Option<&JsValue>) {
    let function =
        js_sys::Reflect::get(target, &JsValue::from_str(name)).ok().and_then(|f| f.dyn_into::<js_sys::Function>().ok());
    if let Some(function) = function {
        let _ = function.call1(target, value.unwrap_or(&JsValue::UNDEFINED));
    }
}

/// Which of the bar's choices is open in it, if any.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Choices {
    Color,
    Mark,
    Style,
    Size,
    Align,
}

/// A colour's name as the bar says it.
fn color_name(color: &str) -> &'static str {
    match color {
        "red" => tr("Red"),
        "orange" => tr("Orange"),
        "yellow" => tr("Yellow"),
        "green" => tr("Green"),
        "blue" => tr("Blue"),
        "purple" => tr("Purple"),
        "pink" => tr("Pink"),
        "grey" => tr("Grey"),
        _ => tr("None"),
    }
}

/// A button of the bar: never taking the focus from the note (`mousedown`), lit while what it does is on.
fn tool(label: impl Into<String>, face: View, lit: impl Fn() -> bool + 'static, act: impl Fn() + 'static) -> View {
    let label = label.into();
    let title = label.clone();
    let lit = Rc::new(lit);
    let pressed = Rc::clone(&lit);
    view! {
        button(
            r#type="button",
            class=move || if lit() { "note-tool lit" } else { "note-tool" },
            aria-label=label,
            title=title,
            aria-pressed=move || pressed().to_string(),
            on:mousedown=|e: web_sys::MouseEvent| e.prevent_default(),
            on:click=move |_| act(),
        ) { (face) }
    }
}

/// The bar's strip of formatting (what slides under the finger), with a choice's options in its place while open.
pub fn strip(editor: Editor) -> View {
    let looks = editor.looks;
    let open = create_signal(None::<Choices>);
    let run = move |name: &'static str, value: Option<JsValue>| editor.run(name, value);
    let kind_is = move |kind: &'static str| move || looks.with(|l| l.kind == kind);
    let choose = move |which: Choices| move || open.set(Some(which));
    view! {
        div(class="note-tools-strip", role="toolbar", aria-label=tr("Formatting")) {
            (match open.get() {
                None => view! {
                    (tool(tr("Checklist"), icon("checklist-minimalistic", "h-5 w-5"), kind_is("check"), move || run("kind", Some("check".into()))))
                    (tool(tr("Text colour"), view! {
                        span(class=move || format!("note-tool-letter rich-color-{}", looks.with(|l| l.color.clone()))) { "A" }
                    }, || false, choose(Choices::Color)))
                    (tool(tr("Highlight"), view! {
                        span(class=move || format!("note-tool-letter note-tool-mark rich-mark-{}", looks.with(|l| l.mark.clone()))) { "A" }
                    }, || false, choose(Choices::Mark)))
                    (tool(tr("Style"), view! {
                        (icon("text-heading", "h-5 w-5")) span(class="note-tool-caret") {}
                    }, || false, choose(Choices::Style)))
                    (tool(tr("Size"), view! {
                        span(class="note-tool-size") { (looks.with(|l| l.size.to_string())) } span(class="note-tool-caret") {}
                    }, || false, choose(Choices::Size)))
                    (tool(tr("Undo"), icon("undo-left", "h-5 w-5"), || false, move || run("undo", None)))
                    (tool(tr("Redo"), icon("undo-right", "h-5 w-5"), || false, move || run("redo", None)))
                    (tool(tr("Bold"), icon("text-bold", "h-5 w-5"), move || looks.with(|l| l.bold), move || run("bold", None)))
                    (tool(tr("Italic"), icon("text-italic", "h-5 w-5"), move || looks.with(|l| l.italic), move || run("italic", None)))
                    (tool(tr("Underline"), icon("text-underline", "h-5 w-5"), move || looks.with(|l| l.underline), move || run("underline", None)))
                    (tool(tr("Strikethrough"), icon("text-cross", "h-5 w-5"), move || looks.with(|l| l.strike), move || run("strike", None)))
                    (tool(tr("Numbered list"), icon("list-ordered", "h-5 w-5"), kind_is("ol"), move || run("kind", Some("ol".into()))))
                    (tool(tr("Bulleted list"), icon("list-unordered", "h-5 w-5"), kind_is("ul"), move || run("kind", Some("ul".into()))))
                    (tool(tr("Alignment"), view! {
                        (move || {
                            let name = match looks.with(|l| l.align.clone()).as_str() {
                                "center" => "align-horizontal-center",
                                "right" => "align-right",
                                _ => "align-left",
                            };
                            icon(name, "h-5 w-5")
                        })
                        span(class="note-tool-caret") {}
                    }, || false, choose(Choices::Align)))
                    (tool(tr("Indent"), icon("list-indent-increase", "h-5 w-5"), || false, move || run("indent", None)))
                    (tool(tr("Outdent"), icon("list-indent-decrease", "h-5 w-5"), || false, move || run("outdent", None)))
                },
                Some(which) => {
                    let back = tool(tr("Back"), icon("alt-arrow-left", "h-5 w-5"), || false, move || open.set(None));
                    let options = match which {
                        Choices::Color | Choices::Mark => {
                            let (command, is_mark) = if which == Choices::Mark { ("mark", true) } else { ("color", false) };
                            std::iter::once("")
                                .chain(rich::COLORS)
                                .map(|color| {
                                    let face = if is_mark {
                                        view! { span(class=format!("note-swatch note-swatch-mark rich-mark-{color}")) {} }
                                    } else {
                                        view! { span(class=format!("note-swatch rich-color-{color}")) {} }
                                    };
                                    let lit = move || looks.with(|l| if is_mark { l.mark == color } else { l.color == color });
                                    tool(color_name(color), face, lit, move || {
                                        run(command, Some(color.into()));
                                        open.set(None);
                                    })
                                })
                                .collect::<Vec<_>>()
                        }
                        Choices::Style => [("h1", tr("Title 1")), ("h2", tr("Title 2")), ("h3", tr("Title 3")), ("p", tr("Text"))]
                            .into_iter()
                            .map(|(kind, label)| {
                                let face = view! { span(class=format!("note-tool-word note-style-{kind}")) { (label) } };
                                tool(label, face, kind_is(kind), move || {
                                    run("kind", Some(kind.into()));
                                    open.set(None);
                                })
                            })
                            .collect(),
                        Choices::Size => rich::SIZES
                            .into_iter()
                            .map(|px| {
                                let face = view! { span(class="note-tool-word") { (px.to_string()) } };
                                tool(px.to_string(), face, move || looks.with(|l| l.size == px), move || {
                                    run("size", Some(JsValue::from(px)));
                                    open.set(None);
                                })
                            })
                            .collect(),
                        Choices::Align => [("left", "align-left", tr("Left")), ("center", "align-horizontal-center", tr("Centre")), ("right", "align-right", tr("Right"))]
                            .into_iter()
                            .map(|(align, name, label)| {
                                tool(label, icon(name, "h-5 w-5"), move || looks.with(|l| l.align == align), move || {
                                    run("align", Some(align.into()));
                                    open.set(None);
                                })
                            })
                            .collect(),
                    };
                    view! { (back) (options) }
                }
            })
        }
    }
}
