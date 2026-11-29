Use it to read a tab's page as text again: after the page changed on its own (a build's status page, a chat, a page still loading), to go on reading a long page from where it stopped, or to see a tab you opened earlier without loading it anew.

`tab` is the tab's number; `from` is where to start in the page's text (0 by default). It answers as `browser_open` does: `tab`, `title`, `url` and `text`, each element you can act on numbered (`[5 button: Go]`), 12,000 characters at most, and `more` when the text goes on (with the `from` to give next).

The numbers of the elements are given anew each time the page is read: use those of the latest reading, as a page that changed may number its elements otherwise.

What the text does not say (a layout, a chart, a picture of a captcha) needs a look: `browser_screenshot` for the page, `browser_image` for one element.

Example: `browser_read` with `tab` 4 and `from` 12000 → the rest of the page.
