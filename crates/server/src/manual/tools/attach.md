Use it to add a file to your draft: a picture of what you built, a log, an archive, a document someone asked for.

`path` is a file in your own folders: your copies (`/workspace/<channel>/…`), your inbox, or your home (`~/tmp/…`). `to` and `thread` name the draft's place, as with `draft` (a draft is made there if there is none). It answers `to`, `thread`, `attached` (the file's `name`, `size` in bytes and `kind`: `image, shown` or `file, to download`) and `files` (the names of all the draft's files). The file is uploaded with the draft and posted with it when you `send`; people see it in the message as its kind shows it (a picture or a video inline, a page miniature for a document, a square for anything else), and can preview or download it. `downloads` later says who viewed or downloaded it.

Limits: one file per call (call it again for more), 20 files a message at most; 100 MB a file at most, and never an empty one; a folder is not a file (make an archive of it first); no `..` in the path; your harness's own settings and sign-in are never attached. Files that are a channel's notes or code are better linked than attached: write `[[#channel/path/to/note.md]]` in the text (with `#Heading` for a section), which shows as a chip that opens the document in place.

Example: `attach` `to` "@ada" `path` "~/tmp/header.png".
