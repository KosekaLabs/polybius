//! The tickets: what people asked to be done, in ranked lists, one per channel (its Tickets, in the stage's toggle) and one
//! for the workspace (what is tied to no channel). The workspace's view (the sidebar's Tickets) shows every list the
//! person sees: the workspace's, then each channel's with tickets. The agents keep them with their tools as they work:
//! every request becomes a ticket, and they do them in order, the first first.
//!
//! Here a person adds a ticket (it goes last), opens one to read it whole, edits or drops one they asked for, closes one
//! as done, and, a head (or a channel's lead, in its list), sets the order: dragging a ticket by its rank
//! (`public/ui/reorder.js`, the list named `tickets:<channel's identifier, or workspace>`), or moving it first. The open
//! tickets of every list they see are kept in the store and read again as any list changes (`Event::TicketsChanged`); a
//! list's latest closed ones are read when asked for.
//!
//! Each ticket shows its identifier, discreetly, at the end of its row: a click copies its link (`/?t=<id>`). Followed, a
//! link opens the workspace's view on the ticket (`go_to`): its list's card shows, unfolding what was done if the ticket
//! was closed since, and the ticket comes into view, lit up a moment.

use std::cell::Cell;

use polybius_protocol::{
    Event, Id, NewTicket, Ticket, TicketChange, TicketOrder, TicketOutcome, TicketState,
    access::Act,
};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    store::{Screen, Store},
    ui::icon,
};

/// Reads again the open tickets of every list the person sees (`read_open`), in the background.
pub fn load(store: Store) {
    spawn_local(async move {
        let _ = read_open(store).await;
    });
}

/// Reads again the open tickets of every list the person sees, and answers once the store holds this reading or a later
/// one. Several asked close together: an answer is taken unless one asked after it is in the store already, so an older
/// one arriving last never brings back a ticket that left.
pub async fn read_open(store: Store) -> api::ApiResult<()> {
    thread_local! {
        static ASKED: Cell<u64> = const { Cell::new(0) };
        // (The reading the store holds.)
        static TAKEN: Cell<u64> = const { Cell::new(0) };
    }
    let asked = ASKED.with(|n| {
        n.set(n.get() + 1);
        n.get()
    });
    let tickets = api::get::<Vec<Ticket>>("/api/tickets").await?;
    if TAKEN.with(Cell::get) < asked {
        TAKEN.with(|n| n.set(asked));
        store.tickets.set(tickets);
        store.tickets_changed.update(|n| *n += 1);
    }
    Ok(())
}

/// A list changed, wherever it is: the open tickets are read again (and a list's closed ones, where they show).
pub fn heard(store: Store, event: &Event) {
    if matches!(event, Event::TicketsChanged { .. }) {
        load(store);
    }
}

/// The ticket a link led to (`go_to`), until the Tickets show it, and whether what it shows among has been read: the open
/// lists, for a ticket among them; else its list's latest closed ones (with it pinned among them, `Store::ticket_pin`).
/// Until then, it is not looked for (`ui::light_up`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub ticket: Ticket,
    pub read: bool,
}

/// Follows a link to the ticket `id` (`/?t=<id>`): the workspace's view opens on it, open or closed, once the open lists
/// are read (a link opening the app comes before them). One that is gone, or in a list the person does not see, is said
/// so, as is one in a channel they are not in, whose card the view does not show. Only the latest link followed is:
/// one followed before it is let go, its ticket no longer looked for nor kept among the closed ones.
pub fn go_to(store: Store, id: String) {
    thread_local! {
        static FOLLOWED: Cell<u64> = const { Cell::new(0) };
    }
    let this = FOLLOWED.with(|n| {
        n.set(n.get() + 1);
        n.get()
    });
    let latest = move || FOLLOWED.with(Cell::get) == this;
    store.ticket_target.set(None);
    store.ticket_pin.set(None);
    spawn_local(async move {
        let found = api::get::<Ticket>(&format!("/api/tickets/{id}")).await;
        if !latest() {
            return;
        }
        let ticket = match found {
            Ok(ticket) => ticket,
            Err(e) if e.status == 404 => {
                store.notice.set(Some(tr("That ticket is gone, or in a list you cannot see.").into()));
                return;
            }
            Err(e) => return store.fail(e),
        };
        if ticket.channel_id.is_some_and(|channel| store.channel(channel).is_none()) {
            store.notice.set(Some(tr("That ticket is in a channel you are not in: it cannot be shown here.").into()));
            return;
        }
        let read = read_open(store).await;
        if !latest() {
            return;
        }
        if let Err(e) = read {
            return store.fail(e);
        }
        // Among the open lists as read now, or else with its list's closed tickets (`closed_section`): closed since the
        // link was followed, or open again, it is shown where it is now.
        let open = store.tickets.with_untracked(|all| all.iter().any(|t| t.id == ticket.id));
        if !open {
            store.ticket_pin.set(Some(ticket.clone()));
        }
        store.ticket_target.set(Some(Target { ticket, read: open }));
        show(store);
    });
}

/// Opens the workspace's view of every list, read again.
pub fn open(store: Store) {
    load(store);
    show(store);
}

/// Shows the workspace's view of every list (cross-faded, unless the sidebar slides away over it on a phone).
fn show(store: Store) {
    if store.screen.get_untracked() == Screen::Tickets {
        store.sidebar_open.set(false);
    } else if store.sidebar_open.get_untracked() {
        store.screen.set(Screen::Tickets);
        store.sidebar_open.set(false);
    } else {
        crate::ui::cross_fade(move || store.screen.set(Screen::Tickets));
    }
}

/// The key of a list (as the server's `GET /api/tickets?channel=` takes it): its channel's identifier, `workspace` for
/// the workspace's.
fn key(channel: Option<Id>) -> String {
    channel.map_or_else(|| WORKSPACE_LIST.to_owned(), |id| id.to_string())
}

/// The key of the workspace's list (`key`).
const WORKSPACE_LIST: &str = "workspace";

/// The list a key names (`key`): a channel's, or the workspace's (none); none at all for what names no list.
fn list_of_key(key: &str) -> Option<Option<Id>> {
    if key == WORKSPACE_LIST {
        return Some(None);
    }
    Id::parse(key).map(Some)
}

/// Whether the person may add to the list (and close its tickets as done): a channel's, if they may have it changed (in
/// it, or a head); the workspace's, anyone.
fn may_add(store: Store, channel: Option<Id>) -> bool {
    match channel {
        None => true,
        Some(id) => {
            store.may(Act::ReachEveryChannel) || store.channel(id).is_some_and(|c| c.members.iter().any(|m| store.is_me(*m)))
        }
    }
}

/// Whether the person may set the list's order: a head, or (a channel's list) one of its leads.
fn may_rank(store: Store, channel: Option<Id>) -> bool {
    match channel {
        None => store.may(Act::RankTickets),
        Some(id) => store.may_in(Act::RankTickets, id),
    }
}

/// Whether the person may edit or drop `ticket`: they asked for it, or they may set the order.
fn may_change(store: Store, ticket: &Ticket) -> bool {
    store.is_me(ticket.asked_by) || may_rank(store, ticket.channel_id)
}

/// The name of whoever `id` is.
fn name(store: Store, id: Id) -> String {
    store.user(id).map(|u| u.display_name).unwrap_or_else(|| tr("someone no longer here").to_owned())
}

/// The sidebar's pill: the workspace's view of the tickets, with how many are open in the lists the person sees.
pub fn side_pill(store: Store) -> View {
    let count = create_selector(move || store.tickets.with(Vec::len));
    let current = create_selector(move || store.screen.get() == Screen::Tickets);
    let mut pill = crate::ui::SidePill::new("tickets", "checklist-minimalistic", tr("Tickets"), current);
    pill.label = Some(Box::new(move || trf("Tickets: {count}", &[("count", &count.get().to_string())])));
    pill.end = view! {
        (move || {
            let n = count.get();
            if n > 0 { view! { span(class="unread-count tickets-count") { (n.to_string()) } } } else { view! {} }
        })
    };
    pill.view(move || open(store))
}

/// The workspace's view: the workspace's list, then each channel's with open tickets (or a ticket a link led to), in the
/// sidebar's order. The ticket a link led to comes into view, lit up (`go_to`).
#[component]
pub fn TicketsView() -> View {
    let store = use_context::<Store>();
    let channels = create_memo(move || {
        let order = store.channels.with(|all| all.iter().map(|c| c.id).collect::<Vec<_>>());
        let with_tickets: std::collections::HashSet<Id> = store.tickets.with(|t| t.iter().filter_map(|t| t.channel_id).collect());
        // (The channel of the ticket a link led to shows too, open tickets or not, while that ticket is looked for or kept
        // among its closed ones: no longer once the link's job is done.)
        let led = store.ticket_target.with(|t| t.as_ref().and_then(|t| t.ticket.channel_id));
        let pinned = store.ticket_pin.with(|t| t.as_ref().and_then(|t| t.channel_id));
        order.into_iter().filter(|id| with_tickets.contains(id) || [led, pinned].contains(&Some(*id))).collect::<Vec<_>>()
    });
    let page = create_node_ref();
    let missing = Some(tr("That ticket could not be shown here."));
    let (key, read, scroll) = (|t: &Target| t.ticket.id.to_string(), |t: &Target| t.read, web_sys::ScrollBehavior::Smooth);
    crate::ui::light_up(store.ticket_target, page, "data-ticket", key, read, missing, scroll);
    view! {
        section(class="tickets-page relative h-full") {
            header(class="main-head absolute inset-x-0 top-0 z-30 pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))] pb-1/3", data-size-var="--header-height", data-size-var-on=".main-area") {
                div(class="flex h-[var(--entry-height)] w-full items-center gap-1 pl-1/3") {
                    (crate::ui::channel_badge(Some("checklist-minimalistic".to_owned()), "h-9 w-9 flex-none", "h-[18px] w-[18px]"))
                    h1(class="min-w-0 flex-1 truncate px-1/3 text-[15px] font-semibold leading-tight tracking-tight") { (tr("Tickets")) }
                }
            }
            div(
                r#ref=page,
                class="glass-page absolute inset-0 overflow-y-auto overflow-x-hidden overscroll-contain pl-[var(--edge-left,var(--space))] pr-[var(--edge-right,var(--space))]",
                style="padding-top: calc(var(--header-height, 64px) + var(--blur-distance)); padding-bottom: calc(var(--stage-foot, var(--composer-height, 90px)) + var(--blur-distance));",
            ) {
                div(class="mx-auto w-full max-w-[60rem] space-y-2 py-1") {
                    section(class="glass pane tickets-pane p-2") {
                        h2(class="tickets-heading") { (tr("The workspace")) }
                        p(class="tickets-about") { (tr("What is tied to no channel.")) }
                        (ticket_list(store, None, true))
                    }
                    Keyed(
                        list=channels,
                        view=move |id| {
                            let title = store.channel(id).map(|c| store.title(&c)).unwrap_or_default();
                            view! {
                                section(class="glass pane tickets-pane p-2") {
                                    div(class="tickets-heading-row") {
                                        h2(class="tickets-heading") { (title) }
                                        button(
                                            r#type="button",
                                            class="btn btn-ghost waiting-open",
                                            on:click=move |_| open_in_channel(store, id),
                                        ) {
                                            (icon("arrow-right-up", "h-4 w-4"))
                                            span { (tr("Open in the channel")) }
                                        }
                                    }
                                    (ticket_list(store, Some(id), true))
                                }
                            }
                        },
                        key=|id| *id,
                    )
                }
            }
        }
    }
}

/// Opens a channel's own Tickets.
fn open_in_channel(store: Store, id: Id) {
    crate::ui::cross_fade(move || {
        store.open(id);
        store.pane.set(crate::store::Pane::Tickets);
        store.screen.set(Screen::Chat);
    });
}

/// A channel's Tickets, in its stage: its list, then its latest closed tickets.
pub fn channel_pane(store: Store, id: Id) -> View {
    view! {
        div(class="mx-auto w-full max-w-2xl") {
            section(class="glass pane tickets-pane p-2") {
                h2(class="tickets-heading") { (tr("Tickets")) }
                (ticket_list(store, Some(id), false))
            }
        }
    }
}

/// A list: the box to add a ticket (for those who may), its open tickets in order (dragged by their ranks, for those who
/// may set the order), then, when asked for, its latest closed ones. Each row is kept by its ticket's identifier and
/// reads its ticket from the store, so a change elsewhere (another list, another ticket) leaves an open ticket and its edit
/// as they are. In the workspace's view (`linked`), it shows the closed ticket a link led to (`go_to`) among the others;
/// a channel's own pane leaves links to the workspace's view.
fn ticket_list(store: Store, channel: Option<Id>, linked: bool) -> View {
    let list_key = key(channel);
    let ids = create_selector(move || {
        store.tickets.with(|all| all.iter().filter(|t| t.channel_id == channel).map(|t| t.id).collect::<Vec<_>>())
    });
    let ranks = create_selector(move || may_rank(store, channel));
    let open_id = create_signal(None::<Id>);
    view! {
        div(class="tickets-list-wrap") {
            (if may_add(store, channel) { add_box(store, channel) } else { view! {} })
            (move || if ids.with(Vec::is_empty) {
                view! { p(class="tickets-empty") { (tr("Nothing to do here.")) } }
            } else {
                view! {}
            })
            ol(
                class="tickets-list",
                data-reorder=format!("tickets:{list_key}"),
                data-reorder-drag=move || ranks.get().then_some(""),
            ) {
                Keyed(list=ids, view=move |id| row(store, id, open_id), key=|id| *id)
            }
            (closed_section(store, channel, linked))
        }
    }
}

/// The box that adds a ticket to the list, last: its title, and what it is in full when the person opens it.
fn add_box(store: Store, channel: Option<Id>) -> View {
    let title = create_signal(String::new());
    let text = create_signal(String::new());
    let more = create_signal(false);
    let busy = create_signal(false);
    let add = move || {
        let given = title.get_clone_untracked();
        if given.trim().is_empty() || busy.get_untracked() {
            return;
        }
        busy.set(true);
        let form = NewTicket { channel_id: channel, title: given, text: text.get_clone_untracked(), rank: None };
        spawn_local(async move {
            match api::post::<Ticket>("/api/tickets", &form).await {
                Ok(ticket) => {
                    store.tickets.update(|all| {
                        if !all.iter().any(|t| t.id == ticket.id) {
                            all.push(ticket);
                        }
                    });
                    // (The box may be gone meanwhile: another pane, another channel.)
                    if title.is_alive() {
                        title.set(String::new());
                        text.set(String::new());
                        more.set(false);
                    }
                }
                Err(e) => store.fail(e),
            }
            if busy.is_alive() {
                busy.set(false);
            }
        });
    };
    view! {
        form(class="tickets-add", on:submit=move |e: web_sys::SubmitEvent| {
            e.prevent_default();
            add();
        }) {
            div(class="tickets-add-line") {
                input(
                    class="field",
                    maxlength="200",
                    placeholder=tr("Add a ticket…"),
                    aria-label=tr("A new ticket"),
                    bind:value=title,
                )
                button(
                    r#type="button",
                    class="btn btn-icon",
                    title=tr("Say more"),
                    aria-label=tr("Say more"),
                    aria-pressed=move || more.get().to_string(),
                    on:click=move |_| more.set(!more.get_untracked()),
                ) { (icon("pen", "h-4 w-4")) }
                button(r#type="submit", class="btn btn-primary", disabled=move || busy.get() || title.with(|t| t.trim().is_empty())) {
                    (tr("Add"))
                }
            }
            (move || if more.get() {
                view! {
                    textarea(class="field tickets-add-text", rows="4", maxlength="16000", placeholder=tr("What is asked, in full…"), bind:value=text)
                }
            } else {
                view! {}
            })
        }
    }
}

/// Where a ticket stands, in words.
fn state_words(store: Store, ticket: &Ticket) -> Option<String> {
    match ticket.state {
        TicketState::Open => None,
        TicketState::UnderWay => Some(match ticket.agent_id {
            Some(agent) => trf("Under way: {name}", &[("name", &name(store, agent))]),
            None => tr("Under way").to_owned(),
        }),
        TicketState::Waiting => Some(trf("Waiting on {what}", &[("what", &ticket.waiting_on)])),
    }
}

/// The class of a ticket's state, as its row shows it.
fn state_class(state: TicketState) -> &'static str {
    match state {
        TicketState::Open => "tickets-state",
        TicketState::UnderWay => "tickets-state under-way",
        TicketState::Waiting => "tickets-state waiting",
    }
}

/// Who asked for a ticket, and when.
fn asked_words(store: Store, ticket: &Ticket) -> String {
    let when = format!("{} {}", crate::time::day(ticket.created_at), crate::time::clock(ticket.created_at));
    trf("Asked by {name}, {when}", &[("name", &name(store, ticket.asked_by)), ("when", &when)])
}

/// A ticket's identifier, at the end of its row: discreet, and a click copies the ticket's link (`/?t=<id>`), which opens
/// it from anywhere (`go_to`).
fn id_pill(store: Store, id: Id) -> View {
    let label = id.to_string();
    let link = move || crate::doc_links::absolute(&crate::doc_links::ticket_address(id.as_str()));
    crate::code::copy_pill(store, "sha tickets-id", label, "link-minimalistic-2", tr("Copy the ticket's link"), tr("Link copied"), link)
}

/// A ticket of the list, `id`, as the store has it now: its rank (by which it is dragged), its title, where it stands
/// and its identifier; opened, what it is in full and what one may do with it.
fn row(store: Store, id: Id, open_id: Signal<Option<Id>>) -> View {
    let ticket = create_selector(move || store.tickets.with(|all| all.iter().find(|t| t.id == id).cloned()));
    let opened = create_selector(move || open_id.with(|open| *open == Some(id)));
    let rank = move || ticket.with(|t| t.as_ref().map(|t| t.rank.to_string()).unwrap_or_default());
    let rank_said = move || trf("Rank {rank}", &[("rank", &rank())]);
    let title = move || ticket.with(|t| t.as_ref().map(|t| t.title.clone()).unwrap_or_default());
    let asked = move || ticket.with(|t| t.as_ref().map(|t| asked_words(store, t)).unwrap_or_default());
    let state = move || ticket.with(|t| t.as_ref().and_then(|t| state_words(store, t).map(|words| (state_class(t.state), words))));
    let patched = move || ticket.with(|t| t.as_ref().is_some_and(|t| t.patch.is_some()));
    let pill = id_pill(store, id);
    let (reorder_id, data_ticket) = (id.to_string(), id.to_string());
    view! {
        li(class=move || if opened.get() { "tickets-row open" } else { "tickets-row" }, data-reorder-id=reorder_id, data-ticket=data_ticket) {
            div(class="tickets-row-line") {
                span(class="tickets-rank", data-reorder-handle="", aria-label=rank_said) { (rank) }
                button(
                    r#type="button",
                    class="tickets-title",
                    aria-expanded=move || opened.get().to_string(),
                    on:click=move |_| open_id.set(if opened.get_untracked() {
                        None
                    } else {
                        ticket.with_untracked(|t| t.as_ref().map(|t| t.id))
                    }),
                ) {
                    span(class="tickets-title-text") { (title) }
                    span(class="search-meta") {
                        (move || match state() {
                            Some((class, words)) => view! { span(class=class) { (words) } },
                            None => view! {},
                        })
                        (move || if patched() {
                            view! { span(class="tickets-state patched") { (tr("Patched for now")) } }
                        } else {
                            view! {}
                        })
                        span { (asked) }
                    }
                }
                (pill)
            }
            (move || if opened.get() { untrack(|| details(store, ticket)) } else { view! {} })
        }
    }
}

/// An open ticket in full, as the store has it now (`ticket`): its text, and what the person may do with it. Its own
/// signals may be gone by the time the server answers (the ticket left the list, or the row was closed): each is set only
/// while it lives.
fn details(store: Store, ticket: ReadSignal<Option<Ticket>>) -> View {
    let editing = create_signal(false);
    let title = create_signal(String::new());
    let text = create_signal(String::new());
    let busy = create_signal(false);
    let exists = create_selector(move || ticket.with(Option::is_some));
    let change = move |form: TicketChange| {
        let Some(id) = ticket.with_untracked(|t| t.as_ref().map(|t| t.id)) else { return };
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        // (A ticket moved changes the others' ranks too: the list is read again.)
        let moved = form.rank.is_some();
        spawn_local(async move {
            match api::patch::<Ticket>(&format!("/api/tickets/{id}"), &form).await {
                Ok(changed) => {
                    store.tickets.update(|all| {
                        if changed.outcome.is_some() {
                            all.retain(|t| t.id != changed.id);
                        } else if let Some(t) = all.iter_mut().find(|t| t.id == changed.id) {
                            *t = changed;
                        }
                    });
                    if moved {
                        load(store);
                    }
                    if editing.is_alive() {
                        editing.set(false);
                    }
                }
                Err(e) => store.fail(e),
            }
            if busy.is_alive() {
                busy.set(false);
            }
        });
    };
    let usernames: Vec<String> = store.users.with_untracked(|us| us.iter().map(|u| u.username.clone()).collect());
    view! {
        div(class="tickets-details") {
            // (The form follows only whether it is edited and the ticket is still there: a change of the ticket meanwhile
            // never rebuilds it under the person's hands.)
            (move || {
                if !exists.get() {
                    return view! {};
                }
                if editing.get() {
                    return view! {
                        form(class="tickets-edit", on:submit=move |e: web_sys::SubmitEvent| {
                            e.prevent_default();
                            change(TicketChange {
                                title: Some(title.get_clone_untracked()),
                                text: Some(text.get_clone_untracked()),
                                ..TicketChange::default()
                            });
                        }) {
                            input(class="field", maxlength="200", aria-label=tr("The ticket's title"), bind:value=title)
                            textarea(class="field tickets-add-text", rows="6", maxlength="16000", aria-label=tr("What is asked, in full"), bind:value=text)
                            div(class="tickets-actions") {
                                button(r#type="submit", class="btn btn-small btn-primary", disabled=move || busy.get()) { (tr("Save")) }
                                button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| editing.set(false)) { (tr("Cancel")) }
                            }
                        }
                    };
                }
                let usernames = usernames.clone();
                view! { (move || {
                let Some(now) = ticket.get_clone() else { return view! {} };
                let html = crate::markdown::render(&now.text, &usernames, None);
                let has_text = !now.text.trim().is_empty();
                let changes = may_change(store, &now);
                let ranks = may_rank(store, now.channel_id) && now.rank > 1;
                let closes = may_add(store, now.channel_id);
                let message = now.message_id;
                let added_by = (now.added_by != now.asked_by).then(|| trf("Put in by {name}", &[("name", &name(store, now.added_by))]));
                let (old_title, old_text) = (now.title.clone(), now.text.clone());
                let patch = now.patch.as_ref().map(|p| (p.landed.clone(), p.final_solution.clone()));
                view! {
                    (if has_text {
                        view! {
                            div(
                                class="message-body tickets-text",
                                dangerously_set_inner_html=html,
                                on:click=crate::notes::follow_link,
                            )
                        }
                    } else {
                        view! {}
                    })
                    (match added_by {
                        Some(words) => view! { p(class="search-meta") { (words) } },
                        None => view! {},
                    })
                    (match patch {
                        Some((landed, final_solution)) => view! {
                            div(class="tickets-patch") {
                                p { (trf("For now: {what}", &[("what", &landed)])) }
                                p { (trf("The final solution, still to come: {what}", &[("what", &final_solution)])) }
                            }
                        },
                        None => view! {},
                    })
                    div(class="tickets-actions") {
                        (if closes {
                            view! {
                                button(
                                    r#type="button",
                                    class="btn btn-small btn-primary",
                                    disabled=move || busy.get(),
                                    on:click=move |_| {
                                        change(TicketChange { close: Some(TicketOutcome::Done), ..TicketChange::default() });
                                    },
                                ) {
                                    (icon("check-circle", "h-4 w-4"))
                                    span { (tr("Done")) }
                                }
                            }
                        } else {
                            view! {}
                        })
                        (if ranks {
                            view! {
                                button(
                                    r#type="button",
                                    class="btn btn-small btn-glass",
                                    disabled=move || busy.get(),
                                    on:click=move |_| {
                                        crate::ui::before_reorder();
                                        change(TicketChange { rank: Some(1), ..TicketChange::default() });
                                    },
                                ) {
                                    (icon("double-alt-arrow-up", "h-4 w-4"))
                                    span { (tr("Move first")) }
                                }
                            }
                        } else {
                            view! {}
                        })
                        (if changes {
                            let (old_title, old_text) = (old_title.clone(), old_text.clone());
                            view! {
                                button(r#type="button", class="btn btn-small btn-glass", on:click=move |_| {
                                    title.set(old_title.clone());
                                    text.set(old_text.clone());
                                    editing.set(true);
                                }) {
                                    (icon("pen", "h-4 w-4"))
                                    span { (tr("Edit")) }
                                }
                                button(
                                    r#type="button",
                                    class="btn btn-small btn-danger",
                                    disabled=move || busy.get(),
                                    on:click=move |_| {
                                        change(TicketChange { close: Some(TicketOutcome::Dropped), ..TicketChange::default() });
                                    },
                                ) {
                                    (icon("close-circle", "h-4 w-4"))
                                    span { (tr("Drop")) }
                                }
                            }
                        } else {
                            view! {}
                        })
                        (match message {
                            Some(at) => view! {
                                button(r#type="button", class="btn btn-ghost waiting-open", on:click=move |_| store.go_to_message(at)) {
                                    (icon("arrow-right-up", "h-4 w-4"))
                                    span { (tr("Where it was asked")) }
                                }
                            },
                            None => view! {},
                        })
                    }
                }
                }) }
            })
        }
    }
}

/// The list's latest closed tickets, read when the person asks for them (and again as the list changes while they show).
/// In the workspace's view (`linked`), also as a link leads to one of them (`go_to`): that one is kept among them
/// (`Store::ticket_pin`), even when it closed before the latest, put in its place by when it closed, until the person
/// folds them or follows another link.
fn closed_section(store: Store, channel: Option<Id>, linked: bool) -> View {
    let shown = create_signal(false);
    // (As read, and the reading asked last: only its answer is taken.)
    let latest = create_signal(None::<Vec<Ticket>>);
    let asked = create_signal(0u32);
    // (Whether the closed ticket a link led to is this list's, kept among its closed ones.)
    let pinned_here = move |t: &Option<Ticket>| linked && t.as_ref().is_some_and(|t| t.channel_id == channel);
    let closed = create_memo(move || {
        let found = latest.get_clone()?;
        let pinned = store.ticket_pin.with(|t| t.clone().filter(|_| pinned_here(t)));
        Some(with_pinned(store, found, pinned))
    });
    // (Whether the ticket a link led to waits for this list's closed ones to be read.)
    let led_here = move |t: &Option<Target>| linked && t.as_ref().is_some_and(|t| !t.read && t.ticket.channel_id == channel);
    let read = move || {
        let request = asked.get_untracked() + 1;
        asked.set(request);
        let path = format!("/api/tickets?channel={}&closed=true", key(channel));
        spawn_local(async move {
            let found = api::get::<Vec<Ticket>>(&path).await;
            if !asked.is_alive() || asked.get_untracked() != request {
                return;
            }
            // (The ticket a link led here, if it waits for this reading: it is looked for once read, or let go.)
            let led = store.ticket_target.with_untracked(led_here);
            match found {
                Ok(found) => {
                    latest.set(Some(found));
                    if led {
                        store.ticket_target.update(|t| {
                            if let Some(t) = t {
                                t.read = true;
                            }
                        });
                    }
                }
                Err(e) => {
                    if led {
                        store.ticket_target.set(None);
                    }
                    store.fail(e);
                }
            }
        });
    };
    create_effect(move || {
        store.tickets_changed.track();
        if untrack(|| shown.get()) {
            read();
        }
    });
    create_effect(move || {
        if store.ticket_target.with(led_here) {
            untrack(|| {
                if !shown.get() {
                    shown.set(true);
                }
                read();
            });
        }
    });
    let body = move || {
        if !shown.get() {
            return view! {};
        }
        match closed.get_clone() {
            None => view! { p(class="tickets-empty") { (tr("Loading…")) } },
            Some(found) if found.is_empty() => view! { p(class="tickets-empty") { (tr("Nothing done here yet.")) } },
            Some(found) => View::from(
                found
                    .into_iter()
                    .map(|ticket| {
                        let by = ticket.closed_by.map(|id| name(store, id)).unwrap_or_default();
                        let when = ticket.closed_at.map(|at| format!("{} {}", crate::time::day(at), crate::time::clock(at))).unwrap_or_default();
                        let said: [(&str, &dyn std::fmt::Display); 2] = [("name", &by), ("when", &when)];
                        let meta = match ticket.outcome {
                            Some(TicketOutcome::Dropped) => trf("Dropped by {name}, {when}", &said),
                            _ => trf("Done by {name}, {when}", &said),
                        };
                        let note = if ticket.note.is_empty() {
                            view! {}
                        } else {
                            let said = ticket.note.clone();
                            view! { span(class="tickets-note") { (said) } }
                        };
                        let title = ticket.title.clone();
                        let pill = id_pill(store, ticket.id);
                        view! {
                            li(class="tickets-row closed", data-ticket=ticket.id.to_string()) {
                                div(class="tickets-row-line") {
                                    div(class="tickets-title") {
                                        span(class="tickets-title-text") { (title) }
                                        span(class="search-meta") { span { (meta) } }
                                        (note)
                                    }
                                    (pill)
                                }
                            }
                        }
                    })
                    .collect::<Vec<_>>(),
            ),
        }
    };
    view! {
        div(class="tickets-closed") {
            button(
                r#type="button",
                class="btn btn-small btn-glass tickets-closed-toggle",
                aria-expanded=move || shown.get().to_string(),
                on:click=move |_| {
                    let now = !shown.get_untracked();
                    shown.set(now);
                    if now {
                        read();
                    } else if store.ticket_pin.with_untracked(pinned_here) {
                        store.ticket_pin.set(None);
                    }
                },
            ) {
                (icon("checklist", "h-4 w-4"))
                span { (move || if shown.get() { tr("Hide what was done") } else { tr("What was done lately") }) }
            }
            ol(class="tickets-list") { (body) }
        }
    }
}

/// A list's latest closed tickets as read (`found`, the latest first), with the closed ticket a link led to (`pinned`) in
/// its place by when it closed, if it is not among them; not if it is open again.
fn with_pinned(store: Store, mut found: Vec<Ticket>, pinned: Option<Ticket>) -> Vec<Ticket> {
    let Some(pinned) = pinned else { return found };
    let open_again = store.tickets.with_untracked(|open| open.iter().any(|t| t.id == pinned.id));
    if !open_again && !found.iter().any(|t| t.id == pinned.id) {
        let at = found.iter().position(|t| t.closed_at < pinned.closed_at).unwrap_or(found.len());
        found.insert(at, pinned);
    }
    found
}

/// The new order of a list a head (or lead) dragged a ticket in (`reorder.js`): it shows at once and goes to the server,
/// which tells everyone. `list` is the list's name (`tickets:<key>`), `ids` its tickets' identifiers in their new order.
pub fn reordered(store: Store, list: &str, ids: Vec<Id>) {
    let Some(channel) = list.strip_prefix("tickets:").and_then(list_of_key) else { return };
    if !untrack(|| may_rank(store, channel)) {
        return;
    }
    crate::ui::before_reorder();
    store.tickets.update(|all| {
        let (mut these, others): (Vec<Ticket>, Vec<Ticket>) = all.drain(..).partition(|t| t.channel_id == channel);
        these.sort_by_key(|t| ids.iter().position(|id| *id == t.id).unwrap_or(usize::MAX));
        for (index, ticket) in these.iter_mut().enumerate() {
            ticket.rank = u32::try_from(index + 1).unwrap_or(u32::MAX);
        }
        *all = others;
        all.extend(these);
    });
    let form = TicketOrder { channel_id: channel, ids };
    spawn_local(async move {
        if let Err(e) = api::put::<Vec<Ticket>>("/api/tickets/order", &form).await {
            store.fail(e);
            load(store);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use polybius_protocol::testing::c;

    #[test]
    fn a_list_is_named_by_its_channel_or_as_the_workspaces() {
        assert_eq!(key(None), "workspace");
        assert_eq!(key(Some(c(4))), c(4).to_string());
        for list in [None, Some(c(4))] {
            assert_eq!(list_of_key(&key(list)), Some(list));
        }
        assert_eq!(list_of_key("0"), None);
        assert_eq!(list_of_key("nope"), None);
    }
}
