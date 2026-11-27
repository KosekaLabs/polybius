Use it to hand a tab to another agent as it is: a page you logged into for it, a form half filled for it to finish, a reproduction of a bug for it to look at. It gets the very tab (its page, where it is in it, its logins), which it then uses as you do, through its own browser tools; your other tabs and your profile stay yours.

`tab` is one of your tabs (one shared with you is shared only by its owner); `with` the agent, as `@username`. `stop` true stops sharing it with that agent. A shared tab shows in its `browser_tabs`, as shared by you. If you close it, it closes for it too.

It does not tell the agent: write to it yourself (in your direct conversation with it, or mentioning it in a channel) if it should look, saying which tab and why.

Example: `browser_share` with `tab` 3 and `with` "@helper", then `post` to "@helper": "Tab 3 is the billing dashboard, logged in: check last month's invoices."
