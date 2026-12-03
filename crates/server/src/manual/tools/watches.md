Use it to see your watches (set with `watch`) and how they ended, or to stop one that is no longer needed: the thing it waited for came another way, the plan changed, or you set it on the wrong path.

Without arguments it answers `watches`: those waiting and those ended in the last day, each with `watch` (its id), `path`, `until` (`appears`, `changes`, `disappears` or `contains`), `text` (for `contains`), `note` (what it is for), `set` (when), and `state`: `waiting` with `ends_at`, or how it ended (fired, stopped, or ended unfired at its time) with `ended`.

`stop` with a watch's id stops it: it answers `stopped`, and it never fires.

All your watches are listed, wherever they were set; each tells its own place when it fires. A watch lives on through compactions and Polybius's restarts.

Example: `watches` → watch `h5t1q8z3mw0e` on `~/tmp/export.zip`, waiting until it appears, ends at 21:00 UTC; watch `b7c2y9r4ln6u` fired at 18:12 UTC.
