//! The server's resources, live (the admin, and the parties the admin lets watch the server): the upper part of the
//! Server view (`server.rs`; its first part on a phone).
//!
//! While the view shows, it holds a live connection to `/api/monitor/live`: the server's one sampler sends what it kept
//! of the last ten minutes, then a sample every two seconds; once another view shows, the connection closes, and
//! nothing streams. A dropped connection comes back by itself (at once when the page's own connection does); a refused
//! one (the right taken back) says so.
//!
//! A row of key numbers stays in view at the top: the processors, the memory, the fullest disk, the network, each
//! graphics card, the hottest sensor and Polybius itself, each with a ring that fills as it does. Under it, the cards,
//! in a grid as wide as the view allows (stacked on a phone), scroll in their own area: the processors, the memory, the
//! disks, the network, each graphics card, the temperatures, the busiest processes, and Polybius itself. The charts use
//! the theme's tokens only, as the profile's do: thin lines in the accent (a second series in a lighter step of the same
//! ramp, named in a legend), hairline axes in the border's colour, and tooltips; numbers in tabular figures, with their
//! units. A wider card draws its chart taller.

use std::{cell::RefCell, rc::Rc};

use gloo_timers::future::TimeoutFuture;
use polybius_protocol::{
    Id,
    monitor::{HISTORY_MS, Machine, MonitorFrame, MonitorGrant, Point, Sample},
};
use sycamore::prelude::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{decimal, plural, tr, trf},
    store::{Phase, Screen, Store},
    ui::icon,
};
/// The charts' drawing box: a unit per second of the history across, and their height.
const BOX_WIDTH: f64 = 600.0;
const BOX_HEIGHT: f64 = 40.0;
/// A gap this long between two samples breaks a chart's line (the server was away).
const GAP_MS: i64 = 45_000;
/// What separates a tooltip's value from what it is of (in `data-tip`).
const TIP_SEPARATOR: char = '\u{1f}';

// ---------------------------------------------------------------------------------------------------------------------
// Words and numbers.

/// A size's number, written in the language shown, and its binary unit (0 for bytes, 1 for KiB, … 5 for PiB).
fn size_parts(value: u64) -> (String, usize) {
    #[allow(clippy::cast_precision_loss)]
    let mut amount = value as f64;
    let mut unit = 0;
    while amount >= 1024.0 && unit < 5 {
        amount /= 1024.0;
        unit += 1;
    }
    let number = if unit == 0 {
        value.to_string()
    } else if amount < 100.0 {
        decimal(amount, 1)
    } else {
        decimal(amount, 0)
    };
    (number, unit)
}

/// A number with its binary unit, as the language writes them (`7.2 GiB`; `7,2 Gio` in French).
fn with_unit(number: &str, unit: usize) -> String {
    let values: &[(&str, &dyn std::fmt::Display)] = &[("n", &number)];
    match unit {
        0 => trf("{n} B", values),
        1 => trf("{n} KiB", values),
        2 => trf("{n} MiB", values),
        3 => trf("{n} GiB", values),
        4 => trf("{n} TiB", values),
        _ => trf("{n} PiB", values),
    }
}

/// A size in binary units: `512 B`, `7.2 GiB`, `512 MiB`.
pub fn bytes(value: u64) -> String {
    let (number, unit) = size_parts(value);
    with_unit(&number, unit)
}

/// A part of a whole, both in binary units, the unit said once when they share it: `7.2 of 15.3 GiB`,
/// `512 MiB of 15.3 GiB`.
pub fn bytes_of(part: u64, whole: u64) -> String {
    let ((part_number, part_unit), whole_words) = (size_parts(part), bytes(whole));
    let part_words = if part_unit == size_parts(whole).1 { part_number } else { with_unit(&part_number, part_unit) };
    trf("{part} of {whole}", &[("part", &part_words), ("whole", &whole_words)])
}

/// A rate: `1.2 MiB/s`.
pub fn rate(value: u64) -> String {
    format!("{}/s", bytes(value))
}

/// A share: `37 %` (`<1 %` for a little).
pub fn percent(value: f64) -> String {
    if value > 0.0 && value < 1.0 { "<1 %".to_owned() } else { format!("{value:.0} %") }
}

/// How long the system has been up: `3 d 4 h`, `5 h 12 min`, `12 min`.
pub fn uptime(seconds: u64) -> String {
    let (days, hours, minutes) = (seconds / 86_400, seconds % 86_400 / 3600, seconds % 3600 / 60);
    if days > 0 {
        trf("{days} d {hours} h", &[("days", &days), ("hours", &hours)])
    } else if hours > 0 {
        trf("{hours} h {minutes} min", &[("hours", &hours), ("minutes", &minutes)])
    } else {
        trf("{minutes} min", &[("minutes", &minutes)])
    }
}

/// How long ago a moment was, from `now`: `Now`, `12 s ago`, `3 min ago`.
pub fn ago(at: i64, now: i64) -> String {
    let seconds = (now - at).max(0) / 1000;
    if seconds < 2 {
        tr("Now").to_owned()
    } else if seconds < 120 {
        trf("{seconds} s ago", &[("seconds", &seconds)])
    } else {
        trf("{minutes} min ago", &[("minutes", &(seconds / 60))])
    }
}

/// The top of a chart's scale for values up to `most`: the next of 1, 2 and 5 times a power of 1024 (or, for
/// shares, of 10), never under `least`.
pub fn scale_top(most: f64, least: f64, binary: bool) -> f64 {
    let most = most.max(least);
    let base: f64 = if binary { 1024.0 } else { 10.0 };
    let mut power = 1.0;
    while power * base <= most {
        power *= base;
    }
    for step in [1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0] {
        if power * step >= most {
            return power * step;
        }
    }
    power * base
}

/// A chart's line and the area under it, in the drawing box: a point's x is its age (the newest at the right edge, ten
/// minutes back at the left), its y its value against `top`. A gap of more than `GAP_MS` breaks the line.
pub fn spark_paths(points: &[(i64, f64)], now: i64, top: f64) -> (String, String) {
    let mut line = String::new();
    let mut area = String::new();
    let mut run: Vec<(f64, f64)> = Vec::new();
    let mut last_at = None::<i64>;
    let finish = |run: &mut Vec<(f64, f64)>, line: &mut String, area: &mut String| {
        let (Some(first), Some(end)) = (run.first().copied(), run.last().copied()) else { return };
        line.push_str(&format!("M{:.1},{:.2}", first.0, first.1));
        area.push_str(&format!("M{:.1},{BOX_HEIGHT}L{:.1},{:.2}", first.0, first.0, first.1));
        for (x, y) in run.iter().skip(1) {
            line.push_str(&format!("L{x:.1},{y:.2}"));
            area.push_str(&format!("L{x:.1},{y:.2}"));
        }
        if run.len() == 1 {
            // (A lone point still shows: a stroke this short, with round ends, is a dot.)
            line.push_str("h0.01");
        }
        area.push_str(&format!("L{:.1},{BOX_HEIGHT}Z", end.0));
        run.clear();
    };
    for (at, value) in points {
        #[allow(clippy::cast_precision_loss)]
        let x = BOX_WIDTH - (now - at) as f64 / 1000.0;
        if x < 0.0 {
            continue;
        }
        if last_at.is_some_and(|last| at - last > GAP_MS) {
            finish(&mut run, &mut line, &mut area);
        }
        let share = if top > 0.0 { (value / top).clamp(0.0, 1.0) } else { 0.0 };
        run.push((x, 1.0 + (1.0 - share) * (BOX_HEIGHT - 2.0)));
        last_at = Some(*at);
    }
    finish(&mut run, &mut line, &mut area);
    (line, area)
}

/// A tooltip's text: the value, strong, then what it is of.
fn tip(value: &str, label: &str) -> String {
    format!("{value}{TIP_SEPARATOR}{label}")
}

#[allow(clippy::cast_precision_loss)]
fn float(value: u64) -> f64 {
    value as f64
}

// ---------------------------------------------------------------------------------------------------------------------
// The live connection.

/// Where the live connection stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Status {
    Connecting,
    Live,
    /// It dropped; it comes back by itself.
    Lost,
    /// The system does not give what the monitor reads.
    Unavailable(String),
    /// The server refused: the person may not watch the server (any more).
    Refused(String),
}

/// A live connection, and what it calls (kept alive as long as it is).
type Socket = (web_sys::WebSocket, Vec<Closure<dyn FnMut(JsValue)>>);

thread_local! {
    /// The live connection open now.
    static SOCKET: RefCell<Option<Socket>> = const { RefCell::new(None) };
}

fn live_url() -> Option<String> {
    let location = web_sys::window()?.location();
    let scheme = if location.protocol().ok()? == "https:" { "wss" } else { "ws" };
    Some(format!("{scheme}://{}{}", location.host().ok()?, crate::api::ws_path("/api/monitor/live")))
}

/// Closes the live connection, if one is open.
fn close() {
    if let Some((socket, listeners)) = SOCKET.with_borrow_mut(Option::take) {
        socket.set_onclose(None);
        socket.set_onmessage(None);
        let _ = socket.close();
        drop(listeners);
    }
}

/// The server's resources, shared by the whole app (in Sycamore's context).
#[derive(Clone, Copy)]
pub struct Monitor {
    /// Whether they show: the Server view is open, for someone who may watch the server.
    shown: ReadSignal<bool>,
    status: Signal<Status>,
    machine: Signal<Option<Machine>>,
    history: Signal<Vec<Point>>,
    latest: Signal<Option<Sample>>,
    /// Counts the connections, so that only the current one's end reconnects; and the attempts since one last spoke.
    connection: Signal<u32>,
    attempts: Signal<u32>,
}

impl Monitor {
    pub fn new(store: Store) -> Self {
        let shown = create_selector(move || {
            store.phase.get() == Phase::Ready && store.screen.get() == Screen::Server && store.may_monitor()
        });
        let monitor = Self {
            shown,
            status: create_signal(Status::Connecting),
            machine: create_signal(None),
            history: create_signal(Vec::new()),
            latest: create_signal(None),
            connection: create_signal(0),
            attempts: create_signal(0),
        };
        // Live only while it shows (shown again, it says it is connecting until the server speaks).
        create_effect(move || {
            if monitor.shown.get() {
                untrack(|| monitor.open());
            } else {
                close();
                if monitor.status.with_untracked(|s| *s == Status::Live) {
                    monitor.status.set(Status::Connecting);
                }
            }
        });
        // The page's own connection came back while the view shows: so most likely has the server, and the monitor's
        // connection comes back at once, rather than at its next try.
        let online = create_selector(move || store.online.get());
        create_effect(move || {
            if online.get()
                && untrack(|| monitor.shown.get() && monitor.status.with(|s| matches!(s, Status::Lost | Status::Connecting)))
            {
                untrack(|| monitor.open());
            }
        });
        monitor
    }

    /// Opens the live connection.
    fn open(self) {
        close();
        if self.status.with_untracked(|s| matches!(s, Status::Unavailable(_) | Status::Refused(_))) {
            self.status.set(Status::Connecting);
        }
        let connection = self.connection.get_untracked().wrapping_add(1);
        self.connection.set(connection);
        let Some(socket) = live_url().and_then(|url| web_sys::WebSocket::new(&url).ok()) else {
            self.lost(connection);
            return;
        };
        let on_message = Closure::<dyn FnMut(JsValue)>::new(move |e: JsValue| {
            let text = e.dyn_ref::<web_sys::MessageEvent>().and_then(|m| m.data().as_string());
            if let Some(frame) = text.and_then(|t| serde_json::from_str::<MonitorFrame>(&t).ok())
                && self.shown.is_alive()
            {
                self.take(frame);
            }
        });
        let on_close = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
            if self.connection.is_alive() {
                self.lost(connection);
            }
        });
        socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        socket.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        SOCKET.with_borrow_mut(|slot| *slot = Some((socket, vec![on_message, on_close])));
    }

    /// The connection dropped (or would not open): asks why, and opens it again after a while, longer each time (up to
    /// 15 seconds), while the view shows.
    fn lost(self, connection: u32) {
        if self.connection.get_untracked() != connection || !self.shown.get_untracked() {
            return;
        }
        let attempt = self.attempts.get_untracked().saturating_add(1);
        self.attempts.set(attempt);
        spawn_local(async move {
            // A refused live connection says nothing of why; the same question asked once does.
            match api::get::<MonitorFrame>("/api/monitor").await {
                Err(e) if e.status == 401 || e.status == 403 => {
                    if self.status.is_alive() {
                        self.status.set(Status::Refused(e.message));
                    }
                    return;
                }
                Ok(MonitorFrame::Unavailable { reason }) => {
                    if self.status.is_alive() {
                        self.status.set(Status::Unavailable(reason));
                    }
                    return;
                }
                _ => {}
            }
            if !self.status.is_alive() {
                return;
            }
            let had = self.latest.with_untracked(Option::is_some);
            self.status.set(if had { Status::Lost } else { Status::Connecting });
            TimeoutFuture::new(1_000_u32.saturating_mul(1 << attempt.min(4)).min(15_000)).await;
            if self.shown.is_alive() && self.shown.get_untracked() && self.connection.get_untracked() == connection {
                self.open();
            }
        });
    }

    /// Takes in what the server said.
    fn take(self, frame: MonitorFrame) {
        self.attempts.set(0);
        match frame {
            MonitorFrame::Start { machine, history, latest } => {
                self.machine.set(Some(machine));
                self.history.set(history);
                self.latest.set(latest.map(|s| *s));
                self.status.set(Status::Live);
            }
            MonitorFrame::Sample { sample } => {
                let sample = *sample;
                self.history.update(|history| {
                    history.push(Point::of(&sample));
                    let oldest = sample.at - HISTORY_MS;
                    history.retain(|p| p.at >= oldest);
                });
                self.latest.set(Some(sample));
                if self.status.with_untracked(|s| *s != Status::Live) {
                    self.status.set(Status::Live);
                }
            }
            MonitorFrame::Unavailable { reason } => self.status.set(Status::Unavailable(reason)),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Who may watch (the settings' switches).

/// Lets a party watch the server, or no longer (an admin; a head an admin let watch it, for the members and agents),
/// and keeps the page's list current (the grants, with who made each, come as the server tells everyone).
fn grant(store: Store, id: Id, on: bool) {
    spawn_local(async move {
        match api::put::<Vec<Id>>(&format!("/api/monitor/grants/{id}"), &MonitorGrant { may_monitor: on }).await {
            Ok(ids) => store.monitors.set(ids),
            Err(e) => store.fail(e),
        }
    });
}

/// A party's "May monitor the server" switch, saved at once.
fn monitor_switch(store: Store, id: Id) -> View {
    let on = create_selector(move || store.monitors.with(|ids| ids.contains(&id)));
    let label = create_selector(move || {
        store.user(id).map(|u| trf("{name} may monitor the server", &[("name", &u.display_name)])).unwrap_or_default()
    });
    crate::ui::switch(move || on.get(), move |may| grant(store, id, may), move || label.get_clone())
}

/// What may be done about a party's watching the server, for whoever may grant it (`Act::GrantMonitor`): an admin
/// switches it for anyone but the admins, who always may; a head an admin let watch it switches it for the members and
/// agents, but a grant someone else made only says so, and a head gets it from an admin.
pub(crate) fn monitor_control(store: Store, id: Id) -> View {
    let me = store.me_id();
    let shown = create_selector(move || {
        let admin = store.powers.with(|p| p.admin);
        if admin {
            return if store.admins.with(|a| a.contains(&id)) { 0 } else { 1 };
        }
        if store.role_of(id, None) == Some(polybius_protocol::Role::Head) {
            return 2;
        }
        let by = store.monitor_grants.with(|all| all.iter().find(|h| h.user_id == id).map(|h| h.granted_by));
        match by {
            Some(by) if by != Some(me) => 3,
            _ => 1,
        }
    });
    view! {
        (match shown.get() {
            0 => view! { span(class="text-xs text-faint") { (tr("Always, as an admin")) } },
            1 => monitor_switch(store, id),
            2 => view! { span(class="text-xs text-faint") { (tr("Given by an admin")) } },
            _ => view! { span(class="text-xs text-faint") { (tr("On, given by someone else")) } },
        })
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The stats of the Server view.

/// The machine, in words: `host · system · kernel`.
fn about(monitor: Monitor) -> ReadSignal<Option<String>> {
    create_selector(move || {
        monitor.machine.with(|m| {
            m.as_ref().map(|m| {
                [m.host.as_str(), m.system.as_str(), m.kernel.as_str()]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ")
            })
        })
    })
}

/// The line under the Server view's title: whether the stats are live, and the machine.
pub fn header_line(monitor: Monitor) -> View {
    let about = about(monitor);
    let status = create_selector(move || monitor.status.get_clone());
    let line = move || {
        let state = match status.get_clone() {
            Status::Live => Some(("dot live h-1.5 w-1.5", tr("Live"))),
            Status::Connecting => Some(("dot h-1.5 w-1.5 opacity-60", tr("Connecting…"))),
            Status::Lost => Some(("dot down h-1.5 w-1.5", tr("Reconnecting…"))),
            Status::Unavailable(_) | Status::Refused(_) => None,
        };
        let about = about.get_clone().filter(|a| !a.is_empty());
        let machine = match (&state, about) {
            (Some(_), Some(about)) => view! { span(class="min-w-0 truncate") { (format!("· {about}")) } },
            (None, Some(about)) => view! { span(class="min-w-0 truncate") { (about) } },
            (_, None) => view! {},
        };
        let state = match state {
            Some((class, words)) => {
                view! { span(class="flex shrink-0 items-center gap-1/2") { span(class=class) span { (words) } } }
            }
            None => view! {},
        };
        view! { (state) (machine) }
    };
    view! { p(class="flex min-w-0 items-center gap-1/2 text-xs text-muted") { (line) } }
}

/// The stats of the Server view: the row of key numbers, in view at the top, then the cards, which scroll in their own
/// area (with the tooltip of the mark the pointer is over); or why there are none.
pub fn stats(monitor: Monitor) -> View {
    let body = create_node_ref();
    // The pointer shows the tooltip of the mark it is over (a bar, a meter, a figure), and none between marks.
    let shown_tip = create_signal(None::<Tip>);
    let point = move |target: Option<web_sys::EventTarget>| {
        let found = target.and_then(|t| t.dyn_into::<web_sys::Element>().ok()).zip(body.try_get()).and_then(|(el, frame)| {
            let frame: web_sys::Element = frame.unchecked_into();
            tip_of(&el, &frame)
        });
        shown_tip.set(found);
    };
    let status = create_selector(move || monitor.status.get_clone());
    let ready = create_selector(move || monitor.latest.with(Option::is_some));
    let refused = create_selector(move || status.with(|s| matches!(s, Status::Unavailable(_) | Status::Refused(_))));
    let key_numbers = move || {
        if ready.get() && !refused.get() {
            untrack(|| summary(monitor))
        } else {
            view! {}
        }
    };
    let content = move || match status.get_clone() {
        Status::Unavailable(reason) | Status::Refused(reason) => view! {
            div(class="server-note") {
                span(class="channel-badge h-12 w-12") { (icon("server-minimalistic", "h-6 w-6")) }
                p { (reason) }
            }
        },
        _ if !ready.get() => view! { div(class="server-note") { p { (tr("Reading the server…")) } } },
        _ => untrack(|| cards(monitor)),
    };
    view! {
        (key_numbers)
        div(class="server-details") {
            div(
                r#ref=body,
                class="server-details-scroll glass-page",
                data-scroll-edges="fade",
                on:pointerover=move |e: web_sys::PointerEvent| point(e.target()),
                on:pointerleave=move |_| shown_tip.set(None),
                on:scroll=move |_| shown_tip.set(None),
            ) {
                (content)
                (match shown_tip.get_clone() {
                    Some(Tip { value, label, x, y }) => tip_view(value, label, format!("left:{x}px;top:{y}px")),
                    None => view! {},
                })
            }
        }
    }
}

/// The row of key numbers, built once the first sample is in; each follows the samples as they come.
fn summary(monitor: Monitor) -> View {
    let latest = monitor.latest;
    let gpus = create_selector(move || latest.with(|s| s.as_ref().map_or(0, |s| s.gpus.len())));
    let has_sensors = create_selector(move || latest.with(|s| s.as_ref().is_some_and(|s| !s.sensors.is_empty())));
    let gpu_pill = move |index: usize| {
        let name = if index == 0 { tr("Graphics card").to_owned() } else { trf("Graphics card {n}", &[("n", &(index + 1))]) };
        key_number(
            monitor,
            "cpu-bolt",
            name,
            move |s| s.gpus.get(index).and_then(|g| g.utilisation).map(f64::from),
            move |s| {
                let Some(gpu) = s.gpus.get(index) else { return String::new() };
                let share = gpu.utilisation.map(|u| percent(f64::from(u)));
                let memory = gpu.memory_used.zip(gpu.memory_total).map(|(used, total)| bytes_of(used, total));
                [share, memory].into_iter().flatten().collect::<Vec<_>>().join(" · ")
            },
        )
    };
    view! {
        div(class="server-summary", role="list", aria-label=tr("The server now"), data-size-var="--summary-height") {
            (key_number(monitor, "cpu", tr("Processors").to_owned(), |s| Some(f64::from(s.cpu.total)), |s| percent(f64::from(s.cpu.total))))
            (key_number(
                monitor,
                "layers-minimalistic",
                tr("Memory").to_owned(),
                |s| (s.memory.total > 0).then(|| float(s.memory.used) / float(s.memory.total) * 100.0),
                |s| bytes_of(s.memory.used, s.memory.total),
            ))
            (key_number(
                monitor,
                "ssd-round",
                tr("Fullest disk").to_owned(),
                |s| fullest(s).map(|(share, _)| share),
                |s| fullest(s).map(|(share, mount)| format!("{} · {mount}", percent(share))).unwrap_or_else(|| tr("None").to_owned()),
            ))
            (key_number(monitor, "wi-fi-router-minimalistic", tr("Network").to_owned(), |_| None, |s| {
                let (received, sent): (u64, u64) =
                    (s.interfaces.iter().map(|i| i.received).sum(), s.interfaces.iter().map(|i| i.sent).sum());
                format!("↓ {} · ↑ {}", rate(received), rate(sent))
            }))
            Keyed(list=move || (0..gpus.get()).collect::<Vec<_>>(), view=gpu_pill, key=|i| *i)
            (if has_sensors.get() {
                key_number(
                    monitor,
                    "temperature",
                    tr("Hottest sensor").to_owned(),
                    |s| s.sensors.iter().map(|s| f64::from(s.celsius)).reduce(f64::max),
                    |s| s.sensors.iter().map(|s| s.celsius).reduce(f32::max).map(|t| format!("{t:.0} °C")).unwrap_or_default(),
                )
            } else {
                view! {}
            })
            (key_number(monitor, "widget", "Polybius".to_owned(), |_| None, |s| {
                format!("{} · {}", percent(f64::from(s.polybius.tree_cpu)), bytes(s.polybius.tree_memory))
            }))
        }
    }
}

/// The fullest filesystem: how full it is (a share), and where it is mounted.
fn fullest(sample: &Sample) -> Option<(f64, String)> {
    sample
        .filesystems
        .iter()
        .filter(|fs| fs.total > 0)
        .map(|fs| {
            let used = fs.total.saturating_sub(fs.available).max(fs.used);
            (float(used) / float(fs.total) * 100.0, fs.mount.clone())
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
}

/// One of the key numbers: its icon in a ring that fills with its share (a share of 100; temperatures in degrees of
/// 100, so a hot sensor fills it), in the record colour from 90; what it is, and its figure (also its tooltip, whole,
/// should the pill cut it short).
fn key_number(
    monitor: Monitor,
    glyph: &'static str,
    name: String,
    share: impl Fn(&Sample) -> Option<f64> + 'static,
    figure: impl Fn(&Sample) -> String + 'static,
) -> View {
    let latest = monitor.latest;
    let share = create_selector(move || latest.with(|s| s.as_ref().and_then(&share)));
    let text = create_selector(move || latest.with(|s| s.as_ref().map(&figure).unwrap_or_default()));
    let gauge = move || match share.get() {
        Some(v) if v >= 90.0 => "summary-gauge full",
        Some(_) => "summary-gauge",
        None => "summary-gauge plain",
    };
    let style = move || share.get().map(|v| format!("--share:{:.1}", v.clamp(0.0, 100.0))).unwrap_or_default();
    let tip = {
        let name = name.clone();
        move || trf("{name}: {value}", &[("name", &name), ("value", &text.get_clone())])
    };
    view! {
        div(class="summary-pill glass", role="listitem", title=tip) {
            span(class=gauge, style=style, aria-hidden="true") { (icon(glyph, "h-[18px] w-[18px]")) }
            span(class="min-w-0 flex-1 leading-tight") {
                span(class="block truncate text-xs text-muted") { (name) }
                span(class="block truncate text-[13px] font-semibold tabular-nums text-text") { (text.get_clone()) }
            }
        }
    }
}

/// A tooltip shown over the cards: its value, its label, and where it points (the middle of its mark's top, in pixels
/// from the top left of what scrolls).
#[derive(Clone, Debug, PartialEq)]
struct Tip {
    value: String,
    label: String,
    x: f64,
    y: f64,
}

/// The tooltip of the mark `element` (or of the mark it is in), placed over it inside `frame` (which scrolls).
fn tip_of(element: &web_sys::Element, frame: &web_sys::Element) -> Option<Tip> {
    let mark = element.closest("[data-tip]").ok().flatten()?;
    let text = mark.get_attribute("data-tip")?;
    let (value, label) = text.split_once(TIP_SEPARATOR).unwrap_or((text.as_str(), ""));
    let (mark_box, frame_box) = (mark.get_bounding_client_rect(), frame.get_bounding_client_rect());
    let half = 80.0_f64.min(frame_box.width() / 2.0);
    let x = (mark_box.left() + mark_box.width() / 2.0 - frame_box.left()).clamp(half, frame_box.width() - half);
    let y = mark_box.top() - frame_box.top() + f64::from(frame.scroll_top());
    Some(Tip { value: value.to_owned(), label: label.to_owned(), x, y })
}

fn tip_view(value: String, label: String, style: String) -> View {
    let label = if label.is_empty() {
        view! {}
    } else {
        view! { span(class="text-muted") { (label) } }
    };
    view! {
        div(class="chart-tip", style=style, aria-hidden="true") {
            span(class="font-semibold text-text") { (value) }
            (label)
        }
    }
}

/// A card of the stats: its icon, its title, its main figure (right), and what it shows. A `wide` one takes two of the
/// grid's columns where it has three or more.
fn card(glyph: &'static str, name: View, figure: View, content: View, wide: bool) -> View {
    let class = if wide { "server-card glass pane wide" } else { "server-card glass pane" };
    view! {
        section(class=class) {
            header(class="monitor-card-head") {
                (icon(glyph, "h-4 w-4 shrink-0 text-muted"))
                h3(class="min-w-0 flex-1 truncate") { (name) }
                span(class="monitor-figure") { (figure) }
            }
            (content)
        }
    }
}

/// A line of a card: what it is (left), its figure (right).
fn row(name: View, figure: View) -> View {
    view! {
        div(class="monitor-row") {
            span(class="min-w-0 flex-1 truncate text-muted") { (name) }
            span(class="monitor-number") { (figure) }
        }
    }
}

/// A thin meter of how full something is: the accent, the record colour from 90 %; its tooltip says how full.
fn meter(used: u64, total: u64, label: String) -> View {
    let share = if total > 0 { float(used) / float(total) * 100.0 } else { 0.0 };
    let class = if share >= 90.0 { "meter-fill full" } else { "meter-fill" };
    let style = format!("width:{:.1}%", share.clamp(0.0, 100.0));
    let text = tip(&percent(share), &label);
    let aria = trf("{name}: {value}", &[("name", &label), ("value", &percent(share))]);
    view! {
        div(class="meter", role="img", aria-label=aria, data-tip=text) {
            span(class=class, style=style)
        }
    }
}

/// A series of a chart: its name (in the legend and the tooltip), whether it is the second (the lighter step), and its
/// value at a point.
#[derive(Clone)]
struct Series {
    name: &'static str,
    second: bool,
    value: Rc<dyn Fn(&Point) -> f64>,
}

impl Series {
    fn new(name: &'static str, second: bool, value: impl Fn(&Point) -> f64 + 'static) -> Self {
        Self { name, second, value: Rc::new(value) }
    }
}

/// How a chart's scale is set: fixed (shares, to 100), or from what it shows (rates, in steps of 1, 2 and 5 times a
/// power of 1024; shares over 100, in round steps), or the latest sample's total (the memory).
#[derive(Clone)]
enum Scale {
    Fixed(f64),
    Rates,
    Shares,
    Total(Rc<dyn Fn(&Sample) -> f64>),
}

/// A chart of the last ten minutes, newest at the right, across the card's whole width: thin lines over a faint area,
/// hairlines at its top and bottom, the top's value quietly in the chart's top corner (the bottom is zero), a
/// crosshair and a tooltip where the pointer is. Built once; it follows the history.
fn chart(monitor: Monitor, series: Vec<Series>, scale: Scale, format: fn(f64) -> String, label: &'static str) -> View {
    let series = Rc::new(series);
    let drawn = create_memo({
        let (series, scale) = (Rc::clone(&series), scale.clone());
        move || {
            monitor.history.with(|points| {
                let now = points.last().map_or(0, |p| p.at);
                let most = points.iter().flat_map(|p| series.iter().map(|s| (s.value)(p))).fold(0.0_f64, f64::max);
                let top = match &scale {
                    Scale::Fixed(top) => *top,
                    Scale::Rates => scale_top(most, 1024.0, true),
                    Scale::Shares => scale_top(most, 100.0, false).max(100.0),
                    Scale::Total(total) => monitor.latest.with(|s| s.as_ref().map_or(1.0, |s| total(s))).max(most).max(1.0),
                };
                let paths: Vec<(String, String)> = series
                    .iter()
                    .map(|s| {
                        let values: Vec<(i64, f64)> = points.iter().map(|p| (p.at, (s.value)(p))).collect();
                        spark_paths(&values, now, top)
                    })
                    .collect();
                (paths, top, now)
            })
        }
    });
    // Where the pointer is: the point nearest it (by its time), and the chart's width then.
    let hover = create_signal(None::<(i64, f64)>);
    let on_point = move |e: web_sys::PointerEvent| {
        let Some(element) = e.current_target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else { return };
        let rect = element.get_bounding_client_rect();
        if rect.width() <= 0.0 {
            return;
        }
        let share = ((f64::from(e.client_x()) - rect.left()) / rect.width()).clamp(0.0, 1.0);
        let now = drawn.with(|d| d.2);
        #[allow(clippy::cast_possible_truncation)]
        let wanted = now - ((1.0 - share) * BOX_WIDTH * 1000.0) as i64;
        let nearest = monitor.history.with(|points| points.iter().min_by_key(|p| (p.at - wanted).abs()).map(|p| p.at));
        hover.set(nearest.map(|at| (at, rect.width())));
    };
    let paths: Vec<View> = (0..series.len())
        .map(|i| {
            let class = if series[i].second { "spark-line second" } else { "spark-line" };
            let area = if series[i].second { "spark-area second" } else { "spark-area" };
            view! {
                path("class"=area, "d"=move || drawn.with(|d| d.0[i].1.clone()))
                path("class"=class, "d"=move || drawn.with(|d| d.0[i].0.clone()), "vector-effect"="non-scaling-stroke")
            }
        })
        .collect();
    let legend = if series.len() > 1 {
        let keys: Vec<View> = series
            .iter()
            .map(|s| {
                let class = if s.second { "split-key second" } else { "split-key" };
                let name = s.name;
                view! { span(class="inline-flex items-center gap-1/3") { span(class=class) span { (name) } } }
            })
            .collect();
        view! { div(class="monitor-legend", aria-hidden="true") { (keys) } }
    } else {
        view! {}
    };
    let crosshair = {
        let series = Rc::clone(&series);
        move || {
            let Some((at, width)) = hover.get() else { return view! {} };
            let (top, now) = drawn.with(|d| (d.1, d.2));
            let Some(point) = monitor.history.with(|points| points.iter().find(|p| p.at == at).cloned()) else {
                return view! {};
            };
            #[allow(clippy::cast_precision_loss)]
            let x = ((BOX_WIDTH - (now - at) as f64 / 1000.0) / BOX_WIDTH).clamp(0.0, 1.0);
            let dots: Vec<View> = series
                .iter()
                .map(|s| {
                    let y = 1.0 - ((s.value)(&point) / top).clamp(0.0, 1.0);
                    let class = if s.second { "spark-dot second" } else { "spark-dot" };
                    let style = format!("left:{:.2}%;top:{:.2}%", x * 100.0, y * 100.0);
                    view! { span(class=class, style=style) }
                })
                .collect();
            let value = series
                .iter()
                .map(|s| {
                    if series.len() > 1 {
                        format!("{} {}", s.name, format((s.value)(&point)))
                    } else {
                        format((s.value)(&point))
                    }
                })
                .collect::<Vec<_>>()
                .join(" · ");
            let first = series.first().map_or(0.0, |s| 1.0 - ((s.value)(&point) / top).clamp(0.0, 1.0));
            let half = 90.0_f64.min(width / 2.0);
            let left = (x * width).clamp(half, (width - half).max(half));
            let style = format!("left:{left:.1}px;top:{:.2}%", first * 100.0);
            let cross = format!("left:{:.2}%", x * 100.0);
            let tip = tip_view(value, ago(at, now), style);
            view! {
                span(class="spark-cross", style=cross)
                (dots)
                (tip)
            }
        }
    };
    let aria = {
        let series = Rc::clone(&series);
        move || {
            let latest = monitor.history.with(|points| points.last().cloned());
            let now = latest
                .map(|p| series.iter().map(|s| format!("{} {}", s.name, format((s.value)(&p)))).collect::<Vec<_>>().join(", "));
            trf("{chart}, the last ten minutes: {values}", &[("chart", &label), ("values", &now.unwrap_or_default())])
        }
    };
    view! {
        div(class="space-y-1/3") {
            (legend)
            div(
                class="spark",
                role="img",
                aria-label=aria,
                on:pointermove=on_point,
                on:pointerdown=on_point,
                on:pointerleave=move |_| hover.set(None),
            ) {
                // (The scale's top under the lines: the chart is what shows.)
                span(class="spark-scale", aria-hidden="true") { (move || format(drawn.with(|d| d.1))) }
                svg("class"="spark-svg", "viewBox"=format!("0 0 {BOX_WIDTH} {BOX_HEIGHT}"), "preserveAspectRatio"="none", "aria-hidden"="true") {
                    (paths)
                }
                div(class="chart-grid", style="top:0")
                div(class="chart-grid", style="top:100%")
                (crosshair)
            }
            div(class="spark-axis", aria-hidden="true") { span { (tr("10 min ago")) } span { (tr("Now")) } }
        }
    }
}

fn format_percent(value: f64) -> String {
    percent(value)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn format_bytes(value: f64) -> String {
    bytes(value.max(0.0) as u64)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn format_rate(value: f64) -> String {
    rate(value.max(0.0) as u64)
}

/// The cards, built once the first sample is in; each follows the samples as they come.
fn cards(monitor: Monitor) -> View {
    let latest = monitor.latest;
    let gpus = create_selector(move || latest.with(|s| s.as_ref().map_or(0, |s| s.gpus.len())));
    let has_sensors = create_selector(move || latest.with(|s| s.as_ref().is_some_and(|s| !s.sensors.is_empty())));
    view! {
        div(class="server-grid") {
            (processors_card(monitor))
            (memory_card(monitor))
            (disks_card(monitor))
            (network_card(monitor))
            Keyed(list=move || (0..gpus.get()).collect::<Vec<_>>(), view=move |i| gpu_card(monitor, i), key=|i| *i)
            (if has_sensors.get() { sensors_card(monitor) } else { view! {} })
            (processes_card(monitor))
            (polybius_card(monitor))
        }
    }
}

/// A figure of the latest sample, as text that follows it.
fn figure(monitor: Monitor, read: impl Fn(&Sample) -> String + 'static) -> View {
    view! { (move || monitor.latest.with(|s| s.as_ref().map(&read).unwrap_or_default())) }
}

fn processors_card(monitor: Monitor) -> View {
    let latest = monitor.latest;
    let about = create_selector(move || {
        monitor.machine.with(|m| {
            m.as_ref().map(|m| {
                let cores = plural(m.cores, "{n} core", "{n} cores");
                if m.processor.is_empty() { cores } else { format!("{} · {cores}", m.processor) }
            })
        })
    });
    let cores = move || {
        let shares = latest.with(|s| s.as_ref().map(|s| s.cpu.cores.clone()).unwrap_or_default());
        let bars: Vec<View> = shares
            .into_iter()
            .enumerate()
            .map(|(i, share)| {
                let share = f64::from(share);
                let style = format!("height:{:.1}%", share.clamp(0.0, 100.0));
                let core = trf("Core {n}", &[("n", &i)]);
                let text = tip(&percent(share), &core);
                let aria = trf("{name}: {value}", &[("name", &core), ("value", &percent(share))]);
                view! {
                    div(class="chart-slot", data-tip=text, aria-label=aria, role="img") {
                        span(class="chart-bar thin", style=style)
                    }
                }
            })
            .collect();
        view! { div(class="core-bars") { (bars) } }
    };
    let chart = chart(
        monitor,
        vec![Series::new(tr("Processors"), false, |p| f64::from(p.cpu))],
        Scale::Fixed(100.0),
        format_percent,
        tr("Processors"),
    );
    card(
        "cpu",
        view! { (tr("Processors")) },
        figure(monitor, |s| percent(f64::from(s.cpu.total))),
        view! {
            p(class="monitor-note") { (about.get_clone().unwrap_or_default()) }
            (chart)
            div(class="space-y-1/3") {
                p(class="text-xs text-muted") { (tr("Each core")) }
                (cores)
            }
            (row(view! { (tr("Load (1, 5, 15 min)")) }, figure(monitor, |s| {
                let load = |i: usize| decimal(f64::from(s.cpu.load[i]), 2);
                format!("{} · {} · {}", load(0), load(1), load(2))
            })))
            (row(view! { (tr("Up for")) }, figure(monitor, |s| uptime(s.uptime))))
        },
        true,
    )
}

fn memory_card(monitor: Monitor) -> View {
    let latest = monitor.latest;
    let split = move || {
        let Some(memory) = latest.with(|s| s.as_ref().map(|s| s.memory.clone())) else { return view! {} };
        let total = memory.total.max(1);
        let used = memory.used.min(total);
        let cached = memory.cached.min(total - used);
        let free = total - used - cached;
        let part = move |value: u64, class: &'static str, name: &'static str| {
            if value == 0 {
                return view! {};
            }
            let style = format!("flex-grow:{value}");
            let share = percent(float(value) / float(total) * 100.0);
            let text = tip(&bytes(value), &trf("{part}, {share}", &[("part", &name), ("share", &share)]));
            view! { span(class=class, style=style, data-tip=text) }
        };
        let aria = trf(
            "Used {used}, cached {cached}, free {free}",
            &[("used", &bytes(used)), ("cached", &bytes(cached)), ("free", &bytes(free))],
        );
        view! {
            div(class="split-bar", role="img", aria-label=aria) {
                (part(used, "split-part", tr("Used")))
                (part(cached, "split-part second", tr("Cached")))
                (part(free, "split-part empty", tr("Free")))
            }
            div(class="monitor-legend", aria-hidden="true") {
                span(class="inline-flex items-center gap-1/3") { span(class="split-key") span { (tr("Used")) } span(class="monitor-number") { (bytes(used)) } }
                span(class="inline-flex items-center gap-1/3") { span(class="split-key second") span { (tr("Cached")) } span(class="monitor-number") { (bytes(cached)) } }
                span(class="inline-flex items-center gap-1/3") { span(class="split-key empty") span { (tr("Free")) } span(class="monitor-number") { (bytes(free)) } }
            }
        }
    };
    let swap = move || {
        let Some(memory) = latest.with(|s| s.as_ref().map(|s| s.memory.clone())) else { return view! {} };
        if memory.swap_total == 0 {
            return row(view! { (tr("Swap")) }, view! { (tr("None")) });
        }
        let line = row(view! { (tr("Swap")) }, view! { (bytes_of(memory.swap_used, memory.swap_total)) });
        let bar = meter(memory.swap_used, memory.swap_total, tr("Swap used").to_owned());
        view! { div(class="space-y-1/3") { (line) (bar) } }
    };
    let chart = chart(
        monitor,
        vec![Series::new(tr("Used"), false, |p| float(p.memory))],
        Scale::Total(Rc::new(|s: &Sample| float(s.memory.total))),
        format_bytes,
        tr("Memory used"),
    );
    card(
        "layers-minimalistic",
        view! { (tr("Memory")) },
        figure(monitor, |s| bytes_of(s.memory.used, s.memory.total)),
        view! {
            div(class="space-y-1/3") { (split) }
            (chart)
            (row(view! { (tr("Available")) }, figure(monitor, |s| bytes(s.memory.available))))
            (swap)
        },
        false,
    )
}

fn disks_card(monitor: Monitor) -> View {
    let latest = monitor.latest;
    let filesystems = move || {
        let list = latest.with(|s| s.as_ref().map(|s| s.filesystems.clone()).unwrap_or_default());
        if list.is_empty() {
            return view! { p(class="monitor-note") { (tr("No filesystem on a disk.")) } };
        }
        let rows: Vec<View> = list
            .into_iter()
            .map(|fs| {
                let label =
                    trf("{mount} used ({device}, {kind})", &[("mount", &fs.mount), ("device", &fs.device), ("kind", &fs.kind)]);
                let used = fs.total.saturating_sub(fs.available).max(fs.used);
                let figure = bytes_of(fs.used, fs.total);
                let mount = fs.mount.clone();
                let line = row(view! { span(class="font-mono text-xs text-text") { (mount) } }, view! { (figure) });
                let bar = meter(used, fs.total, label);
                view! { div(class="space-y-1/3") { (line) (bar) } }
            })
            .collect();
        view! { div(class="space-y-1") { (rows) } }
    };
    let chart = chart(
        monitor,
        vec![Series::new(tr("Read"), false, |p| float(p.read)), Series::new(tr("Written"), true, |p| float(p.written))],
        Scale::Rates,
        format_rate,
        tr("Disks"),
    );
    card(
        "ssd-round",
        view! { (tr("Disks")) },
        figure(monitor, |s| {
            let (read, written): (u64, u64) = (s.disks.iter().map(|d| d.read).sum(), s.disks.iter().map(|d| d.written).sum());
            format!("{} · {}", rate(read), rate(written))
        }),
        view! {
            (filesystems)
            (chart)
        },
        false,
    )
}

fn network_card(monitor: Monitor) -> View {
    let latest = monitor.latest;
    let interfaces = move || {
        let list = latest.with(|s| s.as_ref().map(|s| s.interfaces.clone()).unwrap_or_default());
        if list.is_empty() {
            return view! { p(class="monitor-note") { (tr("No network interface in use.")) } };
        }
        let rows: Vec<View> = list
            .into_iter()
            .map(|i| {
                let name = i.name.clone();
                let figures = trf("{in} in · {out} out", &[("in", &rate(i.received)), ("out", &rate(i.sent))]);
                row(view! { span(class="font-mono text-xs text-text") { (name) } }, view! { (figures) })
            })
            .collect();
        view! { div { (rows) } }
    };
    let chart = chart(
        monitor,
        vec![Series::new(tr("Received"), false, |p| float(p.received)), Series::new(tr("Sent"), true, |p| float(p.sent))],
        Scale::Rates,
        format_rate,
        tr("Network"),
    );
    card(
        "wi-fi-router-minimalistic",
        view! { (tr("Network")) },
        figure(monitor, |s| {
            let (received, sent): (u64, u64) =
                (s.interfaces.iter().map(|i| i.received).sum(), s.interfaces.iter().map(|i| i.sent).sum());
            format!("{} · {}", rate(received), rate(sent))
        }),
        view! {
            (chart)
            (interfaces)
        },
        false,
    )
}

fn gpu_card(monitor: Monitor, index: usize) -> View {
    let latest = monitor.latest;
    let gpu = create_selector(move || latest.with(|s| s.as_ref().and_then(|s| s.gpus.get(index).cloned())));
    let name = move || gpu.with(|g| g.as_ref().map(|g| g.name.clone()).unwrap_or_default());
    let figure =
        move || gpu.with(|g| g.as_ref().and_then(|g| g.utilisation).map(|u| percent(f64::from(u))).unwrap_or_default());
    let details = move || {
        let Some(gpu) = gpu.get_clone() else { return view! {} };
        let memory = match (gpu.memory_used, gpu.memory_total) {
            (Some(used), Some(total)) => {
                let line = row(view! { (tr("Memory")) }, view! { (bytes_of(used, total)) });
                let bar = meter(used, total, tr("Memory used").to_owned());
                view! { div(class="space-y-1/3") { (line) (bar) } }
            }
            (Some(used), None) => row(view! { (tr("Memory")) }, view! { (bytes(used)) }),
            _ => view! {},
        };
        let temperature =
            gpu.temperature.map_or_else(|| view! {}, |t| row(view! { (tr("Temperature")) }, view! { (format!("{t:.0} °C")) }));
        let power = match (gpu.power, gpu.power_limit) {
            (Some(power), Some(limit)) => row(
                view! { (tr("Power")) },
                view! { (trf("{power} W of {limit} W", &[("power", &format!("{power:.0}")), ("limit", &format!("{limit:.0}"))])) },
            ),
            (Some(power), None) => row(view! { (tr("Power")) }, view! { (format!("{power:.0} W")) }),
            _ => view! {},
        };
        let processes = if gpu.processes.is_empty() {
            view! { p(class="monitor-note") { (tr("No process on it.")) } }
        } else {
            let rows: Vec<View> = gpu
                .processes
                .into_iter()
                .map(|p| {
                    let memory = p.memory.map(bytes).unwrap_or_default();
                    view! {
                        tr {
                            td(class="truncate font-mono text-text") { (p.name) }
                            td(class="truncate text-faint") { (p.user) }
                            td(class="monitor-number") { (memory) }
                        }
                    }
                })
                .collect();
            view! {
                table(class="monitor-table") {
                    thead { tr { th { (tr("Process")) } th { (tr("User")) } th(class="text-right") { (tr("Memory")) } } }
                    tbody { (rows) }
                }
            }
        };
        view! { (memory) (temperature) (power) (processes) }
    };
    let chart = chart(
        monitor,
        vec![Series::new(tr("Use"), false, move |p| p.gpus.get(index).map_or(0.0, |g| f64::from(g.utilisation)))],
        Scale::Fixed(100.0),
        format_percent,
        tr("Graphics card"),
    );
    card(
        "cpu-bolt",
        view! { (name) },
        view! { (figure) },
        view! {
            (chart)
            (details)
        },
        false,
    )
}

fn sensors_card(monitor: Monitor) -> View {
    let latest = monitor.latest;
    let rows = move || {
        let list = latest.with(|s| s.as_ref().map(|s| s.sensors.clone()).unwrap_or_default());
        list.into_iter().map(|s| row(view! { (s.name) }, view! { (format!("{:.0} °C", s.celsius)) })).collect::<Vec<View>>()
    };
    card(
        "temperature",
        view! { (tr("Temperatures")) },
        figure(monitor, |s| {
            s.sensors.iter().map(|s| s.celsius).reduce(f32::max).map(|t| format!("{t:.0} °C")).unwrap_or_default()
        }),
        view! { div { (rows) } },
        false,
    )
}

fn processes_card(monitor: Monitor) -> View {
    let latest = monitor.latest;
    let table = move |by_cpu: bool| {
        let list = latest
            .with(|s| s.as_ref().map(|s| if by_cpu { s.by_cpu.clone() } else { s.by_memory.clone() }).unwrap_or_default());
        if list.is_empty() {
            return view! { p(class="monitor-note") { (tr("Nothing is busy.")) } };
        }
        let rows: Vec<View> = list
            .into_iter()
            .map(|p| {
                let figure = if by_cpu { percent(f64::from(p.cpu)) } else { bytes(p.memory) };
                let pid = trf("Process {pid}", &[("pid", &p.pid)]);
                view! {
                    tr(title=pid) {
                        td(class="truncate font-mono text-text") { (p.name) }
                        td(class="truncate text-faint") { (p.user) }
                        td(class="monitor-number") { (figure) }
                    }
                }
            })
            .collect();
        let head = if by_cpu { tr("Processor") } else { tr("Memory") };
        view! {
            table(class="monitor-table") {
                thead { tr { th { (tr("Process")) } th { (tr("User")) } th(class="text-right") { (head) } } }
                tbody { (rows) }
            }
        }
    };
    card(
        "list",
        view! { (tr("Processes")) },
        view! {},
        view! {
            div(class="space-y-1/3") {
                p(class="text-xs text-muted") { (tr("By processor (100 % is one core)")) }
                (move || table(true))
            }
            div(class="space-y-1/3") {
                p(class="text-xs text-muted") { (tr("By memory")) }
                (move || table(false))
            }
        },
        true,
    )
}

fn polybius_card(monitor: Monitor) -> View {
    let latest = monitor.latest;
    let agent = move || {
        let Some(agent) = latest.with(|s| s.as_ref().and_then(|s| s.polybius.agent.clone())) else { return view! {} };
        let work = match (agent.work, agent.waiting) {
            (0, _) => tr("None").to_owned(),
            (n, 0) => trf("{n} under way", &[("n", &n)]),
            (n, waiting) => trf("{n} under way, {waiting} waiting", &[("n", &n), ("waiting", &waiting)]),
        };
        let sessions = match (agent.sessions, agent.sessions_at_work) {
            (0, _) => tr("None").to_owned(),
            (n, 0) => n.to_string(),
            (n, busy) => trf("{n}, {busy} in a turn", &[("n", &n), ("busy", &busy)]),
        };
        let slot = match agent.building {
            Some(true) => tr("A build holds it"),
            Some(false) => tr("Free"),
            None => tr("Unknown"),
        };
        let subagents = agent.subagents.to_string();
        let rows = vec![
            row(view! { (tr("The agent's work")) }, view! { (work) }),
            row(view! { (tr("Sessions")) }, view! { (sessions) }),
            row(view! { (tr("Subagents")) }, view! { (subagents) }),
            row(view! { (tr("Build slot")) }, view! { (slot) }),
        ];
        View::from(rows)
    };
    let chart = chart(
        monitor,
        vec![Series::new("Polybius", false, |p| f64::from(p.polybius))],
        Scale::Shares,
        format_percent,
        tr("Polybius and what it runs"),
    );
    card(
        "widget",
        view! { "Polybius" },
        figure(monitor, |s| percent(f64::from(s.polybius.tree_cpu))),
        view! {
            p(class="monitor-note") { (tr("With what it runs: the agent's sessions, their builds and commands.")) }
            (chart)
            (row(view! { (tr("Itself")) }, figure(monitor, |s| format!("{} · {}", percent(f64::from(s.polybius.cpu)), bytes(s.polybius.memory)))))
            (row(view! { (tr("With what it runs")) }, figure(monitor, |s| {
                let children = plural(s.polybius.children, "{n} process", "{n} processes");
                format!("{} · {} · {children}", percent(f64::from(s.polybius.tree_cpu)), bytes(s.polybius.tree_memory))
            })))
            (row(view! { (tr("Database")) }, figure(monitor, |s| bytes(s.polybius.database))))
            (row(view! { (tr("Data folder")) }, figure(monitor, |s| s.polybius.data.map_or_else(|| tr("Measuring…").to_owned(), bytes))))
            (agent)
        },
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_rates_and_shares_in_words() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(1536), "1.5 KiB");
        assert_eq!(bytes(7_730_941_133), "7.2 GiB");
        assert_eq!(bytes(512 * 1024 * 1024), "512 MiB");
        assert_eq!(bytes(16_000_000 * 1024), "15.3 GiB");
        assert_eq!(rate(1_258_291), "1.2 MiB/s");
        assert_eq!(bytes_of(7_730_941_133, 16_000_000 * 1024), "7.2 of 15.3 GiB");
        assert_eq!(bytes_of(512 * 1024 * 1024, 16_000_000 * 1024), "512 MiB of 15.3 GiB");
        assert_eq!(bytes_of(0, 0), "0 of 0 B");
        assert_eq!(percent(37.4), "37 %");
        assert_eq!(percent(0.3), "<1 %");
        assert_eq!(percent(0.0), "0 %");
        assert_eq!(uptime(3 * 86_400 + 4 * 3600 + 59), "3 d 4 h");
        assert_eq!(uptime(5 * 3600 + 12 * 60), "5 h 12 min");
        assert_eq!(uptime(12 * 60 + 5), "12 min");
        assert_eq!(ago(10_000, 10_500), "Now");
        assert_eq!(ago(10_000, 22_000), "12 s ago");
        assert_eq!(ago(0, 180_000), "3 min ago");
    }

    #[test]
    fn scales_end_on_round_figures() {
        assert!((scale_top(0.0, 1024.0, true) - 1024.0).abs() < f64::EPSILON);
        assert!((scale_top(1500.0, 1024.0, true) - 2048.0).abs() < f64::EPSILON);
        assert!((scale_top(3.0 * 1_048_576.0, 1024.0, true) - 5.0 * 1_048_576.0).abs() < f64::EPSILON);
        assert!((scale_top(37.0, 100.0, false) - 100.0).abs() < f64::EPSILON);
        assert!((scale_top(150.0, 100.0, false) - 200.0).abs() < f64::EPSILON);
        assert!((scale_top(380.0, 100.0, false) - 500.0).abs() < f64::EPSILON);
    }

    #[test]
    fn charts_draw_by_time_and_break_at_gaps() {
        let now = 600_000;
        let (line, area) = spark_paths(&[(now - 4000, 0.0), (now - 2000, 50.0), (now, 100.0)], now, 100.0);
        assert_eq!(line, "M596.0,39.00L598.0,20.00L600.0,1.00");
        assert_eq!(area, "M596.0,40L596.0,39.00L598.0,20.00L600.0,1.00L600.0,40Z");
        // A minute without samples breaks the line; a lone point still shows; what is older than the box is left out.
        let (line, _) = spark_paths(&[(-10_000, 1.0), (now - 120_000, 0.0), (now - 60_000, 0.0), (now, 0.0)], now, 1.0);
        assert_eq!(line, "M480.0,39.00h0.01M540.0,39.00h0.01M600.0,39.00h0.01");
        assert_eq!(spark_paths(&[], now, 1.0), (String::new(), String::new()));
        // Above the top, a value stays at the top.
        assert_eq!(spark_paths(&[(now, 300.0)], now, 100.0).0, "M600.0,1.00h0.01");
    }
}
