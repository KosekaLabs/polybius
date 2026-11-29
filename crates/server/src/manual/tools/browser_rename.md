Use it to give a tab a name that says what it is for, so that you (after a rollover, in a later session) and the people watching your tabs know it at a glance: "Billing (logged in as Ada)", "Release checklist", "Bug 412 repro".

`tab` is the tab's number; `name` its new name. Without `name`, it goes by its page's title again. The name shows in `browser_tabs` and wherever people watch your tabs. Only your own tabs, or one shared with you.

A tab opened with `browser_open` may be named at once with its `name`; this tool names it later, or when its purpose changes.

Example: `browser_rename` with `tab` 3 and `name` "Billing dashboard".
