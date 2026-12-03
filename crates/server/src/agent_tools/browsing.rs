//! The agent's browser tabs (see `browser`): it opens pages in tabs of its own, reads each page as text with an id on
//! every element it can act on, clicks, types, presses keys, scrolls, goes back or forward, looks at the page or one
//! image, and keeps its tabs as people keep terminals: it lists them (its own, and those other agents shared with it,
//! never anyone else's), names them, closes them, and shares one with another agent (the very tab, as it is).

use polybius_protocol::{OldId, User};
use serde_json::{Value, json};

use super::{Caller, failed};
use crate::{AppState, browser};

/// The browser's tools, by name.
pub const TOOLS: [&str; 13] = [
    "browser_tabs",
    "browser_open",
    "browser_read",
    "browser_click",
    "browser_type",
    "browser_press",
    "browser_scroll",
    "browser_go",
    "browser_screenshot",
    "browser_image",
    "browser_rename",
    "browser_close",
    "browser_share",
];

/// Does what a browser tool is called for.
pub async fn call(state: &AppState, caller: &Caller, tool: &str, arguments: &Value) -> Result<Value, String> {
    let done = act(state, caller, tool, arguments).await;
    // (Those who may watch its tabs read the list again if they show it: one opened, moved, renamed, shared, closed.)
    if tool != "browser_tabs" {
        browser::watching::tell_changed(state, caller.agent.id, caller.asker.id).await;
    }
    done
}

async fn act(state: &AppState, caller: &Caller, tool: &str, arguments: &Value) -> Result<Value, String> {
    let (layout, agent) = (&state.layout, caller.agent.id);
    match tool {
        "browser_tabs" => tabs(state, caller).await,
        "browser_open" => {
            let url = arguments["url"].as_str().unwrap_or_default();
            let name = arguments["name"].as_str().map(str::to_owned).filter(|n| !n.trim().is_empty());
            browser::open(layout, agent, Some(caller.asker.id), url, optional_number(arguments, "tab")?, name).await
        }
        "browser_read" => {
            let from = optional_number(arguments, "from")?.unwrap_or(0) as usize;
            browser::read(layout, agent, tab(arguments)?, from).await
        }
        "browser_click" => browser::click(layout, agent, tab(arguments)?, number(arguments, "element")?).await,
        "browser_type" => {
            let text = arguments["text"].as_str().ok_or("Give the text to type (`text`).")?;
            let (keep, submit) = (arguments["keep"] == true, arguments["submit"] == true);
            browser::type_in(layout, agent, tab(arguments)?, number(arguments, "element")?, text, keep, submit).await
        }
        "browser_press" => {
            let key = arguments["key"].as_str().ok_or("Give the key to press (`key`).")?;
            browser::press(layout, agent, tab(arguments)?, key).await
        }
        "browser_scroll" => {
            let to = arguments["to"].as_str().unwrap_or("down");
            browser::scroll(layout, agent, tab(arguments)?, to, optional_number(arguments, "element")?).await
        }
        "browser_go" => {
            let way = arguments["way"].as_str().ok_or("Say which way to go (`way`: back, forward or reload).")?;
            browser::go(layout, agent, tab(arguments)?, way).await
        }
        "browser_screenshot" => {
            let id = tab(arguments)?;
            let picture = browser::screenshot(layout, agent, id, arguments["whole"] != false).await?;
            Ok(picture_of(id, picture))
        }
        "browser_image" => {
            let id = tab(arguments)?;
            let picture = browser::image(layout, agent, id, number(arguments, "element")?).await?;
            Ok(picture_of(id, picture))
        }
        "browser_rename" => {
            let name = arguments["name"].as_str().map(str::to_owned);
            let tab = browser::rename(layout, agent, tab(arguments)?, name).await?;
            Ok(json!({ "tab": tab.id, "name": tab.shown_name() }))
        }
        "browser_close" => {
            let id = tab(arguments)?;
            Ok(match browser::close(layout, agent, id).await? {
                browser::Reach::Own => json!({ "closed": id }),
                browser::Reach::Shared => {
                    json!({ "closed": id, "note": "It was shared with you: it is closed for you, its owner keeps it." })
                }
            })
        }
        "browser_share" => share(state, caller, arguments).await,
        _ => Err(format!("There is no tool called {tool}.")),
    }
}

/// A tab's id, as a tool is given it.
fn tab(arguments: &Value) -> Result<u32, String> {
    number(arguments, "tab")
}

fn number(arguments: &Value, key: &str) -> Result<u32, String> {
    optional_number(arguments, key)?.ok_or_else(|| format!("Give `{key}`, a number."))
}

fn optional_number(arguments: &Value, key: &str) -> Result<Option<u32>, String> {
    match &arguments[key] {
        Value::Null => Ok(None),
        Value::Number(n) => {
            n.as_u64().and_then(|n| u32::try_from(n).ok()).map(Some).ok_or_else(|| format!("`{key}` is a number."))
        }
        Value::String(s) if s.trim().is_empty() => Ok(None),
        Value::String(s) => s.trim().trim_start_matches('#').parse().map(Some).map_err(|_| format!("`{key}` is a number.")),
        _ => Err(format!("`{key}` is a number.")),
    }
}

/// A picture as the tool answers it: the MCP server gives it as an image (see `relay`), with the rest as text.
fn picture_of(tab: u32, picture: browser::Picture) -> Value {
    let mut shown = json!({
        "tab": tab,
        "size": format!("{}×{} pixels", picture.width, picture.height),
        "image": { "data": picture.data, "mimeType": "image/jpeg" },
    });
    if let Some(cut) = picture.cut {
        shown["cut"] = json!(cut);
    }
    shown
}

/// The agent's tabs, and those shared with it, each with whose it is and whom it is shared with.
async fn tabs(state: &AppState, caller: &Caller) -> Result<Value, String> {
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    let handle =
        |id: OldId| users.iter().find(|u| u.id == id).map_or_else(|| format!("party {id}"), |u| format!("@{}", u.username));
    let listed: Vec<Value> = browser::tabs(&state.layout, caller.agent.id)
        .await
        .iter()
        .map(|tab| {
            let mut shown = json!({
                "tab": tab.id,
                "name": tab.shown_name(),
                "title": tab.title,
                "url": tab.url,
                "last_used": super::time(tab.used, false),
            });
            if tab.owner == caller.agent.id {
                if !tab.shared.is_empty() {
                    shown["shared_with"] = json!(tab.shared.iter().map(|a| handle(*a)).collect::<Vec<_>>());
                }
            } else {
                shown["shared_by"] = json!(handle(tab.owner));
            }
            shown
        })
        .collect();
    if listed.is_empty() {
        return Ok(json!({ "tabs": [], "note": "You have no tabs open: `browser_open` opens a page." }));
    }
    Ok(json!({ "tabs": listed, "most": browser::MOST_TABS }))
}

/// Shares one of the agent's tabs with another agent (or stops sharing it).
async fn share(state: &AppState, caller: &Caller, arguments: &Value) -> Result<Value, String> {
    let id = tab(arguments)?;
    let given = arguments["with"].as_str().ok_or("Give the agent to share it with (`with`, as @username).")?;
    let username = given.trim().trim_start_matches(['@', '\u{FF20}']);
    let users = crate::auth::all_users(&state.db).await.map_err(failed)?;
    let Some(other) = users.iter().find(|u| u.username.eq_ignore_ascii_case(username) && !u.removed) else {
        return Err(format!("No one in the workspace is called @{username}: `parties` lists everyone."));
    };
    if !other.is_agent {
        return Err(format!("@{} is a person: tabs are shared with agents.", other.username));
    }
    if other.id == caller.agent.id {
        return Err("The tab is yours already.".into());
    }
    let stop = arguments["stop"] == true;
    let tab = browser::share(&state.layout, caller.agent.id, id, other.id, stop).await?;
    Ok(if stop {
        json!({ "tab": tab.id, "no_longer_shared_with": format!("@{}", other.username) })
    } else {
        json!({
            "tab": tab.id,
            "shared_with": format!("@{}", other.username),
            "note": shared_note(other),
        })
    })
}

fn shared_note(other: &User) -> String {
    format!(
        "@{} now sees this tab in its `browser_tabs` and may use it as you do (the same page, as it is now). Tell it so if it \
         should look.",
        other.username
    )
}

/// The browser tools, as the MCP server lists them.
pub fn listing() -> Vec<Value> {
    let tab = json!({ "type": "integer", "description": "The tab's number, from `browser_tabs` or `browser_open`." });
    let element =
        json!({ "type": "integer", "description": "The element's number, as the page's text shows it (`[12 button: Send]`)." });
    vec![
        json!({
            "name": "browser_tabs",
            "description": "Your browser tabs: those you opened, and those other agents shared with you (never \
                another agent's otherwise), most recently used first, each with its number, its name (the one you \
                gave it, else the page's title), its address, and whom it is shared with or by. There may be none. \
                Polybius keeps them: a tab not used for a while is opened again at its address when you use it next.",
            "inputSchema": { "type": "object", "properties": {} },
        }),
        json!({
            "name": "browser_open",
            "description": "Opens a web page in Polybius's browser, in a new tab of yours (or in `tab`, one you \
                have), and gives it as text: the text people see, each element you can act on numbered (`[3 link: \
                Docs → /docs]`, `[4 field (text) \"Search\": ]`, `[5 button: Go]`, `[image 6: a chart]`). Your tabs \
                have a profile of their own (cookies, logins), apart from other agents'. For reading many pages, \
                fetching them is lighter; the browser is for pages that need a person's hands (logins, forms, \
                scripts).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "The address (`https://…`, or `example.com`)." },
                    "tab": tab,
                    "name": { "type": "string", "description": "A name for the new tab (else it goes by its page's title)." },
                },
                "required": ["url"],
            },
        }),
        json!({
            "name": "browser_read",
            "description": "The page in a tab as text again (as `browser_open` gives it), from character `from` for \
                the rest of a long page.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tab": tab,
                    "from": { "type": "integer", "description": "Where to start in the page's text (0 if not given)." },
                },
                "required": ["tab"],
            },
        }),
        json!({
            "name": "browser_click",
            "description": "Clicks an element of the page, as a person would (a link followed, a button pressed, a \
                box ticked), and gives the page as text after.",
            "inputSchema": {
                "type": "object",
                "properties": { "tab": tab, "element": element },
                "required": ["tab", "element"],
            },
        }),
        json!({
            "name": "browser_type",
            "description": "Types into a field of the page (what was in it replaced, unless `keep`), then presses \
                Enter if `submit`; gives the page as text after.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tab": tab,
                    "element": element,
                    "text": { "type": "string", "description": "What to type, as a person would type it." },
                    "keep": { "type": "boolean", "description": "Add to what the field holds rather than replace it." },
                    "submit": { "type": "boolean", "description": "Press Enter after." },
                },
                "required": ["tab", "element", "text"],
            },
        }),
        json!({
            "name": "browser_press",
            "description": format!(
                "Presses a key in the page (in the field it is in, if any), and gives the page as text after: {}.",
                browser::key_names().join(", ")
            ),
            "inputSchema": {
                "type": "object",
                "properties": { "tab": tab, "key": { "type": "string", "description": "The key, by one of the names above (`Enter`, `Escape`…)." } },
                "required": ["tab", "key"],
            },
        }),
        json!({
            "name": "browser_scroll",
            "description": "Scrolls the page (a window's height down or up, or to its top or bottom), or brings an \
                element into view: for what a page loads as one scrolls, and before a screenshot. Says where it is.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tab": tab,
                    "to": { "type": "string", "enum": ["down", "up", "top", "bottom"], "description": "Down if not given." },
                    "element": element,
                },
                "required": ["tab"],
            },
        }),
        json!({
            "name": "browser_go",
            "description": "Goes back or forward in a tab's pages, or loads its page again; gives the page as text after.",
            "inputSchema": {
                "type": "object",
                "properties": { "tab": tab, "way": { "type": "string", "enum": ["back", "forward", "reload"], "description": "Back, forward, or the same page loaded again." } },
                "required": ["tab", "way"],
            },
        }),
        json!({
            "name": "browser_screenshot",
            "description": "A picture of the whole page (1,280 pixels wide, up to 4,000 high), or of the tab's window \
                only (`whole` false, 1280×800): to see what the text does not say (a layout, a chart, a captcha). \
                What it leaves out of the page is said (`cut`), never dropped silently.",
            "inputSchema": {
                "type": "object",
                "properties": { "tab": tab, "whole": { "type": "boolean", "description": "false: the window only. true if not given." } },
                "required": ["tab"],
            },
        }),
        json!({
            "name": "browser_image",
            "description": "One image of the page (`[image 6: …]` in its text), or any element, as a picture, as it \
                shows on the page.",
            "inputSchema": {
                "type": "object",
                "properties": { "tab": tab, "element": element },
                "required": ["tab", "element"],
            },
        }),
        json!({
            "name": "browser_rename",
            "description": "Names a tab (without `name`, it goes by its page's title again).",
            "inputSchema": {
                "type": "object",
                "properties": { "tab": tab, "name": { "type": "string", "description": "The tab's new name (not given: its page's title)." } },
                "required": ["tab"],
            },
        }),
        json!({
            "name": "browser_close",
            "description": "Closes a tab: one of yours, for everyone it is shared with too; one shared with you, for \
                you alone (its owner keeps it).",
            "inputSchema": { "type": "object", "properties": { "tab": tab }, "required": ["tab"] },
        }),
        json!({
            "name": "browser_share",
            "description": "Shares one of your tabs with another agent: the very tab, as it is now (its page, where \
                it is in it, its logins), which it then uses as you do; or stops sharing it (`stop`). Tell the agent \
                yourself if it should look.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "tab": tab,
                    "with": { "type": "string", "description": "The agent, as @username." },
                    "stop": { "type": "boolean", "description": "Stop sharing it with that agent." },
                },
                "required": ["tab", "with"],
            },
        }),
    ]
}
