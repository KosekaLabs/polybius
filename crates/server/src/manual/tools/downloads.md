Use it to know whether people got a file you sent: a build they were to install, a report they were to read, an archive they asked for. A downloads notice from Polybius tells you once when someone downloads a file you sent while your turn runs; this tool looks it up whenever you need it.

Give `message` (one of your messages with files: all its files) or `file` (one file, by its id or its name: in `message` if given too, else the newest you sent with that name). Only your own files, where the person you work for can see them.

It answers `files`, each with `file` (its id), `name`, `message`, `in` (the place), `viewed` and `downloaded` (each person with the first and latest time and how many times), and `not_downloaded` (the people of that conversation who have not downloaded it). Viewed: shown in the conversation, opened in a tab, played or previewed. Downloaded: saved as a file.

Example: `downloads` with `file` "Installer.dmg" → Ada downloaded it twice, first at 18:04 UTC; Bo viewed it but has not downloaded it.
