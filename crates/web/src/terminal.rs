//! The admin's terminals on the server (`POLYBIUS_TERMINAL=1`; the workspace says whether the person has them): the
//! lower part of the Server view (`server.rs`; its second part on a phone), with the open terminals as tabs, each an
//! xterm.js terminal on its own live connection, which the server first replays what it kept to. They are the app's,
//! not a conversation's: the view stays in the page while another shows, so opening a conversation keeps them all, and
//! a dropped connection comes back by itself (at once when the page's own connection does). They are the server's, so
//! every device of the admin's shows the same ones: the list is read again whenever the server says one opened, closed
//! or ended (`Event::TerminalsChanged`), and when the page shows again. A terminal whose shell ended stays a tab,
//! marked ended, read only: the server keeps what it showed last (across its restarts too) and replays it to any device
//! that opens it, until an admin closes the tab, which deletes it on the server, for every device and the agent.
//! xterm.js (MIT, in `public/vendor/xterm/`) is loaded the first time a terminal opens, and takes the theme's colours
//! (again whenever the theme or the mode changes) and the code font.
//!
//! Also the buttons of code blocks (markdown.rs draws them): Copy, for everyone; Run, for the admin with a terminal,
//! which asks the server, then and there, which terminals are ready for a command (open, at their shell's prompt,
//! nothing typed there but spaces, no program running in front), and offers them in a small menu of glass, with a new
//! one; with none ready, it runs in a new terminal at once. It types the block into the terminal chosen, opens the
//! Server view on it and puts the keyboard there (for a password). A Run waits for its terminal to be drawn and
//! connected, and the server for its shell to be ready at its prompt; if meanwhile something was typed there and not
//! run, or a program started in it, the server runs the block in a new terminal instead, which comes in front.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
};

use gloo_timers::future::TimeoutFuture;
use polybius_protocol::{Id, RunCommand, TerminalSession};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::{
    api,
    i18n::{tr, trf},
    menu::Choice,
    server::Part,
    store::{Screen, Store},
    ui::icon,
};

/// Where xterm.js and its fit addon are, as copied from their npm packages.
const XTERM_CSS: &str = "/vendor/xterm/xterm.css";
const XTERM_SCRIPTS: [&str; 2] = ["/vendor/xterm/xterm.js", "/vendor/xterm/addon-fit.js"];

#[wasm_bindgen]
extern "C" {
    /// xterm.js's terminal (`window.Terminal`, once `xterm.js` is loaded).
    type Terminal;
    #[wasm_bindgen(constructor, catch)]
    fn new(options: &JsValue) -> Result<Terminal, JsValue>;
    #[wasm_bindgen(method, catch)]
    fn open(this: &Terminal, parent: &web_sys::HtmlElement) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch, js_name = loadAddon)]
    fn load_addon(this: &Terminal, addon: &FitAddon) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch, js_name = write)]
    fn write_bytes(this: &Terminal, data: &js_sys::Uint8Array) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch, js_name = write)]
    fn write_text(this: &Terminal, data: &str) -> Result<(), JsValue>;
    /// Writes `data`, then calls `done` once it is drawn.
    #[wasm_bindgen(method, catch, js_name = write)]
    fn write_bytes_then(this: &Terminal, data: &js_sys::Uint8Array, done: &JsValue) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch)]
    fn reset(this: &Terminal) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch)]
    fn focus(this: &Terminal) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch)]
    fn dispose(this: &Terminal) -> Result<(), JsValue>;
    #[wasm_bindgen(method, getter)]
    fn cols(this: &Terminal) -> u32;
    #[wasm_bindgen(method, getter)]
    fn rows(this: &Terminal) -> u32;
    #[wasm_bindgen(method, getter)]
    fn options(this: &Terminal) -> js_sys::Object;
    #[wasm_bindgen(method, js_name = onData)]
    fn on_data(this: &Terminal, listener: &js_sys::Function) -> JsValue;
    #[wasm_bindgen(method, js_name = onBinary)]
    fn on_binary(this: &Terminal, listener: &js_sys::Function) -> JsValue;
    #[wasm_bindgen(method, js_name = onResize)]
    fn on_resize(this: &Terminal, listener: &js_sys::Function) -> JsValue;

    /// xterm.js's addon that fits a terminal to its element (made by `fit_addon`).
    type FitAddon;
    #[wasm_bindgen(method, catch)]
    fn fit(this: &FitAddon) -> Result<(), JsValue>;
}

/// A new fit addon: `new FitAddon.FitAddon()` (a class in a namespace of its own name, which wasm-bindgen cannot import).
fn fit_addon() -> Option<FitAddon> {
    let namespace = js_sys::Reflect::get(&js_sys::global(), &"FitAddon".into()).ok()?;
    let class = js_sys::Reflect::get(&namespace, &"FitAddon".into()).ok()?.dyn_into::<js_sys::Function>().ok()?;
    js_sys::Reflect::construct(&class, &js_sys::Array::new()).ok().map(JsCast::unchecked_into)
}

/// A terminal shown in the view: on the server (`ended` once its shell ended: kept, read only), until it is closed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Tab {
    id: Id,
    name: String,
    ended: bool,
}

/// Where a Run goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    In(Id),
    New,
}

/// A code block's menu of terminals: the Run button it opens from, the terminals ready for a command (as the server
/// said when it opened), the one lit first, and what it runs.
#[derive(Clone)]
struct Menu {
    button: web_sys::Element,
    ready: Vec<TerminalSession>,
    lit: usize,
    command: String,
    block: web_sys::Element,
}

/// What a code block's Run offers, from the terminals open (as the server lists them, in the order they opened): those
/// ready for a command, the one in front lit first (else the first). None ready, there is no menu to show: the block
/// runs in a new terminal at once.
fn run_offers(open: &[TerminalSession], front: Option<Id>) -> Option<(Vec<TerminalSession>, usize)> {
    let ready: Vec<TerminalSession> = open.iter().filter(|t| t.ready).cloned().collect();
    if ready.is_empty() {
        return None;
    }
    let lit = ready.iter().position(|t| Some(t.id) == front).unwrap_or(0);
    Some((ready, lit))
}

/// A shell's folder as the menu shows it, quietly: whole if it is short, else its last two folders after an ellipsis
/// (or its last one, or the end of that one if even it is long).
fn short_folder(folder: &str) -> String {
    const LONGEST: usize = 28;
    let length = |text: &str| text.chars().count();
    if length(folder) <= LONGEST {
        return folder.to_owned();
    }
    let parts: Vec<&str> = folder.split('/').filter(|p| !p.is_empty()).collect();
    let two = parts[parts.len().saturating_sub(2)..].join("/");
    let last = parts.last().copied().unwrap_or_default();
    if length(&two) < LONGEST - 1 {
        format!("…/{two}")
    } else if length(last) < LONGEST - 1 {
        format!("…/{last}")
    } else {
        let end: String = last.chars().skip(length(last) - (LONGEST - 1)).collect();
        format!("…{end}")
    }
}

/// A terminal drawn in the page, and its live connection.
struct Live {
    terminal: Terminal,
    fit: FitAddon,
    host: web_sys::HtmlElement,
    socket: Option<web_sys::WebSocket>,
    /// Counts the connections, so that only the current one's end reconnects.
    connection: u32,
    /// Whether it says it ended, under what it showed (once a connection replayed that).
    ended_shown: bool,
    /// The connection's replay is being drawn (its first frame): the terminal takes the sizes it was printed at, which
    /// the server is not told; then it fits itself to its pane, and says its size.
    replaying: bool,
    /// The connection's first frame, its replay, has not come yet.
    awaiting_replay: bool,
    /// What xterm.js and the socket call, kept alive as long as they are (never read).
    #[allow(dead_code)]
    listeners: Vec<Closure<dyn FnMut(JsValue)>>,
    #[allow(dead_code)]
    socket_listeners: Vec<Closure<dyn FnMut(JsValue)>>,
}

/// An observer, and what it calls.
type Observer = (JsValue, Closure<dyn FnMut(JsValue)>);

thread_local! {
    static LIVE: RefCell<HashMap<Id, Live>> = RefCell::new(HashMap::new());
    /// xterm.js loading (or loaded).
    static XTERM: RefCell<Option<js_sys::Promise>> = const { RefCell::new(None) };
    /// What watches the terminals' size and the theme, while their pane is there.
    static OBSERVERS: RefCell<Vec<Observer>> = const { RefCell::new(Vec::new()) };
    /// The terminals closed in this page: never brought back by a list the server gave before it heard of it.
    static CLOSED: RefCell<HashSet<Id>> = RefCell::new(HashSet::new());
}

fn document() -> Option<web_sys::Document> {
    web_sys::window()?.document()
}

/// Loads xterm.js and its fit addon (their scripts and style sheet), once; a failed load is tried again next time.
async fn load_xterm() -> bool {
    let promise = XTERM.with_borrow_mut(|slot| slot.get_or_insert_with(start_loading).clone());
    let loaded = JsFuture::from(promise).await.is_ok();
    if !loaded {
        XTERM.with_borrow_mut(|slot| *slot = None);
    }
    loaded
}

/// Waits for an element that loads something (a script, a style sheet) once it is in the page.
fn loading(element: &web_sys::HtmlElement) -> js_sys::Promise {
    js_sys::Promise::new(&mut |resolve, reject| {
        let loaded = Closure::once_into_js(move || {
            let _ = resolve.call0(&JsValue::NULL);
        });
        let failed = Closure::once_into_js(move || {
            let _ = reject.call0(&JsValue::NULL);
        });
        element.set_onload(Some(loaded.unchecked_ref()));
        element.set_onerror(Some(failed.unchecked_ref()));
    })
}

/// Puts xterm.js's style sheet and scripts in the page: done when all are loaded (the style sheet too, so that a
/// terminal is measured with it).
fn start_loading() -> js_sys::Promise {
    let (Some(document), Some(head)) = (document(), document().and_then(|d| d.head())) else {
        return js_sys::Promise::reject(&JsValue::NULL);
    };
    let waits = js_sys::Array::new();
    if let Some(link) = document.create_element("link").ok().and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
        let _ = link.set_attribute("rel", "stylesheet");
        let _ = link.set_attribute("href", XTERM_CSS);
        waits.push(&loading(&link));
        let _ = head.append_child(&link);
    }
    for src in XTERM_SCRIPTS {
        let Some(script) = document.create_element("script").ok().and_then(|e| e.dyn_into::<web_sys::HtmlScriptElement>().ok())
        else {
            return js_sys::Promise::reject(&JsValue::NULL);
        };
        // In order: the addon after the terminal.
        script.set_async(false);
        script.set_src(src);
        waits.push(&loading(&script));
        let _ = head.append_child(&script);
    }
    // The code font too, so that a terminal is measured in it (if it fails to load, the fallback is measured).
    if let Ok(fonts) = js_sys::Reflect::get(&document, &"fonts".into())
        && let Ok(load) = js_sys::Reflect::get(&fonts, &"load".into()).and_then(JsCast::dyn_into::<js_sys::Function>)
        && let Ok(font) = load.call1(&fonts, &"13px \"Geist Mono\"".into()).and_then(JsCast::dyn_into::<js_sys::Promise>)
    {
        let settled = Closure::<dyn FnMut(JsValue)>::new(|_| {});
        waits.push(&font.catch(&settled));
        settled.forget();
    }
    js_sys::Promise::all(&waits)
}

/// A theme token's colour (`--surface`, a bare `r g b`) as xterm.js reads it, with `alpha` if given.
fn token(style: &web_sys::CssStyleDeclaration, name: &str, alpha: Option<f64>) -> Option<String> {
    let value = style.get_property_value(name).ok()?;
    let parts: Vec<&str> = value.split_whitespace().collect();
    let [r, g, b] = parts.as_slice() else { return None };
    Some(match alpha {
        Some(alpha) => format!("rgba({r}, {g}, {b}, {alpha})"),
        None => format!("rgb({r}, {g}, {b})"),
    })
}

fn root_style() -> Option<web_sys::CssStyleDeclaration> {
    let root = document()?.document_element()?;
    web_sys::window()?.get_computed_style(&root).ok().flatten()
}

/// The terminal's colours, from the theme: its text, the accent for the cursor and the selection, and a clear
/// background, its pane's half see-through surface showing through (`.terminal-body`; the surface's colour still what
/// the text is kept readable against; xterm.js's own style sheet paints its `xterm-viewport` black, which styles.css
/// clears). The other colours are xterm.js's own, made readable on the theme's background.
fn theme() -> JsValue {
    let theme = js_sys::Object::new();
    if let Some(style) = root_style() {
        for (key, name, alpha) in [
            ("background", "--surface", Some(0.0)),
            ("foreground", "--text", None),
            ("cursor", "--accent", None),
            ("cursorAccent", "--surface", None),
            ("selectionBackground", "--accent", Some(0.25)),
            ("selectionInactiveBackground", "--accent", Some(0.15)),
        ] {
            if let Some(colour) = token(&style, name, alpha) {
                let _ = js_sys::Reflect::set(&theme, &key.into(), &colour.into());
            }
        }
    }
    theme.into()
}

fn options() -> JsValue {
    let options = js_sys::Object::new();
    let font = root_style()
        .and_then(|s| s.get_property_value("--font-mono").ok())
        .map(|f| f.trim().to_owned())
        .filter(|f| !f.is_empty())
        .unwrap_or_else(|| "monospace".to_owned());
    for (key, value) in [
        ("fontFamily", JsValue::from_str(&font)),
        ("fontSize", 13.into()),
        ("cursorBlink", true.into()),
        ("scrollback", 5000.into()),
        ("minimumContrastRatio", 4.5.into()),
        ("allowTransparency", true.into()),
        ("theme", theme()),
        // (A replay asks it to take the sizes the terminal had as it printed: see `Live::replaying`.)
        ("windowOptions", window_options()),
    ] {
        let _ = js_sys::Reflect::set(&options, &key.into(), &value);
    }
    options.into()
}

/// What a program may ask of the terminal's window: only to take a size in characters (a replay's requests).
fn window_options() -> JsValue {
    let options = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&options, &"setWinSizeChars".into(), &true.into());
    options.into()
}

/// The address of a terminal's live connection.
fn socket_url(id: Id) -> Option<String> {
    let location = web_sys::window()?.location();
    let scheme = if location.protocol().ok()? == "https:" { "wss" } else { "ws" };
    Some(format!("{scheme}://{}{}", location.host().ok()?, crate::api::ws_path(&format!("/api/terminal/sessions/{id}/ws"))))
}

/// Sends what is typed into a terminal to the server.
fn send_bytes(id: Id, bytes: &[u8]) {
    LIVE.with_borrow(|live| {
        if let Some(socket) = live.get(&id).and_then(|l| l.socket.as_ref())
            && socket.ready_state() == web_sys::WebSocket::OPEN
        {
            let _ = socket.send_with_u8_array(bytes);
        }
    });
}

/// Tells the server a terminal's size, if the page is in sight: the shell takes the size of the device in use, and a
/// page out of sight (on a phone in a pocket, reconnecting) never takes it from the one in use, whose lines the shell
/// would then wrap at another width than the one they are drawn at.
fn send_size(id: Id, cols: u32, rows: u32) {
    if document().is_none_or(|d| d.hidden()) {
        return;
    }
    LIVE.with_borrow(|live| {
        if let Some(socket) = live.get(&id).and_then(|l| l.socket.as_ref())
            && socket.ready_state() == web_sys::WebSocket::OPEN
        {
            let _ = socket.send_with_str(&format!(r#"{{"resize":{{"cols":{cols},"rows":{rows}}}}}"#));
        }
    });
}

/// Shows the terminal in front, and hides the others.
fn arrange(front: Option<Id>) {
    LIVE.with_borrow(|live| {
        for (id, l) in live {
            let _ = l.host.style().set_property("display", if Some(*id) == front { "block" } else { "none" });
        }
    });
}

/// Fits the terminal in front to its pane, and tells the server its size, changed or not (another device may have
/// changed the shell's meanwhile).
fn fit(front: Option<Id>) {
    // (Not while its replay is drawn at the sizes it was printed at: it fits itself once it is, see `replayed`.)
    let fitted = LIVE.with_borrow(|live| {
        let l = front.and_then(|id| live.get(&id)).filter(|l| !l.replaying)?;
        let _ = l.fit.fit();
        Some(())
    });
    if let (Some(id), Some(())) = (front, fitted) {
        say_size(id);
    }
}

/// Tells the server a terminal's size as it is drawn here (see `send_size`).
fn say_size(id: Id) {
    let size = LIVE.with_borrow(|live| live.get(&id).map(|l| (l.terminal.cols(), l.terminal.rows())));
    if let Some((cols, rows)) = size {
        send_size(id, cols, rows);
    }
}

/// Forgets a terminal drawn in the page: its connection closed, its drawing gone.
fn drop_live(id: Id) {
    let Some(live) = LIVE.with_borrow_mut(|lives| lives.remove(&id)) else { return };
    if let Some(socket) = &live.socket {
        socket.set_onclose(None);
        let _ = socket.close();
    }
    let _ = live.terminal.dispose();
    live.host.remove();
}

/// The admin's terminals, shared by the whole app (in Sycamore's context).
#[derive(Clone, Copy)]
pub struct Terminals {
    store: Store,
    /// The part of the Server view in front on a phone, where its stats and its terminals take turns (a computer shows
    /// both).
    pub part: Signal<Part>,
    /// The terminals, in the order they were opened.
    tabs: Signal<Vec<Tab>>,
    /// The one in front.
    active: Signal<Option<Id>>,
    menu: Signal<Option<Menu>>,
    /// Where the terminals are drawn, while their pane is there.
    screens: Signal<Option<web_sys::HtmlElement>>,
    /// Whether the view has had a terminal in it in this page (else the first time it shows them, one opens).
    had_one: Signal<bool>,
}

impl Terminals {
    pub fn new(store: Store) -> Self {
        let terminals = Self {
            store,
            part: create_signal(Part::Stats),
            tabs: create_signal(Vec::new()),
            active: create_signal(None),
            menu: create_signal(None),
            screens: create_signal(None),
            had_one: create_signal(false),
        };
        terminals.follow();
        terminals
    }

    /// Keeps the list in line with the server's, as the admin's other devices open and close terminals: when the
    /// server says they changed, and when the page shows again (what it missed while hidden or asleep).
    fn follow(self) {
        let store = self.store;
        create_effect(move || {
            if store.terminals_version.get() > 0 && store.terminal.get_untracked() {
                spawn_local(self.refresh());
            }
        });
        let Some(document) = document() else { return };
        let shown = document.clone();
        let on_show = Closure::<dyn FnMut(JsValue)>::new(move |_| {
            if !shown.hidden() && store.terminal.get_untracked() && store.online.get_untracked() {
                spawn_local(self.refresh());
                // (This device is in use again: the terminal in front takes its size.)
                if self.in_view() {
                    fit(self.active.get_untracked());
                }
            }
        });
        let _ = document.add_event_listener_with_callback("visibilitychange", on_show.as_ref().unchecked_ref());
        // (For the page's whole life.)
        on_show.forget();
    }

    /// Whether the terminals are in view: the Server view shows, with its terminals (a computer always shows them; a
    /// phone, when they are the part in front).
    fn in_view(self) -> bool {
        self.store.screen.get_untracked() == Screen::Server
            && (self.part.get_untracked() == Part::Terminal || !crate::store::narrow())
    }

    /// Opens the Server view on the terminals (their part in front on a phone), from wherever the person is.
    pub fn reveal(self) {
        self.part.set(Part::Terminal);
        crate::server::open(self.store);
    }

    /// The terminals came into view: their list comes in line with the server's, and the one in front is drawn,
    /// connected and fitted (the keyboard stays where it is). The first time in the page, with none open, one opens.
    pub fn came_into_view(self) {
        // (Not while the server cannot be reached: they reconnect by themselves once it can.)
        if !self.store.online.get_untracked() {
            return;
        }
        spawn_local(async move {
            self.refresh().await;
            match self.shown() {
                Some(id) => {
                    self.had_one.set(true);
                    self.activate(id, false);
                }
                None if !self.had_one.get_untracked() && self.in_view() => {
                    self.had_one.set(true);
                    self.open_new(false).await;
                }
                None => {}
            }
        });
    }

    /// The terminal the view shows in front: the one in front if it is still there (open or ended), else the first one
    /// open, else the last one that ended. None only when there is no terminal at all.
    fn shown(self) -> Option<Id> {
        let active = self.active.get_untracked();
        self.tabs.with_untracked(|tabs| {
            tabs.iter()
                .find(|t| Some(t.id) == active)
                .or_else(|| tabs.iter().find(|t| !t.ended))
                .or_else(|| tabs.last())
                .map(|t| t.id)
        })
    }

    /// The terminal a Run goes to: the one in front, else the first one open.
    fn front(self) -> Option<Id> {
        let active = self.active.get_untracked();
        self.tabs.with_untracked(|tabs| {
            tabs.iter().find(|t| Some(t.id) == active && !t.ended).or_else(|| tabs.iter().find(|t| !t.ended)).map(|t| t.id)
        })
    }

    /// Brings the list in line with the server's: the terminals opened elsewhere come in, those that ended are marked
    /// so, and those the server no longer has (an admin closed them, here or on another device) go.
    async fn refresh(self) {
        self.fetch().await;
    }

    /// Brings the list in line with the server's (see `refresh`), and answers it as the server gave it: each terminal,
    /// open or ended, whether it is ready for a command now, and where its shell is. None if the server could not be
    /// asked (the page says why).
    async fn fetch(self) -> Option<Vec<TerminalSession>> {
        // (One opened here while the server answered is not in its answer, and stays.)
        let known: Vec<Id> = self.tabs.with_untracked(|tabs| tabs.iter().map(|t| t.id).collect());
        match api::get::<Vec<TerminalSession>>("/api/terminal/sessions").await {
            Ok(kept) => {
                for id in known.into_iter().filter(|id| !kept.iter().any(|s| s.id == *id)) {
                    self.remove(id, false);
                }
                let mut ended = Vec::new();
                self.tabs.update(|tabs| {
                    for session in &kept {
                        match tabs.iter_mut().find(|t| t.id == session.id) {
                            Some(tab) if session.ended && !tab.ended => {
                                tab.ended = true;
                                ended.push(tab.id);
                            }
                            Some(_) => {}
                            None if CLOSED.with_borrow(|closed| closed.contains(&session.id)) => {}
                            None => tabs.push(Tab { id: session.id, name: session.name.clone(), ended: session.ended }),
                        }
                    }
                });
                for id in ended {
                    write_ended(id);
                }
                Some(kept)
            }
            Err(e) => {
                self.store.fail(e);
                None
            }
        }
    }

    /// Opens a terminal on the server, in front (with the keyboard in it if `focus`).
    async fn open_new(self, focus: bool) -> Option<Id> {
        match api::post::<TerminalSession>("/api/terminal/sessions", &()).await {
            Ok(session) => {
                let id = session.id;
                self.had_one.set(true);
                // (Unless the server's word that it opened brought it in first.)
                self.tabs.update(|tabs| {
                    if !tabs.iter().any(|t| t.id == id) {
                        tabs.push(Tab { id, name: session.name, ended: false });
                    }
                });
                self.activate(id, focus);
                Some(id)
            }
            Err(e) => {
                self.store.fail(e);
                None
            }
        }
    }

    /// Puts a terminal in front: drawn (and connected) if it is not yet, fitted, and the keyboard in it if `focus`.
    fn activate(self, id: Id, focus: bool) {
        self.active.set(Some(id));
        arrange(Some(id));
        spawn_local(async move {
            if !self.draw(id).await || self.active.get_untracked() != Some(id) {
                return;
            }
            arrange(Some(id));
            // Once the view is laid out.
            TimeoutFuture::new(30).await;
            fit(Some(id));
            if focus {
                // Once the view shows (a cross-fade switches to it once the browser has pictured the page): the keyboard
                // cannot go into a view still hidden.
                for _ in 0..20 {
                    if self.store.screen.get_untracked() == Screen::Server {
                        break;
                    }
                    TimeoutFuture::new(50).await;
                }
                LIVE.with_borrow(|live| {
                    if let Some(l) = live.get(&id) {
                        let _ = l.terminal.focus();
                    }
                });
            }
        });
    }

    /// Connects again, at once, every terminal drawn whose connection is down (the page's own connection came back:
    /// so has the server, most likely), rather than wait for its next try; and reads the list again (a restart of the
    /// server ended every shell: their tabs say so).
    pub fn reconnect(self) {
        if self.tabs.with_untracked(|tabs| !tabs.is_empty()) {
            spawn_local(self.refresh());
        }
        let down: Vec<Id> = LIVE.with_borrow(|live| {
            live.iter()
                .filter(|(_, l)| {
                    l.socket.as_ref().is_none_or(|s| {
                        s.ready_state() != web_sys::WebSocket::OPEN && s.ready_state() != web_sys::WebSocket::CONNECTING
                    })
                })
                .map(|(id, _)| *id)
                .collect()
        });
        for id in down {
            if self.tabs.with_untracked(|tabs| tabs.iter().any(|t| t.id == id && !t.ended)) {
                self.connect(id, 0);
            }
        }
    }

    /// Draws a terminal in its pane and connects it, unless it is already.
    async fn draw(self, id: Id) -> bool {
        if LIVE.with_borrow(|live| live.contains_key(&id)) {
            return true;
        }
        if !load_xterm().await {
            self.store.notice.set(Some(tr("The terminal could not be loaded. Reload the page and try again.").into()));
            return false;
        }
        // (Drawn meanwhile, or closed, or the pane gone.)
        if LIVE.with_borrow(|live| live.contains_key(&id)) {
            return true;
        }
        let listed = self.tabs.with_untracked(|tabs| tabs.iter().any(|t| t.id == id));
        let (true, Some(screens), Some(document)) = (listed, self.screens.get_clone_untracked(), document()) else {
            return false;
        };
        let Some(host) = document.create_element("div").ok().and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) else {
            return false;
        };
        let (Ok(terminal), Some(fit)) = (Terminal::new(&options()), fit_addon()) else {
            self.store.notice.set(Some(tr("The terminal could not be loaded. Reload the page and try again.").into()));
            return false;
        };
        host.set_class_name("terminal-host");
        // Opened where it shows if it is in front, so it is measured at once.
        let front = self.active.get_untracked() == Some(id);
        let _ = host.style().set_property("display", if front { "block" } else { "none" });
        let _ = screens.append_child(&host);
        let _ = terminal.load_addon(&fit);
        let _ = terminal.open(&host);
        if front {
            let _ = fit.fit();
        }
        let typed = Closure::<dyn FnMut(JsValue)>::new(move |data: JsValue| {
            send_bytes(id, data.as_string().unwrap_or_default().as_bytes());
        });
        // (Some mouse reports: one character per byte.)
        let binary = Closure::<dyn FnMut(JsValue)>::new(move |data: JsValue| {
            let bytes: Vec<u8> = data.as_string().unwrap_or_default().chars().map(|c| c as u8).collect();
            send_bytes(id, &bytes);
        });
        let resized = Closure::<dyn FnMut(JsValue)>::new(move |size: JsValue| {
            // (A replay's sizes are the terminal's past ones, not this device's.)
            if LIVE.with_borrow(|live| live.get(&id).is_none_or(|l| l.replaying)) {
                return;
            }
            let read = |key: &str| js_sys::Reflect::get(&size, &key.into()).ok().and_then(|v| v.as_f64()).unwrap_or(0.0);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            send_size(id, read("cols") as u32, read("rows") as u32);
        });
        terminal.on_data(typed.as_ref().unchecked_ref());
        // (Polybius's keyboard on a phone sends its keys through this: `keyboard.js`.)
        if let Ok(Some(field)) = host.query_selector("textarea") {
            let _ = js_sys::Reflect::set(&field, &JsValue::from_str("polybiusType"), typed.as_ref());
        }
        terminal.on_binary(binary.as_ref().unchecked_ref());
        terminal.on_resize(resized.as_ref().unchecked_ref());
        LIVE.with_borrow_mut(|live| {
            live.insert(
                id,
                Live {
                    terminal,
                    fit,
                    host,
                    socket: None,
                    connection: 0,
                    ended_shown: false,
                    replaying: false,
                    awaiting_replay: false,
                    listeners: vec![typed, binary, resized],
                    socket_listeners: Vec::new(),
                },
            );
        });
        // Ended or not: the server replays what it kept (an ended one's, then that it ended).
        self.connect(id, 0);
        true
    }

    /// Connects a terminal drawn in the page: what the server kept is replayed into it, then it is live (an ended one's
    /// connection says it ended, and closes). A connection that drops comes back, waiting longer each time (up to 15
    /// seconds), unless the terminal ended or is gone.
    fn connect(self, id: Id, attempt: u32) {
        let Some(socket) = socket_url(id).and_then(|url| web_sys::WebSocket::new(&url).ok()) else { return };
        socket.set_binary_type(web_sys::BinaryType::Arraybuffer);
        let Some(connection) = LIVE.with_borrow_mut(|live| {
            live.get_mut(&id).map(|l| {
                l.connection += 1;
                l.connection
            })
        }) else {
            let _ = socket.close();
            return;
        };
        let opened = Closure::<dyn FnMut(JsValue)>::new(move |_| {
            LIVE.with_borrow_mut(|live| {
                if let Some(l) = live.get_mut(&id) {
                    let _ = l.terminal.reset();
                    l.ended_shown = false;
                    l.replaying = true;
                    l.awaiting_replay = true;
                }
            });
        });
        let received = Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
            let data = event.unchecked_into::<web_sys::MessageEvent>().data();
            if let Some(buffer) = data.dyn_ref::<js_sys::ArrayBuffer>() {
                let bytes = js_sys::Uint8Array::new(buffer);
                LIVE.with_borrow_mut(|live| {
                    let Some(l) = live.get_mut(&id) else { return };
                    // (What comes while it is drawn was laid out at the size the replay ends at, which it still has.)
                    if std::mem::take(&mut l.awaiting_replay) {
                        // Drawn at the sizes it was printed at, then fitted to the pane (its lines reflowed), and its
                        // size said.
                        let done = Closure::once_into_js(move || replayed(id));
                        let _ = l.terminal.write_bytes_then(&bytes, &done);
                    } else {
                        let _ = l.terminal.write_bytes(&bytes);
                    }
                });
            } else if data.as_string().is_some_and(|text| text.contains("\"ended\"")) {
                self.ended(id);
                write_ended(id);
            }
        });
        let closed = Closure::<dyn FnMut(JsValue)>::new(move |_| {
            let current = LIVE.with_borrow(|live| live.get(&id).is_some_and(|l| l.connection == connection));
            let ended = self.tabs.with_untracked(|tabs| tabs.iter().find(|t| t.id == id).is_none_or(|t| t.ended));
            if !current || ended {
                return;
            }
            spawn_local(async move {
                TimeoutFuture::new((1_000u32 << attempt.min(4)).min(15_000)).await;
                if !LIVE.with_borrow(|live| live.get(&id).is_some_and(|l| l.connection == connection)) {
                    return;
                }
                // Gone from the server (an admin closed it): gone here too; else back (an ended one, kept across a
                // restart of the server, replayed again, then said ended).
                match api::get::<Vec<TerminalSession>>("/api/terminal/sessions").await {
                    Ok(kept) if !kept.iter().any(|s| s.id == id) => self.remove(id, false),
                    Err(e) if e.ends_session() || e.status == 403 || e.status == 404 => {
                        self.ended(id);
                        self.store.fail(e);
                    }
                    _ => self.connect(id, attempt + 1),
                }
            });
        });
        socket.set_onopen(Some(opened.as_ref().unchecked_ref()));
        socket.set_onmessage(Some(received.as_ref().unchecked_ref()));
        socket.set_onclose(Some(closed.as_ref().unchecked_ref()));
        LIVE.with_borrow_mut(|live| {
            if let Some(l) = live.get_mut(&id) {
                if let Some(old) = l.socket.replace(socket) {
                    old.set_onclose(None);
                    let _ = old.close();
                }
                l.socket_listeners = vec![opened, received, closed];
            }
        });
    }

    /// Marks a terminal ended (its shell exited, or the server stopped): it stays, read only, until it is closed.
    fn ended(self, id: Id) {
        let mut newly = false;
        self.tabs.update(|tabs| {
            if let Some(tab) = tabs.iter_mut().find(|t| t.id == id && !t.ended) {
                tab.ended = true;
                newly = true;
            }
        });
        if newly {
            write_ended(id);
        }
    }

    /// Closes a terminal for good: here, and on the server (an open one's shell hung up, an ended one deleted), so it
    /// goes from every device, and from what the agent may read.
    fn close(self, id: Id) {
        CLOSED.with_borrow_mut(|closed| closed.insert(id));
        self.remove(id, true);
        spawn_local(async move {
            match api::delete::<()>(&format!("/api/terminal/sessions/{id}")).await {
                Ok(()) => {}
                Err(e) if e.status == 404 => {}
                // (Still on the server: it comes back.)
                Err(e) => {
                    CLOSED.with_borrow_mut(|closed| closed.remove(&id));
                    self.store.fail(e);
                    self.refresh().await;
                }
            }
        });
    }

    /// Takes a terminal out of the view (closed here, or gone from the server): its drawing and connection gone, its
    /// tab too, and the tab beside it in front if it was (with the keyboard in it if `focus`).
    fn remove(self, id: Id, focus: bool) {
        drop_live(id);
        let neighbour = self.tabs.with_untracked(|tabs| {
            let at = tabs.iter().position(|t| t.id == id)?;
            tabs.get(at + 1).or_else(|| at.checked_sub(1).and_then(|before| tabs.get(before))).map(|t| t.id)
        });
        self.tabs.update(|tabs| tabs.retain(|t| t.id != id));
        if self.active.get_untracked() == Some(id) {
            match neighbour {
                Some(next) => self.activate(next, focus),
                None => self.active.set(None),
            }
        }
    }

    /// Runs a code block's commands in a terminal, and opens the Server view on it. The block (if given) then says
    /// where it ran.
    pub fn run(self, command: String, target: Target, block: Option<web_sys::Element>) {
        if command.trim().is_empty() {
            self.store.notice.set(Some(tr("There is nothing to run in this block.").into()));
            return;
        }
        spawn_local(async move {
            self.refresh().await;
            let id = match target {
                Target::In(id) => Some(id),
                Target::New => self.open_new(true).await,
            };
            let Some(id) = id else { return };
            self.reveal();
            // In front (drawn and connected if it is not yet), with the keyboard in it once the view shows; typed once
            // it shows what it prints (the server waits for its shell's prompt).
            self.activate(id, true);
            connected(id).await;
            match api::post::<TerminalSession>(&format!("/api/terminal/sessions/{id}/run"), &RunCommand { command }).await {
                Ok(session) => {
                    // (Something typed there and not run, or a program running in it: the server ran it in a new one.)
                    if session.id != id {
                        let busy = self.tabs.with_untracked(|tabs| tabs.iter().find(|t| t.id == id).map(|t| t.name.clone()));
                        self.refresh().await;
                        self.activate(session.id, true);
                        let busy = busy.unwrap_or_else(|| tr("That terminal").to_owned());
                        self.store.notice.set(Some(elsewhere_words(&busy, &session.name)));
                    }
                    if let Some(block) = block {
                        say_where_it_ran(&block, &session);
                    }
                }
                Err(e) if e.status == 404 || e.status == 409 => {
                    self.ended(id);
                    self.store.notice.set(Some(tr("That terminal has ended: run it in another.").into()));
                }
                Err(e) => self.store.fail(e),
            }
        });
    }

    /// A code block's Run: asks the server which terminals are ready for a command now, and offers them in a menu
    /// under the button, with a new one; with none ready, runs the block in a new terminal at once.
    fn offer(self, command: String, button: web_sys::Element, block: web_sys::Element) {
        if command.trim().is_empty() {
            self.store.notice.set(Some(tr("There is nothing to run in this block.").into()));
            return;
        }
        spawn_local(async move {
            let Some(open) = self.fetch().await else { return };
            match run_offers(&open, self.front()) {
                Some((ready, lit)) => self.menu.set(Some(Menu { button, ready, lit, command, block })),
                None => self.run(command, Target::New, Some(block)),
            }
        });
    }

    /// Shows a terminal, from a code block's "Show".
    fn show(self, id: Id) {
        if self.tabs.with_untracked(|tabs| !tabs.iter().any(|t| t.id == id)) {
            self.store.notice.set(Some(tr("That terminal was closed.").into()));
            return;
        }
        self.reveal();
        self.activate(id, true);
    }
}

/// Waits until a terminal drawn in the page is connected (at most a few seconds: the server replays to it whatever it
/// misses meanwhile).
async fn connected(id: Id) {
    for _ in 0..100 {
        let open = LIVE.with_borrow(|live| {
            live.get(&id).and_then(|l| l.socket.as_ref()).is_some_and(|s| s.ready_state() == web_sys::WebSocket::OPEN)
        });
        if open {
            return;
        }
        TimeoutFuture::new(50).await;
    }
}

/// What a Run says when it ran in a new terminal, not the one it was sent to.
fn elsewhere_words(busy: &str, new: &str) -> String {
    trf("{busy} had something typed or running, so it ran in a new one, {new}.", &[("busy", &busy), ("new", &new)])
}

/// A terminal's replay is drawn: it fits itself to its pane and says its size to the server, if it shows (else once it
/// does, see `fit`).
fn replayed(id: Id) {
    let shows = LIVE.with_borrow_mut(|live| {
        let l = live.get_mut(&id)?;
        l.replaying = false;
        Some(l.host.style().get_property_value("display").is_ok_and(|d| d != "none"))
    });
    // (One out of sight says nothing: the one in sight is the device's.)
    if shows == Some(true) {
        fit(Some(id));
    }
}

/// Says in a terminal drawn here that it ended, under what it showed, once.
fn write_ended(id: Id) {
    LIVE.with_borrow_mut(|live| {
        if let Some(l) = live.get_mut(&id).filter(|l| !l.ended_shown) {
            l.ended_shown = true;
            let ended = tr("This terminal has ended.");
            // (On a line of its own, nothing under it.)
            let _ = l.terminal.write_text(&format!("\r\n\x1b[J\x1b[2m{ended}\x1b[22m\r\n"));
        }
    });
}

/// Writes under a code block where it ran, with a button that shows that terminal.
fn say_where_it_ran(block: &web_sys::Element, session: &TerminalSession) {
    let Some(document) = document() else { return };
    let note = match block.query_selector(".code-ran").ok().flatten() {
        Some(note) => note,
        None => {
            let Ok(note) = document.create_element("p") else { return };
            note.set_class_name("code-ran");
            let _ = block.append_child(&note);
            note
        }
    };
    note.set_text_content(Some(&format!("{} · ", trf("Ran in {terminal}", &[("terminal", &session.name)]))));
    if let Ok(show) = document.create_element("button") {
        let _ = show.set_attribute("type", "button");
        let _ = show.set_attribute("data-code", "show");
        let _ = show.set_attribute("data-session", &session.id.to_string());
        show.set_text_content(Some(tr("Show")));
        let _ = note.append_child(&show);
    }
}

/// Shows that a code block was copied, for a moment, on its button.
fn show_copied(button: web_sys::Element) {
    let Some(glyph) = button.query_selector(".icon").ok().flatten() else { return };
    let before = glyph.get_attribute("style").unwrap_or_default();
    let _ = glyph.set_attribute("style", "--i:url(/icons/solar/linear/check-circle.svg)");
    let _ = button.set_attribute("aria-label", tr("Copied"));
    let _ = button.set_attribute("title", tr("Copied"));
    spawn_local(async move {
        TimeoutFuture::new(1_500).await;
        let _ = glyph.set_attribute("style", &before);
        let _ = button.set_attribute("aria-label", tr("Copy"));
        let _ = button.set_attribute("title", tr("Copy"));
    });
}

/// Acts on the buttons of code blocks (`data-code`), wherever Markdown is rendered: one listener for the page, before
/// anything else the click would reach (opening a message, following a link).
pub fn listen_for_code_buttons(store: Store, terminals: Terminals) {
    let on_click = Closure::<dyn FnMut(web_sys::MouseEvent)>::new(move |e: web_sys::MouseEvent| {
        let Some(button) = e
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .and_then(|el| el.closest("button[data-code]").ok().flatten())
        else {
            return;
        };
        // (A quote's Copy copies its text as it reads, line breaks included.)
        if let Some(quote) = button.closest(".quote-block").ok().flatten() {
            e.stop_propagation();
            e.prevent_default();
            let text = quote
                .query_selector("blockquote")
                .ok()
                .flatten()
                .and_then(|q| q.dyn_into::<web_sys::HtmlElement>().ok())
                .map(|q| q.inner_text())
                .unwrap_or_default();
            let shown = button.clone();
            crate::code::copy_then(text.trim().to_owned(), move |copied| {
                if copied {
                    show_copied(shown);
                } else {
                    store.notice.set(Some(tr("This browser would not copy it: select it and copy it instead.").into()));
                }
            });
            return;
        }
        let Some(block) = button.closest(".code-block").ok().flatten() else { return };
        e.stop_propagation();
        e.prevent_default();
        let text = block.query_selector("code").ok().flatten().and_then(|c| c.text_content()).unwrap_or_default();
        let lang = block.get_attribute("data-lang").unwrap_or_default();
        match button.get_attribute("data-code").as_deref() {
            Some("copy") => {
                let shown = button.clone();
                crate::code::copy_then(text.trim_end_matches('\n').to_owned(), move |copied| {
                    if copied {
                        show_copied(shown);
                    } else {
                        store.notice.set(Some(tr("This browser would not copy it: select it and copy it instead.").into()));
                    }
                });
            }
            // (Not again while its menu is open.)
            Some("run") if store.terminal.get_untracked() && terminals.menu.with_untracked(Option::is_none) => {
                terminals.offer(crate::markdown::commands(&lang, &text), button, block);
            }
            Some("show") => {
                if let Some(id) = button.get_attribute("data-session").and_then(|id| id.parse().ok()) {
                    terminals.show(id);
                }
            }
            _ => {}
        }
    });
    if let Some(document) = document() {
        let _ = document.add_event_listener_with_callback_and_bool("click", on_click.as_ref().unchecked_ref(), true);
    }
    on_click.forget(); // lives as long as the page
}

/// A code block's menu: the terminals ready for its command, each named as its tab (with where its shell is, quietly),
/// and a new one. It opens from the Run button, with the same list as every menu (menu.rs).
fn run_menu(terminals: Terminals) -> View {
    view! {
        (match terminals.menu.get_clone() {
            Some(menu) => {
                let mut choices: Vec<Choice<Target>> = menu
                    .ready
                    .iter()
                    .map(|t| {
                        let choice = Choice::new(Target::In(t.id), t.name.clone()).with_icon("programming");
                        match &t.folder {
                            Some(folder) => choice.with_detail(short_folder(folder)),
                            None => choice,
                        }
                    })
                    .collect();
                choices.push(Choice::new(Target::New, tr("New terminal")).with_icon("add-circle"));
                let Menu { button, lit, command, block, .. } = menu;
                crate::menu::anchored(
                    button,
                    tr("Run in"),
                    choices,
                    lit,
                    move |target| terminals.run(command.clone(), target, Some(block.clone())),
                    move || terminals.menu.set(None),
                )
            }
            None => view! {},
        })
    }
}

/// A terminal's tab: its name (and whether it ended), and its close button.
fn tab(terminals: Terminals, id: Id) -> View {
    let shown = create_selector(move || {
        terminals.tabs.with(|tabs| tabs.iter().find(|t| t.id == id).map(|t| (t.name.clone(), t.ended)).unwrap_or_default())
    });
    let front = create_selector(move || terminals.active.get() == Some(id));
    let ended = create_selector(move || shown.with(|(_, ended)| *ended));
    view! {
        div(class=move || if front.get() { "terminal-tab active" } else { "terminal-tab" }) {
            button(
                r#type="button",
                class="terminal-tab-name",
                role="tab",
                aria-selected=move || front.get().to_string(),
                on:click=move |_| terminals.activate(id, true),
            ) {
                (icon("programming", "h-4 w-4"))
                span { (shown.with(|(name, _)| name.clone())) }
                (if shown.with(|(_, ended)| *ended) { view! { span(class="text-faint") { (tr("ended")) } } } else { view! {} })
            }
            // (An ended one's is deleted: what it showed goes from every device, and from what the agent may read.)
            button(
                r#type="button",
                class="terminal-tab-close",
                aria-label=move || if ended.get() { tr("Delete the terminal") } else { tr("Close the terminal") },
                title=move || if ended.get() { tr("Delete") } else { tr("Close") },
                on:click=move |_| terminals.close(id),
            ) { (icon("close-circle", "h-4 w-4")) }
        }
    }
}

/// Watches the pane's size (to fit the terminal in front: the view resized, or the line between the stats and the
/// terminals dragged) and the theme (to recolour every terminal).
fn observe(terminals: Terminals, screens: &web_sys::HtmlElement) {
    let resized = Closure::<dyn FnMut(JsValue)>::new(move |_| fit(terminals.active.get_untracked()));
    if let Ok(observer) = web_sys::ResizeObserver::new(resized.as_ref().unchecked_ref()) {
        observer.observe(screens);
        OBSERVERS.with_borrow_mut(|o| o.push((observer.into(), resized)));
    }
    let recoloured = Closure::<dyn FnMut(JsValue)>::new(move |_| {
        let theme = theme();
        LIVE.with_borrow(|live| {
            for l in live.values() {
                let _ = js_sys::Reflect::set(&l.terminal.options(), &"theme".into(), &theme);
            }
        });
    });
    if let (Ok(observer), Some(root)) =
        (web_sys::MutationObserver::new(recoloured.as_ref().unchecked_ref()), document().and_then(|d| d.document_element()))
    {
        let watched = web_sys::MutationObserverInit::new();
        watched.set_attributes(true);
        watched.set_attribute_filter(&js_sys::Array::of2(&"data-theme".into(), &"data-mode".into()));
        let _ = observer.observe_with_options(&root, &watched);
        OBSERVERS.with_borrow_mut(|o| o.push((observer.into(), recoloured)));
    }
}

fn stop_observing() {
    for (observer, _) in OBSERVERS.with_borrow_mut(std::mem::take) {
        if let Some(observer) = observer.dyn_ref::<web_sys::ResizeObserver>() {
            observer.disconnect();
        } else if let Some(observer) = observer.dyn_ref::<web_sys::MutationObserver>() {
            observer.disconnect();
        }
    }
}

/// The terminals' pane, for the admin: the lower part of the Server view (its second part on a phone), its tabs above
/// the terminal in front. It stays in the page while another view shows, so the terminals go on.
#[component]
pub fn TerminalPane() -> View {
    let terminals = use_context::<Terminals>();
    let store = terminals.store;
    let screens = create_node_ref();
    on_mount(move || {
        let Some(element) = screens.try_get().and_then(|n| n.dyn_into::<web_sys::HtmlElement>().ok()) else { return };
        observe(terminals, &element);
        terminals.screens.set(Some(element));
    });
    on_cleanup(move || {
        stop_observing();
        let ids: Vec<Id> = LIVE.with_borrow(|live| live.keys().copied().collect());
        for id in ids {
            drop_live(id);
        }
        terminals.screens.set(None);
        // The rest once the pane is gone (unless another took its place meanwhile).
        spawn_local(async move {
            if terminals.screens.with_untracked(Option::is_none) {
                terminals.tabs.set(Vec::new());
                terminals.active.set(None);
                terminals.menu.set(None);
            }
        });
    });
    // In view again (the view opened, or on a phone, the terminals' part chosen): the list comes in line with the
    // server's, and the terminal in front fits what may have changed meanwhile.
    let shows = create_selector(move || store.screen.get() == Screen::Server);
    let part = create_selector(move || terminals.part.get());
    create_effect(move || {
        part.track();
        if shows.get() {
            untrack(|| terminals.came_into_view());
        }
    });
    // The page's own connection came back: so most likely has the server, and the terminals reconnect at once.
    let online = create_selector(move || store.online.get());
    create_effect(move || {
        if online.get() {
            untrack(|| terminals.reconnect());
        }
    });
    let ids = create_selector(move || terminals.tabs.with(|tabs| tabs.iter().map(|t| t.id).collect::<Vec<_>>()));

    // Its glass is a layer behind its parts (`layered`), so what passes behind the pane shows through it, blurred, and
    // the tabs pass under their own blurs; its height is kept on the view for the stats' cards, which go on down behind
    // it (`data-size-var`).
    view! {
        section(class="server-terminal glass pane layered", aria-label=tr("Terminals"), data-size-var="--terminal-height") {
            div(class="terminal-bar") {
                // The tabs scroll under the new terminal's button and out at the pane's edges, through these blurs.
                div(class="terminal-tabs-blur start", data-blur="to left", aria-hidden="true")
                div(class="terminal-tabs-blur end", data-blur="to right", aria-hidden="true")
                div(class="terminal-tabs") {
                    div(class="terminal-tab-list", role="tablist") {
                        Keyed(list=ids, view=move |id| tab(terminals, id), key=|id| *id)
                    }
                    button(
                        r#type="button",
                        class="btn btn-icon terminal-new",
                        aria-label=tr("New terminal"),
                        title=tr("New terminal"),
                        on:click=move |_| spawn_local(async move {
                            terminals.open_new(true).await;
                        }),
                    ) { (icon("add-circle", "h-[18px] w-[18px]")) }
                }
            }
            div(class="terminal-body") {
                div(r#ref=screens, class="terminal-screens")
                (if ids.with(Vec::is_empty) {
                    view! {
                        div(class="terminal-empty") {
                            p { (tr("No terminal is open.")) }
                            button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| spawn_local(async move {
                                terminals.open_new(true).await;
                            })) { (icon("add-circle", "h-4 w-4")) (tr("New terminal")) }
                        }
                    }
                } else {
                    view! {}
                })
            }
        }
    }
}

/// A code block's menu of terminals, over everything (code blocks are in the conversations, not in the Server view).
#[component]
pub fn RunMenu() -> View {
    run_menu(use_context::<Terminals>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use polybius_protocol::testing::terminal;

    fn session(n: i64, ready: bool, folder: Option<&str>) -> TerminalSession {
        TerminalSession {
            id: terminal(n),
            name: format!("Terminal {n}"),
            ready,
            folder: folder.map(str::to_owned),
            ended: false,
            ended_at: None,
        }
    }

    #[test]
    fn a_run_offers_the_terminals_ready_for_it() {
        let open =
            [session(1, true, Some("~")), session(2, false, None), session(3, true, Some("/srv")), session(4, false, None)];
        // Only those ready, in the order they opened; the one in front lit first, if it is one of them.
        let (ready, lit) = run_offers(&open, Some(terminal(3))).unwrap();
        assert_eq!(ready.iter().map(|t| t.id).collect::<Vec<_>>(), [terminal(1), terminal(3)]);
        assert_eq!(lit, 1);
        // The one in front busy, or none in front: the first one ready.
        assert_eq!(run_offers(&open, Some(terminal(2))).unwrap().1, 0);
        assert_eq!(run_offers(&open, None).unwrap().1, 0);
        // None ready, or none open: no menu (a new terminal at once).
        assert!(run_offers(&[session(1, false, None), session(2, false, Some("~"))], Some(terminal(1))).is_none());
        assert!(run_offers(&[], None).is_none());
        // An ended one is never offered (the server never says it is ready), even in front.
        let gone = TerminalSession { ended: true, ended_at: Some(1), ..session(5, false, None) };
        assert!(run_offers(std::slice::from_ref(&gone), Some(terminal(5))).is_none());
        assert_eq!(
            run_offers(&[gone, session(6, true, None)], Some(terminal(5))).unwrap().0.iter().map(|t| t.id).collect::<Vec<_>>(),
            [terminal(6)]
        );
    }

    #[test]
    fn a_folder_shows_short() {
        assert_eq!(short_folder("~"), "~");
        assert_eq!(short_folder("/"), "/");
        assert_eq!(short_folder("~/polybius-data/channels"), "~/polybius-data/channels");
        // Long: its last two folders, or its last one, or that one's end.
        assert_eq!(short_folder("~/polybius-data/channels/polybius/copies/ada"), "…/copies/ada");
        assert_eq!(short_folder("/srv/a-very-long-folder-name/another-long-folder"), "…/another-long-folder");
        assert_eq!(short_folder("/srv/x/a-folder-name-far-too-long-to-show"), "…r-name-far-too-long-to-show");
        assert_eq!(short_folder("/srv/x/a-folder-name-far-too-long-to-show").chars().count(), 28);
    }

    #[test]
    fn a_run_says_where_it_went_instead() {
        assert_eq!(
            elsewhere_words("Terminal 2", "Terminal 3"),
            "Terminal 2 had something typed or running, so it ran in a new one, Terminal 3."
        );
    }
}
