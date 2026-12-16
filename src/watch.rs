//! `slk watch`: block until a new message passes the filters, so an agent can
//! run it in the background and be woken when it exits.
use anyhow::{bail, Result};
use regex::{Regex, RegexBuilder};
use serde_json::{json, Value};
use std::time::Duration;

/// Exit code for a watch that reached --timeout without a match.
pub const EXIT_TIMEOUT: i32 = 6;

/// Returned when the timeout expires; main maps it to EXIT_TIMEOUT.
#[derive(Debug)]
pub struct Timeout {
    pub since: String,
    pub timeout: Duration,
}

impl std::fmt::Display for Timeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "watch: no matching message within {}s (since {}); rerun with the same --since to keep waiting",
            self.timeout.as_secs(),
            self.since
        )
    }
}

impl std::error::Error for Timeout {}

pub struct Spec {
    pub since: String,
    pub patterns: Vec<Regex>,
    pub from: Vec<String>,
    /// The token owner's user ID; their messages are skipped unless include_self.
    pub self_id: Option<String>,
    pub interval: Duration,
    /// Zero means no limit.
    pub timeout: Duration,
}

/// Parses "30s", "10m", "2h" or plain seconds.
pub fn duration(s: &str) -> std::result::Result<Duration, String> {
    let s = s.trim();
    let (num, mult) = match s.chars().last() {
        Some('s') => (&s[..s.len() - 1], 1),
        Some('m') => (&s[..s.len() - 1], 60),
        Some('h') => (&s[..s.len() - 1], 3600),
        _ => (s, 1),
    };
    num.parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(mult))
        .map(Duration::from_secs)
        .ok_or_else(|| format!("Invalid duration {s:?}; use e.g. 30s, 10m, 2h"))
}

pub fn patterns(raw: &[String], case_sensitive: bool) -> Result<Vec<Regex>> {
    raw.iter()
        .map(|p| {
            RegexBuilder::new(p)
                .case_insensitive(!case_sensitive)
                .build()
                .map_err(|e| anyhow::anyhow!("--match {p:?}: {e}"))
        })
        .collect()
}

/// Splits a Slack ts ("1700000000.000100") into seconds and microseconds.
pub fn parse_ts(ts: &str) -> Option<(u64, u64)> {
    let (sec, frac) = ts.split_once('.').unwrap_or((ts, ""));
    if frac.len() > 6 || !frac.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let micro = if frac.is_empty() {
        0
    } else {
        format!("{frac:0<6}").parse().ok()?
    };
    Some((sec.parse().ok()?, micro))
}

/// Whether Slack ts `a` is strictly later than `b`.
pub fn ts_after(a: &str, b: &str) -> bool {
    match (parse_ts(a), parse_ts(b)) {
        (Some(x), Some(y)) => x > y,
        _ => a > b,
    }
}

pub fn now_ts() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("{}.{:06}", d.as_secs(), d.subsec_micros())
}

/// Message subtypes that carry something a person or bot said.
fn is_content(m: &Value) -> bool {
    matches!(
        m["subtype"].as_str().unwrap_or(""),
        "" | "bot_message" | "thread_broadcast" | "file_share" | "me_message"
    )
}

/// The messages newer than spec.since that pass every filter, oldest first,
/// trimmed to the fields an agent acts on.
pub fn filter(messages: &[Value], spec: &Spec) -> Vec<Value> {
    let mut hits: Vec<&Value> = messages
        .iter()
        .filter(|m| ts_after(m["ts"].as_str().unwrap_or(""), &spec.since))
        .filter(|m| is_content(m))
        .filter(|m| {
            spec.self_id
                .as_deref()
                .is_none_or(|me| m["user"].as_str() != Some(me))
        })
        .filter(|m| spec.from.is_empty() || spec.from.iter().any(|f| m["user"].as_str() == Some(f)))
        .filter(|m| {
            let text = m["text"].as_str().unwrap_or("");
            spec.patterns.is_empty() || spec.patterns.iter().any(|p| p.is_match(text))
        })
        .collect();
    hits.sort_by(|a, b| {
        let (a, b) = (
            a["ts"].as_str().unwrap_or(""),
            b["ts"].as_str().unwrap_or(""),
        );
        parse_ts(a).cmp(&parse_ts(b))
    });
    hits.into_iter()
        .map(|m| {
            let mut out = json!({"ts": m["ts"], "user": m["user"], "text": m["text"]});
            for key in ["thread_ts", "bot_id", "username", "subtype"] {
                if !m[key].is_null() {
                    out[key] = m[key].clone();
                }
            }
            out
        })
        .collect()
}

/// Errors worth another poll: network failures, rate limits and Slack-side
/// hiccups. Auth failures, unknown channels and the like are final.
pub fn is_transient(e: &anyhow::Error) -> bool {
    let s = format!("{e:#}");
    [
        "network request failed",
        "rate limit",
        "ratelimited",
        "Slack HTTP 5",
        "internal_error",
        "fatal_error",
        "invalid JSON",
    ]
    .iter()
    .any(|needle| s.contains(needle))
}

/// Polls until a message passes the filters. `poll` returns the conversation's
/// messages newer than spec.since; `elapsed` and `sleep` are injectable so the
/// loop can be tested with a fake clock.
pub fn run(
    spec: &Spec,
    mut poll: impl FnMut() -> Result<Vec<Value>>,
    elapsed: impl Fn() -> Duration,
    mut sleep: impl FnMut(Duration),
    mut log: impl FnMut(&str),
) -> Result<Vec<Value>> {
    let mut failures = 0;
    loop {
        match poll() {
            Ok(messages) => {
                failures = 0;
                let hits = filter(&messages, spec);
                if !hits.is_empty() {
                    return Ok(hits);
                }
            }
            Err(e) if is_transient(&e) => {
                failures += 1;
                if failures >= 10 {
                    bail!("watch: giving up after {failures} consecutive failed polls: {e:#}");
                }
                log(&format!("slk watch: poll failed ({e:#}); retrying"));
            }
            Err(e) => return Err(e),
        }
        let mut wait = spec.interval;
        if !spec.timeout.is_zero() {
            let spent = elapsed();
            if spent >= spec.timeout {
                return Err(Timeout {
                    since: spec.since.clone(),
                    timeout: spec.timeout,
                }
                .into());
            }
            // Sleep only to the deadline, then make one last poll there.
            wait = wait.min(spec.timeout - spent);
        }
        sleep(wait);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    fn spec(since: &str) -> Spec {
        Spec {
            since: since.into(),
            patterns: vec![],
            from: vec![],
            self_id: Some("U0123456789".into()),
            interval: Duration::from_secs(30),
            timeout: Duration::ZERO,
        }
    }

    fn ts(v: &[Value]) -> String {
        v.iter()
            .map(|m| m["ts"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
            .join(",")
    }

    #[test]
    fn durations_and_timestamps() {
        assert_eq!(duration("30s").unwrap(), Duration::from_secs(30));
        assert_eq!(duration("10m").unwrap(), Duration::from_secs(600));
        assert_eq!(duration("2h").unwrap(), Duration::from_secs(7200));
        assert_eq!(duration("45").unwrap(), Duration::from_secs(45));
        assert!(duration("soon").is_err());
        assert!(ts_after("1700000000.000200", "1700000000.000100"));
        assert!(!ts_after("1700000000.000100", "1700000000.000100"));
        assert!(ts_after("1700000001.000000", "1700000000.999999"));
        assert!(!ts_after("999999999.000000", "1000000000.000000"));
        assert!(ts_after("1700000000.1", "1700000000.099999"));
        assert!(parse_ts("yesterday").is_none());
        assert!(parse_ts(&now_ts()).is_some());
    }

    #[test]
    fn patterns_are_case_insensitive_by_default() {
        let p = patterns(&["approved".into()], false).unwrap();
        assert!(p[0].is_match("Approved, ship it"));
        let p = patterns(&["LGTM".into()], true).unwrap();
        assert!(!p[0].is_match("lgtm"));
        assert!(patterns(&["(".into()], false).is_err());
    }

    #[test]
    fn filter_skips_self_events_and_old_messages() {
        let msgs = vec![
            json!({"ts":"1.000005","text":"CI passed","subtype":"bot_message","bot_id":"B1"}),
            json!({"ts":"1.000001","user":"U0123456789","text":"my own note"}),
            json!({"ts":"1.000002","user":"U2","subtype":"channel_join","text":"joined"}),
            json!({"ts":"1.000003","user":"U2","text":"looks good, approved","thread_ts":"0.5"}),
            json!({"ts":"1.000004","user":"U3","text":"not yet"}),
            json!({"ts":"0.500000","user":"U2","text":"the parent"}),
        ];
        let s = spec("1.000000");
        assert_eq!(ts(&filter(&msgs, &s)), "1.000003,1.000004,1.000005");
        let mut s2 = spec("1.000000");
        s2.self_id = None;
        assert_eq!(
            ts(&filter(&msgs, &s2)),
            "1.000001,1.000003,1.000004,1.000005"
        );
        let mut s3 = spec("1.000000");
        s3.patterns = patterns(&["approved|passed".into()], false).unwrap();
        assert_eq!(ts(&filter(&msgs, &s3)), "1.000003,1.000005");
        let mut s4 = spec("1.000000");
        s4.from = vec!["U3".into()];
        assert_eq!(ts(&filter(&msgs, &s4)), "1.000004");
        let hit = &filter(&msgs, &s3)[0];
        assert_eq!(
            hit,
            &json!({"ts":"1.000003","user":"U2","text":"looks good, approved","thread_ts":"0.5"})
        );
    }

    #[test]
    fn waits_then_wakes() {
        let clock = Cell::new(Duration::ZERO);
        let polls = Cell::new(0);
        let mut s = spec("1.000000");
        s.timeout = Duration::from_secs(3600);
        let hits = run(
            &s,
            || {
                polls.set(polls.get() + 1);
                Ok(if polls.get() < 4 {
                    vec![]
                } else {
                    vec![json!({"ts":"2.0","user":"U2","text":"done"})]
                })
            },
            || clock.get(),
            |d| clock.set(clock.get() + d),
            |_| {},
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(clock.get(), Duration::from_secs(90));
    }

    #[test]
    fn times_out_after_polling_at_the_deadline() {
        let clock = Cell::new(Duration::ZERO);
        let polls = Cell::new(0);
        let mut s = spec("1.000000");
        s.timeout = Duration::from_secs(45);
        let err = run(
            &s,
            || {
                polls.set(polls.get() + 1);
                Ok(vec![])
            },
            || clock.get(),
            |d| clock.set(clock.get() + d),
            |_| {},
        )
        .unwrap_err();
        assert!(err.downcast_ref::<Timeout>().is_some());
        assert_eq!(polls.get(), 3); // 0s, 30s, 45s
        assert_eq!(clock.get(), Duration::from_secs(45));
    }

    #[test]
    fn retries_transient_errors_and_stops_on_final_ones() {
        let calls = Cell::new(0);
        let logs = RefCell::new(vec![]);
        let hits = run(
            &spec("1.0"),
            || {
                calls.set(calls.get() + 1);
                match calls.get() {
                    1 => bail!("Slack network request failed"),
                    2 => bail!("Slack rate limit reached; retry after 3 seconds"),
                    _ => Ok(vec![json!({"ts":"2.0","user":"U2","text":"hi"})]),
                }
            },
            || Duration::ZERO,
            |_| {},
            |l| logs.borrow_mut().push(l.to_string()),
        )
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(logs.borrow().len(), 2);
        let err = run(
            &spec("1.0"),
            || bail!("Slack conversations.history: channel_not_found"),
            || Duration::ZERO,
            |_| {},
            |_| {},
        )
        .unwrap_err();
        assert!(err.to_string().contains("channel_not_found"));
    }
}
