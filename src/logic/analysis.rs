//! New posts the AI is looking at, as the app follows them: how far along
//! each one is, from how long the server says such a picture takes, and
//! which ones it has finished with.
//!
//! Between two answers the time goes on on the app's clock, so the
//! percentage moves smoothly. Past the time expected it stops at the top
//! and a plain busy sign takes over: it is nearly done.

use chrono::{DateTime, Utc};
use starbooru_core::{Analysis, AnalysisQueue};

/// Seconds between asking while the AI is looking at some, and otherwise
/// (an upload from another device shows up then).
pub const POLL_BUSY: u32 = 2;
pub const POLL_IDLE: u32 = 30;

/// One post the AI is looking at.
#[derive(Clone, Debug, PartialEq)]
pub struct Watch {
    pub post_id: i64,
    pub running: bool,
    pub ahead: u32,
    /// What it should take, from the server. Kept once it runs, so the bar
    /// never moves back when the server's middle time changes.
    pub expected_ms: Option<u64>,
    /// How long it had run, or waited, when the server answered.
    pub elapsed_ms: u64,
    /// When the answer came.
    pub seen: DateTime<Utc>,
}

/// How far along a post is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Waiting its turn behind `ahead` others.
    Waiting { ahead: u32 },
    /// Under way, 0 to 99.
    Running { percent: u8 },
    /// Past the time expected: nearly done.
    Finishing,
}

/// How far along something is that started `elapsed_ms` ago and should take
/// `expected_ms`.
pub fn running(elapsed_ms: u64, expected_ms: Option<u64>) -> Stage {
    match expected_ms {
        Some(expected) if expected > 0 && elapsed_ms < expected => {
            let percent = elapsed_ms.saturating_mul(100) / expected;
            Stage::Running {
                percent: u8::try_from(percent.min(99)).unwrap_or(99),
            }
        }
        // Not known yet: no number to give.
        None => Stage::Finishing,
        Some(_) => Stage::Finishing,
    }
}

/// How far along `watch` is at `now`.
pub fn stage(watch: &Watch, now: DateTime<Utc>) -> Stage {
    if !watch.running {
        return Stage::Waiting { ahead: watch.ahead };
    }
    let since = u64::try_from((now - watch.seen).num_milliseconds()).unwrap_or(0);
    running(watch.elapsed_ms.saturating_add(since), watch.expected_ms)
}

/// The posts after the server's answer, and the ones it has finished with
/// since the last.
pub fn take(old: &[Watch], answer: &AnalysisQueue, now: DateTime<Utc>) -> (Vec<Watch>, Vec<i64>) {
    let watches: Vec<Watch> = answer
        .posts
        .iter()
        .map(|a: &Analysis| {
            let before = old.iter().find(|w| w.post_id == a.post_id);
            let expected_ms = match before {
                Some(b) if b.running && a.running => b.expected_ms.or(a.expected_ms),
                _ => a.expected_ms,
            };
            Watch {
                post_id: a.post_id,
                running: a.running,
                ahead: a.ahead,
                expected_ms,
                elapsed_ms: a.elapsed_ms,
                seen: now,
            }
        })
        .collect();
    let ended = old
        .iter()
        .filter(|w| !watches.iter().any(|n| n.post_id == w.post_id))
        .map(|w| w.post_id)
        .collect();
    (watches, ended)
}

/// How often to ask, given what is under way.
pub fn poll_every(watches: &[Watch]) -> u32 {
    if watches.is_empty() {
        POLL_IDLE
    } else {
        POLL_BUSY
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;

    use super::*;

    fn at(ms: i64) -> DateTime<Utc> {
        DateTime::UNIX_EPOCH + TimeDelta::milliseconds(ms)
    }

    fn analysis(post_id: i64, running: bool, elapsed_ms: u64, expected_ms: u64) -> Analysis {
        Analysis {
            post_id,
            running,
            elapsed_ms,
            expected_ms: Some(expected_ms),
            ahead: if running { 0 } else { 1 },
        }
    }

    #[test]
    fn the_percentage_follows_the_time_expected_and_stops_short_of_the_end() {
        assert_eq!(running(0, Some(4000)), Stage::Running { percent: 0 });
        assert_eq!(running(1000, Some(4000)), Stage::Running { percent: 25 });
        assert_eq!(running(3999, Some(4000)), Stage::Running { percent: 99 });
        // Past it, the busy sign: nearly done.
        assert_eq!(running(4000, Some(4000)), Stage::Finishing);
        assert_eq!(running(9000, Some(4000)), Stage::Finishing);
        assert_eq!(running(10, None), Stage::Finishing);
        assert_eq!(running(10, Some(0)), Stage::Finishing);
    }

    #[test]
    fn time_goes_on_between_answers() {
        let queue = AnalysisQueue {
            posts: vec![analysis(1, true, 1000, 10_000)],
            suggest_ms: None,
        };
        let (watches, ended) = take(&[], &queue, at(0));
        assert!(ended.is_empty());
        assert_eq!(stage(&watches[0], at(0)), Stage::Running { percent: 10 });
        assert_eq!(stage(&watches[0], at(4000)), Stage::Running { percent: 50 });
        assert_eq!(stage(&watches[0], at(9000)), Stage::Finishing);
    }

    #[test]
    fn a_waiting_post_says_how_many_go_first() {
        let queue = AnalysisQueue {
            posts: vec![Analysis {
                ahead: 3,
                ..analysis(2, false, 500, 4000)
            }],
            suggest_ms: None,
        };
        let (watches, _) = take(&[], &queue, at(0));
        assert_eq!(stage(&watches[0], at(60_000)), Stage::Waiting { ahead: 3 });
    }

    #[test]
    fn the_bar_never_goes_back_when_the_servers_time_changes() {
        let first = AnalysisQueue {
            posts: vec![analysis(1, true, 2000, 4000)],
            suggest_ms: None,
        };
        let (watches, _) = take(&[], &first, at(0));
        // Another picture finished faster, and the middle time dropped.
        let then = AnalysisQueue {
            posts: vec![analysis(1, true, 3000, 1000)],
            suggest_ms: None,
        };
        let (watches, _) = take(&watches, &then, at(1000));
        assert_eq!(watches[0].expected_ms, Some(4000));
        assert_eq!(stage(&watches[0], at(1000)), Stage::Running { percent: 75 });
    }

    #[test]
    fn posts_the_server_no_longer_lists_are_finished() {
        let both = AnalysisQueue {
            posts: vec![analysis(1, true, 0, 1000), analysis(2, false, 0, 1000)],
            suggest_ms: None,
        };
        let (watches, _) = take(&[], &both, at(0));
        assert_eq!(poll_every(&watches), POLL_BUSY);
        let one = AnalysisQueue {
            posts: vec![analysis(2, true, 0, 1000)],
            suggest_ms: None,
        };
        let (watches, ended) = take(&watches, &one, at(2000));
        assert_eq!(ended, [1]);
        // It started only now: the time the server gives for it stands.
        assert_eq!(watches[0].expected_ms, Some(1000));
        let (watches, ended) = take(&watches, &AnalysisQueue::default(), at(4000));
        assert_eq!(ended, [2]);
        assert_eq!(poll_every(&watches), POLL_IDLE);
    }
}
