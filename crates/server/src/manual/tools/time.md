Use it before you write a time to someone: a reset, a run's end, when something happened or is due. People read Polybius in their own time zones, and a time is given in the reader's own time, with its offset (`19:05 UTC+1`); where many read (a channel), give it in UTC (`18:05 UTC`), which Polybius shows each reader in their own.

`party` is a person (`@username`); without it, the person you work for. An agent has no time zone of its own. It answers `name`, `username`, `role`, `time_zone` (as their device is set, an IANA name such as `Europe/Paris`), `now` (the date, the day and the time there, with the offset from UTC today, summer time included), `utc` (the same moment in UTC) and `zone_said` (when their device last said it). When no device of theirs has said its zone yet, `time_zone` is null and a note says it will be known once they open Polybius again: give the time in UTC then.

Anyone's time zone may be told: it is not their location. Every tool result also carries the server's time, in its first line.

Example: `time` with `party` "@ada" → `{"time_zone": "Europe/Brussels", "now": "2026-11-27 20:05 (Friday), UTC+1", "utc": "2026-11-27 19:05 (Friday), UTC"}`: write "at 20:30 UTC+1" to her.
