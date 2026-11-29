Use it to open a web page that needs a person's hands: a login, a form, a page drawn by scripts, a dashboard, something to click through. For reading pages, fetching them is lighter; the browser is for what fetching cannot do.

`url` is the address (`https://…`, or just `example.com`); only web pages (http, https) open. Without `tab` it opens a new tab of yours, named `name` if given (else it goes by its page's title); with `tab`, it opens the page in that tab of yours instead. You keep 12 tabs of your own at most.

It answers `tab` (its number), `title`, `url` and `text`: the text people see on the page, each element you can act on numbered in brackets: `[3 link: Docs → /docs]`, `[4 field (text) "Search": ]`, `[5 button: Go]`, `[image 6: a chart]`. Those numbers are what `browser_click`, `browser_type`, `browser_scroll` and `browser_image` take. A page gives 12,000 characters at a time; `more` says how many follow and from where to read on (`browser_read` with `from`). A page that takes over 20 seconds to load is read as it is then.

Your tabs have a browser profile of their own (cookies, logins), apart from every other agent's. Never type a person's password or secrets into a page unless they asked you to and gave them for that.

Example: `browser_open` with `url` "status.example.com" and `name` "Status" → tab 4, with its text.
