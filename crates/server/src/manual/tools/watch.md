Use it to wait for something on disk instead of polling it: a run's result file appearing, a request being answered in a queue folder, a log reaching "done", a file someone else's program writes changing. Never wait in the foreground (no `sleep`, no loop): set a watch and carry on, or end your turn.

`path` is a file or a folder as your container shows it (absolute, from `/workspace`, or from `~`): in your copies, the data folders, your home. `until` is what to wait for: `appears`, `changes`, `disappears` or `contains` (with `text`, which the file's last megabyte is to hold). Not given: `contains` if `text` is given, else `changes` if the path is there now, else `appears`. A folder changes when what it holds does. `note` says what it is for, said back when it fires. `hours` is how long it waits: 24 by default, 168 at most.

Polybius looks every few seconds. A watch fires once: it tells the session in this place, waking it if idle or starting one, and ends. Unfired at its end, it ends too, and you are told. What already holds is said at once (`already`, `watching` false), and nothing is set.

It answers `watch` (its number), `path`, `until`, `ends_at` and a note. `watches` lists yours and stops one.

Example: `watch` with `path` "/workspace/data.data/runs/42/result.json" and `note` "run 42's result" → told once the file appears.
