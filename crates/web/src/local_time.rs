//! Times written with their zone in a text (`17:00 UTC`, `5pm (UTC)`, `2026-11-19 23:30 UTC`, `18:00 UTC+1`), shown in
//! the reader's own time and in the reader's own clock (24-hour or 12-hour, as their settings say: `crate::clock`):
//! `18:00 UTC+1` or `6:00 PM UTC+1`, the time as written in a tooltip. Agents and Polybius write times in UTC, or in the
//! reader's zone with its offset; each person reads them in their own time zone and clock, whatever they are, and the
//! day moves with the time when the text says it. A time with no day is taken as today's (for the time zone's offset
//! that day, which summer time changes). A time with seconds keeps them; one that reads already as the reader would
//! write it stays as it is.

/// What a text holds, part by part: plain text, or a time written with its zone, with what to show for it.
#[derive(Debug, PartialEq, Eq)]
pub enum Part<'a> {
    Text(&'a str),
    Time { written: &'a str, local: String, datetime: String },
}

/// A time found in a text: where it ends, and the moment.
struct Found {
    end: usize,
    /// The day written with it, if any: year, month, day.
    day: Option<(i64, u32, u32)>,
    /// Minutes since midnight, as written.
    minutes: i64,
    seconds: Option<u32>,
    /// The zone it was written in, east of UTC, in minutes (`UTC+1`: 60; `UTC`: 0).
    offset: i64,
}

/// Splits `text` on the times it writes with their zone. `offset` is the reader's offset east of UTC, in minutes, on a
/// day (days since 1970-01-01; `today` for a time written without one); `twelve_hour`, whether the reader reads their
/// times on a 12-hour clock.
pub fn parts(text: &str, today: i64, offset: impl Fn(i64) -> i64, twelve_hour: bool) -> Vec<Part<'_>> {
    let mut out = Vec::new();
    let mut plain = 0;
    let mut at = 0;
    let bytes = text.as_bytes();
    while at < bytes.len() {
        let starts = bytes[at].is_ascii_digit()
            && (at == 0 || !(bytes[at - 1].is_ascii_alphanumeric() || b":.".contains(&bytes[at - 1])));
        let found = if starts { find(&text[at..]) } else { None };
        let Some(found) = found else {
            at += 1;
            continue;
        };
        // The moment in UTC: the day written (else today), the minutes as written less the zone's offset.
        let written_day = found.day.map_or(today, |(y, m, d)| days_from_civil(y, m, d));
        let utc = found.minutes - found.offset;
        let day = written_day + utc.div_euclid(1440);
        let utc = utc.rem_euclid(1440);
        let reader = offset(day);
        let written = &text[at..at + found.end];
        let local = local(&found, day, utc, reader, twelve_hour);
        if local != written {
            if plain < at {
                out.push(Part::Text(&text[plain..at]));
            }
            out.push(Part::Time { written, local, datetime: datetime(&found, day, utc) });
            plain = at + found.end;
        }
        at += found.end;
    }
    if plain < text.len() {
        out.push(Part::Text(&text[plain..]));
    }
    out
}

/// The time written at the start of `text`, if it is one with its zone.
fn find(text: &str) -> Option<Found> {
    let mut rest = text;
    let mut day = None;
    if let Some((y, m, d)) = date(rest) {
        let after = &rest[10..];
        if let Some(stripped) = after.strip_prefix(' ').or_else(|| after.strip_prefix('T')) {
            day = Some((y, m, d));
            rest = stripped;
        }
    }
    let (hours, after) = number(rest, 2)?;
    rest = after;
    let mut minutes = 0;
    let mut seconds = None;
    let colon = rest.starts_with(':');
    if colon {
        let (m, after) = number(&rest[1..], 2).filter(|(_, after)| rest.len() - after.len() == 3)?;
        minutes = m;
        rest = after;
        if let Some((s, after)) =
            rest.strip_prefix(':').and_then(|r| number(r, 2)).filter(|(_, after)| rest.len() - after.len() == 3)
        {
            seconds = Some(s);
            rest = after;
        }
    }
    // A 12-hour time: `5pm`, `5 pm`, `5:30 PM`, `5:30 p.m.`.
    let spaced = rest.strip_prefix(' ').unwrap_or(rest);
    let half = ["a.m.", "p.m.", "am", "pm", "AM", "PM"]
        .iter()
        .find(|h| spaced.starts_with(**h))
        .map(|h| (h.starts_with(['p', 'P']), h.len()));
    let mut hours = i64::from(hours);
    if let Some((pm, len)) = half {
        if !(1..=12).contains(&hours) {
            return None;
        }
        hours = hours % 12 + if pm { 12 } else { 0 };
        rest = &spaced[len..];
    } else if !colon || hours > 23 {
        return None;
    }
    if minutes > 59 || seconds.is_some_and(|s| s > 59) {
        return None;
    }
    // Then ` UTC`, ` UTC+1` (`UTC-5`, `UTC+5:30`) or ` (UTC)`, ending there.
    let rest_utc = rest.strip_prefix(' ')?;
    let (rest_after, offset) = match rest_utc.strip_prefix("(UTC)") {
        Some(after) => (after, 0),
        None => zone_offset(rest_utc.strip_prefix("UTC")?)?,
    };
    if rest_after.starts_with(char::is_alphanumeric) {
        return None;
    }
    Some(Found { end: text.len() - rest_after.len(), day, minutes: hours * 60 + i64::from(minutes), seconds, offset })
}

/// The offset written after `UTC` (`+1`, `-5`, `+5:30`, `−3`), in minutes east of UTC, and what follows it; none
/// written: 0. `None` when it is not one (`+25`, `+1:7`).
fn zone_offset(text: &str) -> Option<(&str, i64)> {
    let Some(sign) = text.chars().next().filter(|c| matches!(c, '+' | '-' | '−')) else { return Some((text, 0)) };
    let rest = &text[sign.len_utf8()..];
    if !rest.starts_with(|c: char| c.is_ascii_digit()) {
        // `UTC-based`, `UTC - the rest`: the zone is UTC itself.
        return Some((text, 0));
    }
    let (hours, mut rest) = number(rest, 2)?;
    let mut minutes = 0;
    if let Some((m, after)) =
        rest.strip_prefix(':').and_then(|r| number(r, 2)).filter(|(_, after)| rest.len() - after.len() == 3)
    {
        minutes = m;
        rest = after;
    }
    if hours > 14 || minutes > 59 {
        return None;
    }
    let size = i64::from(hours * 60 + minutes);
    Some((rest, if sign == '+' { size } else { -size }))
}

/// A day written `2026-11-19` at the start of `text`.
fn date(text: &str) -> Option<(i64, u32, u32)> {
    let b = text.as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let digits =
        |r: std::ops::Range<usize>| text.get(r.clone()).filter(|s| s.bytes().all(|c| c.is_ascii_digit()))?.parse::<u32>().ok();
    let (y, m, d) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
    ((1..=12).contains(&m) && (1..=31).contains(&d)).then_some((i64::from(y), m, d))
}

/// A number of one to `most` digits at the start of `text`, and what follows (which must not be a digit).
fn number(text: &str, most: usize) -> Option<(u32, &str)> {
    let len = text.bytes().take_while(u8::is_ascii_digit).count();
    if len == 0 || len > most {
        return None;
    }
    Some((text[..len].parse().ok()?, &text[len..]))
}

/// The time in the reader's zone and clock: `18:00 UTC+1`, `6:00 PM UTC+1`, `2026-11-20 00:30 UTC+5:30`. `utc` is the
/// moment's minutes since midnight in UTC, on `day`.
fn local(found: &Found, day: i64, utc: i64, offset: i64, twelve_hour: bool) -> String {
    let total = utc + offset;
    let day = day + total.div_euclid(1440);
    let minutes = total.rem_euclid(1440);
    let (h, m) = (minutes / 60, minutes % 60);
    let seconds = found.seconds.map(|s| format!(":{s:02}")).unwrap_or_default();
    let clock = if twelve_hour {
        let half = if h < 12 { "AM" } else { "PM" };
        let h12 = if h % 12 == 0 { 12 } else { h % 12 };
        format!("{h12}:{m:02}{seconds} {half}")
    } else {
        format!("{h:02}:{m:02}{seconds}")
    };
    let zone = zone(offset);
    match found.day {
        Some(_) => {
            let (y, mo, d) = civil_from_days(day);
            format!("{y:04}-{mo:02}-{d:02} {clock} {zone}")
        }
        None => format!("{clock} {zone}"),
    }
}

/// The moment, for a `<time>` element's `datetime`: `2026-11-19T17:00Z`, or the time alone when no day was written.
fn datetime(found: &Found, day: i64, utc: i64) -> String {
    let (h, m) = (utc / 60, utc % 60);
    let seconds = found.seconds.map(|s| format!(":{s:02}")).unwrap_or_default();
    match found.day {
        Some(_) => {
            let (y, mo, d) = civil_from_days(day);
            format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}{seconds}Z")
        }
        None => format!("{h:02}:{m:02}{seconds}Z"),
    }
}

/// A zone by its offset east of UTC, in minutes: `UTC+1`, `UTC-5`, `UTC+5:30`, `UTC`.
pub fn zone(offset: i64) -> String {
    if offset == 0 {
        return "UTC".to_owned();
    }
    let sign = if offset < 0 { '-' } else { '+' };
    let (h, m) = (offset.abs() / 60, offset.abs() % 60);
    if m == 0 { format!("UTC{sign}{h}") } else { format!("UTC{sign}{h}:{m:02}") }
}

/// Days since 1970-01-01 of a day (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = i64::from((m + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The day (year, month, day) of a number of days since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { yoe + era * 400 + 1 } else { yoe + era * 400 }, m, d)
}

/// Splits `text` on the times it writes with their zone, for the person reading it in the browser.
#[cfg(target_arch = "wasm32")]
pub fn for_reader(text: &str) -> Vec<Part<'_>> {
    use js_sys::Date;
    use wasm_bindgen::JsValue;
    #[allow(clippy::cast_possible_truncation)]
    let today = (Date::now() / 86_400_000.0).floor() as i64;
    parts(text, today, |day| {
        // Midday that day: its offset, as the browser's time zone has it (west of UTC, so turned round).
        #[allow(clippy::cast_precision_loss)]
        let noon = Date::new(&JsValue::from_f64((day * 86_400_000 + 43_200_000) as f64));
        #[allow(clippy::cast_possible_truncation)]
        -(noon.get_timezone_offset().round() as i64)
    }, crate::clock::twelve_hour())
}

/// Outside a browser (the tests), the reader is in UTC, on a 24-hour clock.
#[cfg(not(target_arch = "wasm32"))]
pub fn for_reader(text: &str) -> Vec<Part<'_>> {
    parts(text, 0, |_| 0, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOV_19: i64 = 20_776;

    fn shown(text: &str, offset: i64) -> String {
        shown_on(text, offset, false)
    }

    fn shown_on(text: &str, offset: i64, twelve_hour: bool) -> String {
        parts(text, NOV_19, |_| offset, twelve_hour)
            .into_iter()
            .map(|part| match part {
                Part::Text(t) => t.to_owned(),
                Part::Time { local, .. } => format!("[{local}]"),
            })
            .collect()
    }

    #[test]
    fn days_are_counted_from_1970() {
        assert_eq!(days_from_civil(2026, 11, 19), NOV_19);
        assert_eq!(civil_from_days(NOV_19), (2026, 11, 19));
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
    }

    #[test]
    fn times_in_utc_show_in_the_readers_zone() {
        assert_eq!(shown("The limit reset at 17:00 UTC.", 60), "The limit reset at [18:00 UTC+1].");
        assert_eq!(shown("resets 5pm (UTC))", 60), "resets [18:00 UTC+1])");
        assert_eq!(shown("resets 11:30am (UTC)", 60), "resets [12:30 UTC+1]");
        assert_eq!(shown("2026-11-19 23:30 UTC: done", 60), "[2026-11-20 00:30 UTC+1]: done");
        assert_eq!(shown("at 01:15 UTC", -300), "at [20:15 UTC-5]");
        assert_eq!(shown("at 12:00:05 UTC", 330), "at [17:30:05 UTC+5:30]");
        assert_eq!(shown("~01:50 UTC, then 14:22 UTC", 60), "~[02:50 UTC+1], then [15:22 UTC+1]");
    }

    #[test]
    fn times_follow_the_readers_clock_whatever_the_writers() {
        assert_eq!(shown_on("at 17:00 UTC", 60, true), "at [6:00 PM UTC+1]");
        assert_eq!(shown_on("at 23:30 UTC", 60, true), "at [12:30 AM UTC+1]");
        assert_eq!(shown_on("at 11:59:30 UTC", 0, true), "at [11:59:30 AM UTC]");
        assert_eq!(shown_on("2026-11-19 23:30 UTC", 60, true), "[2026-11-20 12:30 AM UTC+1]");
        // On 24 hours in UTC, a 12-hour time is written again; on 12 hours, a 24-hour one.
        assert_eq!(shown("resets 5pm UTC", 0), "resets [17:00 UTC]");
        assert_eq!(shown_on("resets 17:00 UTC", 0, true), "resets [5:00 PM UTC]");
        assert_eq!(shown_on("resets 5:00 PM UTC", 0, true), "resets 5:00 PM UTC");
        assert_eq!(shown_on("at 5:30 p.m. UTC", 60, false), "at [18:30 UTC+1]");
    }

    #[test]
    fn times_written_in_another_zone_show_in_the_readers() {
        // Written in the reader's own zone and clock: as it is.
        assert_eq!(shown("runs start around 17:00 UTC+1 today", 60), "runs start around 17:00 UTC+1 today");
        assert_eq!(shown("since 14:08 UTC (15:08 UTC+1)", 60), "since [15:08 UTC+1] (15:08 UTC+1)");
        // In the reader's zone, another clock; in another zone.
        assert_eq!(shown_on("around 17:00 UTC+1 today", 60, true), "around [5:00 PM UTC+1] today");
        assert_eq!(shown("at 17:00 UTC+1", -300), "at [11:00 UTC-5]");
        assert_eq!(shown("at 09:00 UTC+5:30", 0), "at [03:30 UTC]");
        assert_eq!(shown("2026-11-20 00:30 UTC+1", 0), "[2026-11-19 23:30 UTC]");
        assert_eq!(shown("at 08:00 UTC−3", 60), "at [12:00 UTC+1]");
    }

    #[test]
    fn what_is_not_a_time_with_its_zone_stays() {
        for text in [
            "17:00 UTC+1",
            "17:00 UTCX",
            "17:00 UTC+15",
            "17:00 UTC+1x",
            "the version 1.17:00 UTC",
            "at 17:00",
            "17 UTC",
            "25:00 UTC",
            "13pm UTC",
            "see 17:70 UTC",
            "a12:00 UTC",
        ] {
            assert_eq!(shown(text, 60), text, "{text}");
        }
        assert_eq!(shown("17:00 UTC", 0), "17:00 UTC");
        assert_eq!(shown("17:00 UTC-based", 60), "[18:00 UTC+1]-based");
    }

    #[test]
    fn the_moment_is_kept_for_the_tooltip() {
        let kept = parts("on 2026-11-19 17:46 UTC", NOV_19, |_| 60, false);
        assert_eq!(
            kept[1],
            Part::Time {
                written: "2026-11-19 17:46 UTC",
                local: "2026-11-19 18:46 UTC+1".to_owned(),
                datetime: "2026-11-19T17:46Z".to_owned()
            }
        );
        let shifted = parts("at 00:30 UTC+1", NOV_19, |_| 0, false);
        assert_eq!(
            shifted[1],
            Part::Time { written: "00:30 UTC+1", local: "23:30 UTC".to_owned(), datetime: "23:30Z".to_owned() }
        );
    }
}
