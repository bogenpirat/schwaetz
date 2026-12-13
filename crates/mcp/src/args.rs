//! Reading tool arguments: typed getters that check against the tool's declared parameters,
//! and the time formats tools accept.

use crate::catalog::{Kind, Tool};
use schwaetz_core::time;
use serde_json::{Map, Value};

pub struct Args<'a> {
    tool: &'static Tool,
    map: &'a Map<String, Value>,
}

impl<'a> Args<'a> {
    /// Rejects arguments the tool does not take and missing required ones.
    pub fn new(tool: &'static Tool, map: &'a Map<String, Value>) -> Result<Args<'a>, String> {
        if let Some(k) = map.keys().find(|k| tool.param(k).is_none()) {
            let known: Vec<&str> = tool.params.iter().map(|p| p.name).collect();
            return Err(if known.is_empty() {
                format!("{} takes no arguments (got \"{k}\").", tool.name)
            } else {
                format!("Unknown argument \"{k}\". {} takes: {}.", tool.name, known.join(", "))
            });
        }
        for p in tool.params.iter().filter(|p| p.required) {
            let missing = match map.get(p.name) {
                None | Some(Value::Null) => true,
                Some(Value::String(s)) => s.trim().is_empty(),
                _ => false,
            };
            if missing {
                return Err(format!("\"{}\" is required.", p.name));
            }
        }
        Ok(Args { tool, map })
    }

    fn get(&self, name: &str) -> Option<&'a Value> {
        debug_assert!(self.tool.param(name).is_some(), "{} has no parameter {name}", self.tool.name);
        self.map.get(name).filter(|v| !v.is_null())
    }

    /// A string argument; empty strings count as absent.
    pub fn str(&self, name: &str) -> Result<Option<&'a str>, String> {
        match self.get(name) {
            None => Ok(None),
            Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.as_str())),
            Some(_) => Err(format!("\"{name}\" must be a string.")),
        }
    }

    /// A string argument as given (only absent when missing), for message text.
    pub fn text(&self, name: &str) -> Result<Option<&'a str>, String> {
        match self.get(name) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.as_str())),
            Some(_) => Err(format!("\"{name}\" must be a string.")),
        }
    }

    pub fn req_str(&self, name: &str) -> Result<&'a str, String> {
        self.str(name)?.ok_or_else(|| format!("\"{name}\" is required."))
    }

    /// An integer argument, its default when absent; out-of-range values are clamped.
    pub fn int(&self, name: &str) -> Result<i64, String> {
        let Some(Kind::Int { min, max, default }) = self.tool.param(name).map(|p| p.kind) else {
            unreachable!("{name} is not an integer parameter")
        };
        let v = match self.get(name) {
            None => return Ok(default),
            Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
            Some(Value::String(s)) => s.trim().parse().ok(),
            Some(_) => None,
        };
        v.map(|v| v.clamp(min, max)).ok_or_else(|| format!("\"{name}\" must be a whole number."))
    }

    pub fn bool(&self, name: &str) -> Result<bool, String> {
        let Some(Kind::Bool { default }) = self.tool.param(name).map(|p| p.kind) else {
            unreachable!("{name} is not a boolean parameter")
        };
        match self.get(name) {
            None => Ok(default),
            Some(Value::Bool(b)) => Ok(*b),
            Some(Value::String(s)) if s.eq_ignore_ascii_case("true") => Ok(true),
            Some(Value::String(s)) if s.eq_ignore_ascii_case("false") => Ok(false),
            Some(_) => Err(format!("\"{name}\" must be true or false.")),
        }
    }

    /// A point in time as Unix ms (see [`parse_time`]).
    pub fn time(&self, name: &str, now: i64) -> Result<Option<i64>, String> {
        let parsed = match self.get(name) {
            None => return Ok(None),
            Some(Value::Number(n)) => n.as_i64().map(from_number),
            Some(Value::String(s)) if s.trim().is_empty() => return Ok(None),
            Some(Value::String(s)) => parse_time(s, now),
            Some(_) => None,
        };
        parsed.map(Some).ok_or_else(|| {
            format!(
                "\"{name}\" is not a time I understand. Use ISO 8601 (2026-12-13T14:30), Unix milliseconds, or a relative time such as \"90m\" or \"2d\" (ago)."
            )
        })
    }
}

/// Numbers below 10^11 are Unix seconds (that is before 1973 in milliseconds), others milliseconds.
fn from_number(n: i64) -> i64 {
    if n.unsigned_abs() < 100_000_000_000 { n * 1000 } else { n }
}

/// Parses `now`, Unix seconds or milliseconds, a relative time ago (`45s`, `90m`, `2h`, `3d`,
/// `1w`, optionally followed by "ago"), or ISO 8601 (`2026-12-13`, `2026-12-13T14:30`,
/// `2026-12-13 14:30:05.250`, with `Z` or `+01:00`; local time without one).
pub fn parse_time(s: &str, now: i64) -> Option<i64> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("now") {
        return Some(now);
    }
    if let Ok(n) = s.parse::<i64>() {
        return Some(from_number(n));
    }
    let rel = s.strip_suffix("ago").unwrap_or(s).trim();
    let split = rel.find(|c: char| !c.is_ascii_digit()).unwrap_or(rel.len());
    if split > 0
        && let Ok(n) = rel[..split].parse::<i64>()
    {
        let unit = match rel[split..].trim() {
            "s" | "sec" | "secs" | "second" | "seconds" => 1_000,
            "m" | "min" | "mins" | "minute" | "minutes" => 60_000,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3_600_000,
            "d" | "day" | "days" => 86_400_000,
            "w" | "week" | "weeks" => 604_800_000,
            _ => 0,
        };
        if unit > 0 {
            return n.checked_mul(unit).and_then(|ago| now.checked_sub(ago));
        }
    }
    parse_iso(s)
}

fn parse_iso(s: &str) -> Option<i64> {
    let num =
        |t: &str| -> Option<i64> { (!t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())).then(|| t.parse().ok())? };
    let (date, rest) = match s.find(['T', 't', ' ']) {
        Some(i) => (&s[..i], &s[i + 1..]),
        None => (s, ""),
    };
    let mut d = date.split('-');
    let (y, m, day) = (num(d.next()?)?, num(d.next()?)?, num(d.next()?)?);
    if d.next().is_some() || !(1..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    // Time of day, then an optional zone: Z or ±HH[:MM].
    let (clock, zone) = match rest.find(['Z', 'z', '+', '-']) {
        Some(i) => (&rest[..i], Some(&rest[i..])),
        None => (rest, None),
    };
    let mut ms = 0i64;
    if !clock.is_empty() {
        let (hms, frac) = clock.split_once('.').unwrap_or((clock, ""));
        let mut p = hms.split(':');
        let h = num(p.next()?)?;
        let mi = num(p.next()?)?;
        let sec = p.next().map(num).unwrap_or(Some(0))?;
        if p.next().is_some() || h > 23 || mi > 59 || sec > 60 {
            return None;
        }
        let frac_ms = if frac.is_empty() { 0 } else { num(&format!("{frac:0<3}")[..3])? };
        ms = ((h * 60 + mi) * 60 + sec) * 1000 + frac_ms;
    }
    let wall = time::days_from_civil(y, m, day) * 86_400_000 + ms;
    let offset = match zone {
        None => {
            // Local time: the offset in effect then (looked up twice to settle across DST changes).
            let guess = wall - time::local_offset_ms(wall);
            return Some(wall - time::local_offset_ms(guess));
        }
        Some(z) if z.eq_ignore_ascii_case("z") => 0,
        Some(z) => {
            let sign = if z.starts_with('-') { -1 } else { 1 };
            let z = &z[1..];
            let (h, mi) = match z.split_once(':') {
                Some((h, mi)) => (num(h)?, num(mi)?),
                None if z.len() == 4 => (num(&z[..2])?, num(&z[2..])?),
                None => (num(z)?, 0),
            };
            sign * (h * 60 + mi) * 60_000
        }
    };
    Some(wall - offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_765_600_000_000;

    #[test]
    fn relative_and_numeric_times() {
        assert_eq!(parse_time("now", NOW), Some(NOW));
        assert_eq!(parse_time("90m", NOW), Some(NOW - 90 * 60_000));
        assert_eq!(parse_time("2 hours ago", NOW), Some(NOW - 7_200_000));
        assert_eq!(parse_time("3d", NOW), Some(NOW - 3 * 86_400_000));
        assert_eq!(parse_time("1700000000", NOW), Some(1_700_000_000_000));
        assert_eq!(parse_time("1700000000123", NOW), Some(1_700_000_000_123));
        assert_eq!(parse_time("5 fortnights", NOW), None);
        assert_eq!(parse_time("yesterday", NOW), None);
        assert_eq!(parse_time("99999999999999999d", NOW), None);
        assert_eq!(parse_time(&i64::MIN.to_string(), NOW), Some(i64::MIN));
    }

    #[test]
    fn iso_times() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z", NOW), Some(0));
        assert_eq!(parse_time("2023-11-14T22:13:20Z", NOW), Some(1_700_000_000_000));
        assert_eq!(parse_time("2023-11-14T23:13:20.5+01:00", NOW), Some(1_700_000_000_500));
        assert_eq!(parse_time("2023-11-14T17:13:20-0500", NOW), Some(1_700_000_000_000));
        assert_eq!(parse_time("2023-11-14 22:13z", NOW), Some(1_700_000_000_000 - 20_000));
        assert_eq!(parse_time("2023-13-01", NOW), None);
        assert_eq!(parse_time("2023-11-14T25:00Z", NOW), None);
        assert_eq!(parse_time("99999999999-01-01", NOW), None);
        // Local time round-trips through the local offset.
        let local = parse_time("2023-11-14T22:13:20", NOW).unwrap();
        assert_eq!(time::iso8601(local)[..19], *"2023-11-14T22:13:20");
        let midnight = parse_time("2023-11-14", NOW).unwrap();
        assert_eq!(time::iso8601(midnight)[..19], *"2023-11-14T00:00:00");
    }
}
