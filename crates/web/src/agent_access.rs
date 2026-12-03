//! What the admin lets an agent reach beyond its own folders, in its row of the Agents card (the admin only): folders
//! of the server, each read only or written to (for the admin's requests, or for those of whoever may change a
//! channel), and the server's graphics cards. Each change is saved at once, and applies from the agent's next piece of
//! work; the server refuses a folder no agent may be given, and says why.

use polybius_protocol::{AgentArchiving, AgentFolder, AgentFolders, AgentGpu, ChannelKind, Id, OldId};
use sycamore::prelude::*;
use wasm_bindgen_futures::spawn_local;

use crate::{
    api,
    i18n::{tr, trf},
    menu::{Choice, Look, menu},
    store::Store,
    ui::icon,
};

/// How the agent has a server folder: read only, written to for the admin's requests, or for those of whoever may
/// change a channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Access {
    ReadOnly,
    Admin,
    Channel(Id),
}

impl Access {
    fn of(folder: &AgentFolder) -> Self {
        match (folder.writable, folder.channel) {
            (false, _) => Self::ReadOnly,
            (true, None) => Self::Admin,
            (true, Some(id)) => Self::Channel(id),
        }
    }

    /// The folder `path`, had this way.
    fn folder(self, path: String) -> AgentFolder {
        match self {
            Self::ReadOnly => AgentFolder { path, writable: false, channel: None },
            Self::Admin => AgentFolder { path, writable: true, channel: None },
            Self::Channel(id) => AgentFolder { path, writable: true, channel: Some(id) },
        }
    }
}

/// The ways to have a folder: read only, written to for the admin, or for each channel's people (`channels`: their ids
/// and names).
fn access_choices(channels: &[(Id, String)]) -> Vec<Choice<Access>> {
    let mut choices =
        vec![Choice::new(Access::ReadOnly, tr("Read only")), Choice::new(Access::Admin, tr("Read and write for you"))];
    choices.extend(channels.iter().map(|(id, name)| {
        Choice::new(Access::Channel(*id), trf("Read and write for the people of {name}", &[("name", name)]))
    }));
    choices
}

/// The agent `agent`'s server folders: each with how it has it and a way to take it away, and a field to add one.
pub fn folders_section(store: Store, agent: OldId) -> View {
    let folders = create_signal(None::<Vec<AgentFolder>>);
    let path = move || format!("/api/agents/{agent}/folders");
    spawn_local(async move {
        match api::get::<AgentFolders>(&path()).await {
            Ok(got) if folders.is_alive() => folders.set(Some(got.folders)),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    let adding = create_signal(String::new());
    // Shown at once, saved; the server's answer (or, if it refuses, what it keeps) follows. `added`: the folder typed
    // in, whose field empties once it is kept.
    let save = move |changed: Vec<AgentFolder>, added: bool| {
        let before = folders.get_clone_untracked();
        folders.set(Some(changed.clone()));
        spawn_local(async move {
            match api::put::<AgentFolders>(&path(), &AgentFolders { folders: changed }).await {
                Ok(saved) if folders.is_alive() => {
                    folders.set(Some(saved.folders));
                    if added {
                        adding.set(String::new());
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if folders.is_alive() {
                        folders.set(before);
                    }
                }
            }
        });
    };
    let add = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let wanted = adding.get_clone_untracked().trim().to_owned();
        let Some(mut list) = folders.get_clone_untracked() else { return };
        if wanted.is_empty() {
            return;
        }
        list.push(AgentFolder { path: wanted, writable: false, channel: None });
        save(list, true);
    };
    let channels = create_selector(move || {
        store.channels.with(|all| {
            all.iter().filter(|c| c.kind == ChannelKind::Channel).map(|c| (c.id, c.shown_name().to_owned())).collect::<Vec<_>>()
        })
    });
    let rows = move || {
        let Some(list) = folders.get_clone() else { return view! { p(class="hint mt-0") { (tr("Loading…")) } } };
        if list.is_empty() {
            return view! { p(class="hint mt-0") { (tr("None yet.")) } };
        }
        let choices = access_choices(&channels.get_clone());
        let rows = list
            .iter()
            .enumerate()
            .map(|(at, folder)| {
                let (shown, access) = (folder.path.clone(), Access::of(folder));
                let pick = move |chosen: Access| {
                    if let Some(mut list) = folders.get_clone_untracked()
                        && let Some(folder) = list.get_mut(at)
                    {
                        *folder = chosen.folder(folder.path.clone());
                        save(list, false);
                    }
                };
                let remove = move |_| {
                    if let Some(mut list) = folders.get_clone_untracked().filter(|l| at < l.len()) {
                        list.remove(at);
                        save(list, false);
                    }
                };
                let look = Look {
                    name: tr("How it has this folder"),
                    icon: None,
                    placeholder: tr("A channel you are not in"),
                    class: "min-w-0",
                };
                let chosen = menu(choices.clone(), move || Some(access), pick, look);
                let named = trf("Take {path} away", &[("path", &shown)]);
                let (tip, label) = (shown.clone(), named.clone());
                view! {
                    li(class="setting-row py-1/2") {
                        // (Whole, wrapping where it must: a path's end is what tells folders apart.)
                        span(class="break-all font-mono text-[13px]", title=tip) { (shown) }
                        div(class="flex items-center gap-1/2") {
                            (chosen)
                            button(r#type="button", class="btn btn-icon btn-small btn-danger shrink-0", aria-label=label, title=named, on:click=remove) {
                                (icon("close-circle", "h-4 w-4"))
                            }
                        }
                    }
                }
            })
            .collect::<Vec<_>>();
        view! { ul(class="divide-y divide-border text-sm") { (rows) } }
    };
    view! {
        div(class="space-y-1") {
            p(class="text-xs text-faint") {
                (tr("Folders of the server it sees in its container, at their own paths. What it writes there is written for real, outside any repository. Never the server's root, its home or its hidden folders, nor the workspace's own folder."))
            }
            (rows)
            form(class="flex items-center gap-1", on:submit=add) {
                input(class="field min-w-0 flex-1 font-mono text-[13px]", placeholder="/srv/datasets", aria-label=tr("A folder of the server"), autocomplete="off", bind:value=adding)
                button(r#type="submit", class="btn btn-glass shrink-0", disabled=move || adding.with(|a| a.trim().is_empty())) {
                    (icon("add-folder", "h-[18px] w-[18px]")) (tr("Add"))
                }
            }
        }
    }
}

/// The agent `agent`'s "Graphics cards" switch, with a word when the server has none.
pub fn gpu_switch(store: Store, agent: OldId) -> View {
    let gpu = create_signal(None::<AgentGpu>);
    let path = move || format!("/api/agents/{agent}/gpu");
    spawn_local(async move {
        match api::get::<AgentGpu>(&path()).await {
            Ok(got) if gpu.is_alive() => gpu.set(Some(got)),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    // Shown at once, saved; the server's answer (or, if it refuses, what it keeps) follows.
    let set = move |on: bool| {
        let Some(before) = gpu.get_untracked() else { return };
        if before.on == on {
            return;
        }
        gpu.set(Some(AgentGpu { on, ..before }));
        spawn_local(async move {
            match api::put::<AgentGpu>(&path(), &AgentGpu { on, found: before.found }).await {
                Ok(saved) if gpu.is_alive() => gpu.set(Some(saved)),
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if gpu.is_alive() {
                        gpu.set(Some(before));
                    }
                }
            }
        });
    };
    let label = create_selector(move || {
        store.user(agent).map(|u| trf("{name} may use the graphics cards", &[("name", &u.display_name)])).unwrap_or_default()
    });
    let none_found = create_selector(move || gpu.with(|g| g.is_some_and(|g| !g.found)));
    let switch = crate::ui::switch(move || gpu.with(|g| g.is_some_and(|g| g.on)), set, move || label.get_clone());
    view! {
        div(class="flex items-center gap-1") {
            (if none_found.get() { view! { span(class="text-xs text-faint") { (tr("None found")) } } } else { view! {} })
            (switch)
        }
    }
}

/// The agent `agent`'s "Archive files and folders" switch (the heads): its `archive` tool, for the channels whoever it
/// works for may change.
pub fn archiving_switch(store: Store, agent: OldId) -> View {
    let archiving = create_signal(None::<AgentArchiving>);
    let path = move || format!("/api/agents/{agent}/archiving");
    spawn_local(async move {
        match api::get::<AgentArchiving>(&path()).await {
            Ok(got) if archiving.is_alive() => archiving.set(Some(got)),
            Ok(_) => {}
            Err(e) => store.fail(e),
        }
    });
    // Shown at once, saved; the server's answer (or, if it refuses, what it keeps) follows.
    let set = move |on: bool| {
        let Some(before) = archiving.get_untracked() else { return };
        if before.on == on {
            return;
        }
        archiving.set(Some(AgentArchiving { on }));
        spawn_local(async move {
            match api::put::<AgentArchiving>(&path(), &AgentArchiving { on }).await {
                Ok(saved) if archiving.is_alive() => archiving.set(Some(saved)),
                Ok(_) => {}
                Err(e) => {
                    store.fail(e);
                    if archiving.is_alive() {
                        archiving.set(Some(before));
                    }
                }
            }
        });
    };
    let label = create_selector(move || {
        store.user(agent).map(|u| trf("{name} may archive files and folders", &[("name", &u.display_name)])).unwrap_or_default()
    });
    crate::ui::switch(move || archiving.with(|a| a.is_some_and(|a| a.on)), set, move || label.get_clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_ids::c;

    #[test]
    fn each_way_to_have_a_folder_reads_back() {
        let path = || "/srv/runs".to_owned();
        for access in [Access::ReadOnly, Access::Admin, Access::Channel(c(7))] {
            assert_eq!(Access::of(&access.folder(path())), access);
        }
        // (A folder read only for a channel is read only.)
        assert_eq!(Access::of(&AgentFolder { path: path(), writable: false, channel: Some(c(7)) }), Access::ReadOnly);
        let words: Vec<String> = access_choices(&[(c(7), "Design".into())]).into_iter().map(|c| c.label).collect();
        assert_eq!(words, ["Read only", "Read and write for you", "Read and write for the people of Design"]);
    }
}
