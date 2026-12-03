//! Reading the server, in an agent's row of the Agents card (an admin only): whether it may read the whole server with
//! its tools (list folders, read text files, run programs that only read), whether it reads the admins' terminals
//! without asking, whether anyone may ask it to (else an admin only), and its latest reads, newest first. Each change is
//! saved at once and applies from its next call.

use polybius_protocol::{AgentServerRead, Id, ServerCall};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    store::Store,
    ui::icon,
};

/// How many of the latest reads show before "Show all".
const SHOWN: usize = 8;

/// The agent's rights to read the server and its latest reads, as the server says, shared by its rows.
#[derive(Clone, Copy)]
pub struct ServerRead {
    store: Store,
    agent: Id,
    state: Signal<Option<AgentServerRead>>,
}

impl ServerRead {
    /// The agent `agent`'s, asked of the server now.
    pub fn follow(store: Store, agent: Id) -> Self {
        let read = ServerRead { store, agent, state: create_signal(None) };
        read.load();
        read
    }

    fn path(self) -> String {
        format!("/api/agents/{}/server", self.agent)
    }

    /// Asks the server again (its latest reads change as it works).
    fn load(self) {
        spawn_local(async move {
            match api::get::<AgentServerRead>(&self.path()).await {
                Ok(got) if self.state.is_alive() => self.state.set(Some(got)),
                Ok(_) => {}
                Err(e) => self.store.fail(e),
            }
        });
    }

    /// Changes a right: shown at once, saved; the server's answer (or, if it refuses, what it keeps) follows.
    fn change(self, change: impl Fn(&mut AgentServerRead)) {
        let Some(before) = self.state.get_clone_untracked() else { return };
        let mut wanted = before.clone();
        change(&mut wanted);
        if wanted == before {
            return;
        }
        self.state.set(Some(wanted.clone()));
        spawn_local(async move {
            let form = AgentServerRead { calls: Vec::new(), ..wanted };
            match api::put::<AgentServerRead>(&self.path(), &form).await {
                Ok(saved) if self.state.is_alive() => self.state.set(Some(saved)),
                Ok(_) => {}
                Err(e) => {
                    self.store.fail(e);
                    if self.state.is_alive() {
                        self.state.set(Some(before));
                    }
                }
            }
        });
    }

    /// A switch over one of the rights (`get`, `set`), named for the agent by `label`.
    fn switch(self, get: fn(&AgentServerRead) -> bool, set: fn(&mut AgentServerRead, bool), label: fn(&str) -> String) -> View {
        let store = self.store;
        let agent = self.agent;
        let named = create_selector(move || store.user(agent).map(|u| label(&u.display_name)).unwrap_or_default());
        let state = self.state;
        crate::ui::switch(
            move || state.with(|s| s.as_ref().is_some_and(get)),
            move |on| self.change(|s| set(s, on)),
            move || named.get_clone(),
        )
    }

    /// The "Read the server" switch.
    pub fn read_switch(self) -> View {
        self.switch(|s| s.on, |s, on| s.on = on, |name| trf("{name} may read the server", &[("name", &name)]))
    }

    /// The "Read terminals" switch.
    pub fn terminals_switch(self) -> View {
        self.switch(
            |s| s.terminals,
            |s, on| s.terminals = on,
            |name| trf("{name} reads terminals without asking", &[("name", &name)]),
        )
    }

    /// The "Anyone may ask it" switch.
    pub fn anyone_switch(self) -> View {
        self.switch(
            |s| s.anyone,
            |s, on| s.anyone = on,
            |name| trf("Anyone may ask {name} to read the server", &[("name", &name)]),
        )
    }

    /// Whether one of the rights it qualifies is on (the "Anyone may ask it" row shows only then).
    pub fn anyone_matters(self) -> bool {
        self.state.with(|s| s.as_ref().is_some_and(|s| s.on || s.terminals))
    }

    /// Its latest reads, newest first: what each read, for whom, when and how it went; `SHOWN` of them, then all.
    pub fn calls(self) -> View {
        let all = create_signal(false);
        let store = self.store;
        let state = self.state;
        let rows = move || {
            let Some(read) = state.get_clone() else { return view! { p(class="hint mt-0") { (tr("Loading…")) } } };
            if read.calls.is_empty() {
                return view! { p(class="hint mt-0") { (tr("None yet.")) } };
            }
            let total = read.calls.len();
            let shown = if all.get() { total } else { total.min(SHOWN) };
            let rows = read.calls.into_iter().take(shown).map(|call| row(store, call)).collect::<Vec<_>>();
            let more = if shown < total {
                view! {
                    button(r#type="button", class="btn btn-small btn-glass mt-1/2", on:click=move |_| all.set(true)) {
                        (trf("Show all {total}", &[("total", &total)]))
                    }
                }
            } else {
                view! {}
            };
            view! {
                ul(class="divide-y divide-border text-sm") { (rows) }
                (more)
            }
        };
        view! {
            div(class="space-y-1") {
                div(class="flex items-center justify-between gap-1") {
                    p(class="text-xs text-faint") {
                        (tr("Its latest reads of the server and of terminals, newest first. Secret-looking values are hidden."))
                    }
                    button(r#type="button", class="btn btn-icon btn-small btn-glass shrink-0", aria-label=tr("Refresh its latest reads"), title=tr("Refresh"), on:click=move |_| self.load()) {
                        (icon("refresh", "h-4 w-4"))
                    }
                }
                (rows)
            }
        }
    }
}

/// One read, as the list shows it.
fn row(store: Store, call: ServerCall) -> View {
    let asker = store.user(call.asked_by).map_or_else(|| tr("someone who left").to_owned(), |u| u.display_name);
    let when = format!("{} {}", crate::time::day(call.at), crate::time::clock(call.at));
    let what = shown_call(&call);
    let tip = what.clone();
    let said = format!("{when} · {} · {}", trf("for {name}", &[("name", &asker)]), outcome_said(&call.outcome));
    let refused = call.outcome.starts_with("refused") || call.outcome.starts_with("denied");
    let said_class = if refused { "block text-xs text-record" } else { "block text-xs text-faint" };
    view! {
        li(class="py-1/2") {
            span(class="block truncate font-mono text-[13px]", title=tip) { (what) }
            span(class=said_class) { (said) }
        }
    }
}

/// How a read went, as the server keeps it ("exit 0", "timed out, cut", "refused: …", "denied by Ada"), in the language
/// shown: its known words translated, what follows them (a reason, a name) as it came.
fn outcome_said(outcome: &str) -> String {
    let (outcome, cut) = match outcome.strip_suffix(", cut") {
        Some(whole) => (whole, true),
        None => (outcome, false),
    };
    let said = if let Some(code) = outcome.strip_prefix("exit ") {
        trf("exit {code}", &[("code", &code)])
    } else if let Some(why) = outcome.strip_prefix("refused: ") {
        trf("refused: {why}", &[("why", &why)])
    } else if let Some(by) = outcome.strip_prefix("denied by ") {
        trf("denied by {name}", &[("name", &by)])
    } else if let Some(by) = outcome.strip_prefix("approved by ") {
        trf("approved by {name}", &[("name", &by)])
    } else {
        match outcome {
            "ok" => tr("ok").to_owned(),
            "timed out" => tr("timed out").to_owned(),
            "stopped" => tr("stopped").to_owned(),
            "unanswered" => tr("unanswered").to_owned(),
            "read without asking" => tr("read without asking").to_owned(),
            other => other.to_owned(),
        }
    };
    if cut { trf("{outcome}, cut", &[("outcome", &said)]) } else { said }
}

/// What a read did, in a line: the tool's own words for the server's (`ls -la /srv`, `read /var/log/x`), the terminal
/// and its lines for a terminal's.
fn shown_call(call: &ServerCall) -> String {
    match call.tool.as_str() {
        "server_run" => call.arguments.clone(),
        "server_read" => format!("read {}", call.arguments),
        "server_list" => format!("list {}", call.arguments),
        "terminal" => format!("terminal: {}", call.arguments),
        other => format!("{other} {}", call.arguments),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_read_is_said_in_a_line() {
        let call = |tool: &str, arguments: &str| ServerCall {
            tool: tool.into(),
            arguments: arguments.into(),
            outcome: "ok".into(),
            at: 0,
            asked_by: polybius_protocol::testing::u(1),
            bytes: 0,
        };
        assert_eq!(shown_call(&call("server_run", "journalctl -n 50")), "journalctl -n 50");
        assert_eq!(shown_call(&call("server_read", "/var/log/syslog offset=10")), "read /var/log/syslog offset=10");
        assert_eq!(shown_call(&call("server_list", "/srv")), "list /srv");
        assert_eq!(
            shown_call(&call("terminal", "Terminal 1, last 200 lines: why")),
            "terminal: Terminal 1, last 200 lines: why"
        );
    }
}
