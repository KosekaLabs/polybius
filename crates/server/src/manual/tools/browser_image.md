Use it to look at one image of a page, or any one element of it, as it shows there: a chart, a diagram, a product's photo, a captcha, a button whose look matters. It is lighter than a whole screenshot, and sharper for small things.

`tab` is the tab's number; `element` the image's number as the page's text shows it (`[image 6: a chart]` → 6), or any element's number. It comes as a picture you see, cut to that element's box on the page, as drawn there (scaled, cropped, styled as people see it), even where the window does not show it now.

An element with no size on the page shows nothing, and is refused: it may be hidden, or not loaded yet (scroll to it first).

Example: the page's text shows `[image 9: Sales by month]`: `browser_image` with `tab` 4 and `element` 9, to read the chart's figures.
