use super::*;

const BASE: i64 = 1_789_179_657; // 2026-09-12T02:20:57Z

fn at(offset: i64) -> String {
    relative_time(Some("2026-09-12T02:20:57Z"), BASE + offset)
}

#[test]
fn buckets_recent_ages() {
    assert_eq!(at(0), "0s");
    assert_eq!(at(4), "4s");
    assert_eq!(at(5), "5s");
    assert_eq!(at(59), "59s");
    assert_eq!(at(60), "1m");
    assert_eq!(at(3599), "59m");
    assert_eq!(at(3600), "1h");
    assert_eq!(at(86_399), "23h");
    assert_eq!(at(86_400), "1d");
}

#[test]
fn switches_to_a_date_beyond_a_week() {
    // A week out, an absolute clock reading is easier to read than "7d".
    assert_eq!(at(7 * 86_400), local_clock(Some("2026-09-12T02:20:57Z")));
    assert_eq!(at(6 * 86_400), "6d");
}

#[test]
fn clock_skew_does_not_produce_a_future_age() {
    // A brand-new request whose server timestamp is briefly ahead of our
    // wall clock reads as just now, not as a wall-clock reading — otherwise
    // still-processing requests flicker to `HH:MM:SS` for a few seconds.
    assert_eq!(at(-30), "0s");
}

#[test]
fn missing_timestamp_is_blank() {
    assert_eq!(relative_time(None, BASE), BLANK);
    assert_eq!(relative_time(Some("garbage"), BASE), BLANK);
    assert_eq!(local_clock(None), BLANK);
}

#[test]
fn cost_keeps_sub_cent_precision() {
    assert_eq!(cost(0.1388096), "$0.1388");
    assert_eq!(cost(1.2), "$1.20");
    assert_eq!(cost(0.01), "$0.0100");
}

#[test]
fn latency_halves_split_and_mark_whichever_side_is_missing() {
    assert_eq!(
        first_token(Some(789_200), Some(456_500)).as_deref(),
        Some("457s")
    );
    assert_eq!(
        total_latency(Some(789_200), Some(456_500)).as_deref(),
        Some("789s")
    );
    // Only the total arrived: a request still waiting on its first token, or a
    // gateway that never recorded one. The visible side keeps its reading and
    // the other column says `-`.
    assert_eq!(first_token(Some(4_500), None).as_deref(), Some("-"));
    assert_eq!(total_latency(Some(4_500), None).as_deref(), Some("4.5s"));
    assert_eq!(first_token(None, Some(4_500)).as_deref(), Some("4.5s"));
    assert_eq!(total_latency(None, Some(4_500)).as_deref(), Some("-"));
    assert_eq!(first_token(None, None), None);
    assert_eq!(total_latency(None, None), None);
    assert_eq!(first_token(Some(0), Some(0)), None);
    assert_eq!(total_latency(Some(0), Some(0)), None);
}

#[test]
fn latency_drops_the_tenth_past_ten_seconds() {
    assert_eq!(total_latency(Some(9_900), None).as_deref(), Some("9.9s"));
    assert_eq!(total_latency(Some(10_000), None).as_deref(), Some("10s"));
    // Rounding to the displayed precision happens before the form is chosen.
    assert_eq!(total_latency(Some(9_960), None).as_deref(), Some("10s"));
    assert_eq!(total_latency(Some(10_400), None).as_deref(), Some("10s"));
    assert_eq!(total_latency(Some(59_400), None).as_deref(), Some("59s"));
    assert_eq!(
        total_latency(Some(3_725_000), None).as_deref(),
        Some("3725s")
    );
}
