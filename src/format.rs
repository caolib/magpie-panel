//! Compact value formatting for Magpie request tables.

/// Compact token count for a table cell.
pub fn tokens_compact(n: i64) -> String {
    if n <= 0 {
        return BLANK.into();
    }
    let f = n as f64;
    if f >= 1_000_000.0 {
        format!("{:.2}M", f / 1_000_000.0)
    } else if f >= 1000.0 {
        format!("{:.1}k", f / 1000.0)
    } else {
        n.to_string()
    }
}

/// What a missing value draws: nothing at all. Named so every call site
/// agrees and the emptiness reads as deliberate rather than an oversight.
pub const BLANK: &str = "";

/// Billed cost, e.g. `$0.1388`. Amounts under a dollar keep four places: two
/// would turn `$0.1388` and `$0.1289` into the same `$0.14` / `$0.13`.
pub fn cost(value: f64) -> String {
    if value >= 1.0 {
        format!("${value:.2}")
    } else {
        format!("${value:.4}")
    }
}

/// Time to first token, e.g. `456.5s`. It keeps `-` when the total is known
/// but this half is not, so the split column still says which reading is
/// missing; both missing is blank.
pub fn first_token(total_ms: Option<i64>, first_ms: Option<i64>) -> Option<String> {
    latency_half(first_ms, total_ms)
}

/// Total latency, e.g. `789s`. Missing and blank follow `first_token`.
pub fn total_latency(total_ms: Option<i64>, first_ms: Option<i64>) -> Option<String> {
    latency_half(total_ms, first_ms)
}

/// One side of the latency pair: its own reading, or `-` while the other
/// side exists. Neither side means the request recorded no timing at all.
fn latency_half(value: Option<i64>, other: Option<i64>) -> Option<String> {
    let value = value.filter(|ms| *ms > 0).map(seconds);
    let other = other.filter(|ms| *ms > 0);
    match (value, other) {
        (Some(value), _) => Some(value),
        (None, Some(_)) => Some(UNKNOWN.to_string()),
        (None, None) => None,
    }
}

/// Stands in for a latency half the gateway did not report.
const UNKNOWN: &str = "-";

/// One reading of the latency bracket, always in seconds: `4.5s`, `789s`.
/// Minutes and hours would need a second unit to stay precise, and comparing
/// raw seconds is easier than converting `13m·09s` back in your head. The
/// tenth only matters for short waits, so past ten seconds it is dropped.
fn seconds(ms: i64) -> String {
    // Round to the displayed precision before choosing the form, so `9.96` reads
    // `10s` rather than a `10.0s` whose neighbour is `10s`.
    let secs = (ms as f64 / 100.0).round() / 10.0;
    if secs < 10.0 {
        format!("{secs:.1}s")
    } else {
        format!("{}s", secs.round() as i64)
    }
}

/// Relative age such as `30s` / `2m` / `1h` / `3d`, falling back to an
/// absolute clock reading beyond a week.
///
/// Recent requests are what the panel is for, so the first minutes are shown in
/// seconds and anything older than a week shows the wall clock.
pub fn relative_time(iso: Option<&str>, now: i64) -> String {
    let Some(then) = iso.and_then(crate::time::parse_unix) else {
        return BLANK.into();
    };
    let delta = now - then;
    if delta < 0 {
        // Clock skew: the gateway's clock is briefly ahead of ours, which shows
        // up on brand-new (often still-processing) requests. Treat the instant
        // as just now instead of jumping to a wall-clock reading.
        return "0s".into();
    }
    let clock = local_clock(iso);
    match delta {
        0..=59 => format!("{delta}s"),
        60..=3599 => format!("{}m", delta / 60),
        3600..=86_399 => format!("{}h", delta / 3600),
        _ if delta < 7 * 86_400 => format!("{}d", delta / 86_400),
        _ => clock,
    }
}

/// `HH:MM:SS` in local time, derived from the wire's RFC3339 instant.
pub fn local_clock(iso: Option<&str>) -> String {
    // Parse the instant first: interpreting offset date/time components as UTC
    // would apply the timezone shift twice.
    let local = iso
        .and_then(crate::time::parse_unix)
        .and_then(crate::time::local_parts);
    match local {
        Some(p) => format!("{:02}:{:02}:{:02}", p.hour, p.minute, p.second),
        None => BLANK.into(),
    }
}

#[cfg(test)]
#[path = "tests/format.rs"]
mod tests;
