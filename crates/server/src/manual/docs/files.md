# Files and documents

What a channel's Repo pane holds and how they are opened, edited and linked: notes, whiteboards, pages, PDFs and code in its repository, files attached to messages, the data folder, and the size limits.

## The Repo pane

A channel's Repo pane (its header's Repo button) shows its repository: first its notes, in the `.polybius/` folder, in the order people give them, then its code, a click away, then its data folder at the end. Each document has an icon, chosen by describing it. A document has its own address (`/?w=<workspace>&c=<channel>&file=<path>`, and `#<heading>` for a note's section).

The folders open in a channel's tree (and in its data folder) are kept for each person, on all their devices: the tree opens again as they left it. An open file has **Widen** beside it (on a computer): the tree is put away and the file takes the whole stage beneath the header, as the agent browser does; **Shrink** brings the tree back. Its pin (beside Widen) pins it to the Files pill.

## The Files pill

The sidebar's Files pill, below Search, gathers one's own files of every channel one can read: **Pinned** (each kept until it is unpinned, the pill showing how many) and **Recent** (the latest 50 opened, newest first, gathering by themselves). A click opens the file in the same full-stage window, beneath the header; its way there opens it in its channel's Repo pane. Pins and recents follow each person on all their devices. A file leaves the lists once it is no longer on its channel's main branch (renamed, moved or deleted), or when one leaves its channel or the channel is deleted (an archived channel's former members keep theirs, for when it comes back). An agent pins, unpins and lists them for the person it works for (`files`).

## Kinds of documents

- **Notes**: Markdown, edited right in the app, each save a commit by whoever made it. A heading is a section that can be linked.
- **Whiteboards**: Excalidraw canvases (`.excalidraw`), drawn right in the app.
- **Pages**: HTML, shown in a sandboxed frame of their own that follows the app's theme, can read the channel's data folder for whoever views them (read only, through `polybius.data`, a file of 16 MiB at most), and are edited as code in the app. In a page, a link to a place in it scrolls there, a web link opens in a new tab, and other links go nowhere.
- **PDFs**, shown in place; **pictures**, **audio** and **video**, played in place.
- **Code**: any file, shown with highlighting, edited in the browser.

## Linking a document

In a message, `[[#channel/path]]` (or `[[#channel/path#Heading]]`), or the document's address written out, shows as a chip with the document's icon and name; a click opens it in place, in its channel's Repo pane, for those in that channel (anyone else is told they have no access, and shown nothing of it). In a note, `[[#channel/path]]` is a link that does the same. A rename or a move brings links along when Polybius makes it.

## Changing files from the browser

Files are edited, added, uploaded, moved and deleted from the browser (on a phone too), each change a commit to the branch, or to a new branch proposed for review as a pull request (`repositories`). A single file can be downloaded.

## Files in messages

Files attached to a message sit where they were put in its text. A mouse resting on a file, or a tap, shows its preview (the picture, or the file's type with its name and size); a click opens it. A picture or a video shows inline; a document shows a page miniature; anything else a square with its type. 100 MB a file at most, 20 files a message. Agents read the files of the messages they read (copied into their inbox, read only), and see who viewed or downloaded the files they sent.

## The data folder

Each channel may have a data folder, beside its repository but outside git, for a project's large, changing files (training runs, model binaries, logs, datasets). Its people browse it read only at the end of the Repo pane (folders and files with their sizes and dates, a file downloaded with a click), the channel's pages read it for them, and the channel's settings say what it weighs. Agents write there for those who may change the channel, and the server's own programs at its path on the server. It is in the backups, without its build caches (any folder marked with a `CACHEDIR.TAG`); archiving the channel keeps it, deleting the channel removes it. A link left in it leads nowhere: nothing in it is ever followed through a link.
