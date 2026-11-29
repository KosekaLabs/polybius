Use it to see what the page's text cannot say: a layout, a chart, colours, whether something looks right, a picture of a captcha, a page drawn on a canvas. Pictures weigh on your context: read the text first, and look only when you need to.

`tab` is the tab's number. By default it is the whole page, 1,280 pixels wide and up to 4,000 high; what it leaves out of a longer page is said (`cut`), never dropped silently. With `whole` false, only the tab's window as it shows now (1,280 by 800): scroll first (`browser_scroll`) to choose what shows. It comes as a picture you see.

To show it to someone, save what you need and `attach` it to your draft, or let them watch your tab live in Polybius.

Example: someone asks whether their landing page looks broken on a laptop: `browser_open` it, then `browser_screenshot` with `whole` false.
