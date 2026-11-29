//! The new posts the AI is looking at, kept for the whole app: the upload
//! tiles, the gallery's tiles and the viewer show how far along each is, and
//! a post the AI has finished with is read again so its new tags show.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, TimeDelta, Utc};
use leptos::prelude::*;
use leptos::task::spawn_local;
use starbooru_core::Post;

use crate::logic::analysis::{Stage, Watch, poll_every, stage, take};
use crate::pages::{gallery, post};
use crate::{api, dom, store};

/// How long a finished post shows that it is done.
const DONE_MS: i64 = 2500;
/// How often the percentages move.
const TICK_MS: i32 = 250;

/// A post the AI has just finished with, as it is now.
#[derive(Clone, Debug)]
pub struct Finished {
    pub post_id: i64,
    pub at: DateTime<Utc>,
    /// `None` when it couldn't be read again.
    pub post: Option<Arc<Post>>,
}

thread_local! {
    static WATCHES: ArcRwSignal<Vec<Watch>> = ArcRwSignal::new(Vec::new());
    static FINISHED: ArcRwSignal<Vec<Finished>> = ArcRwSignal::new(Vec::new());
    /// Now, moved on while something shows a percentage.
    static CLOCK: ArcRwSignal<DateTime<Utc>> = ArcRwSignal::new(Utc::now());
    /// What a tag suggestion takes here, from the last answer.
    static SUGGEST_MS: Cell<Option<u64>> = const { Cell::new(None) };
    /// Set to ask on the next check.
    static STALE: Cell<bool> = const { Cell::new(true) };
    /// A server from before the AI said how far along it is.
    static UNKNOWN: Cell<bool> = const { Cell::new(false) };
    /// Things counting time on their own, such as a tag suggestion.
    static TIMERS: Cell<u32> = const { Cell::new(0) };
}

/// Now, as the percentages see it. Inside a view, it redraws as time goes.
pub fn now() -> DateTime<Utc> {
    CLOCK.with(|c| c.get())
}

/// How far along the AI is with post `id`, `None` when it isn't looking at
/// it. Inside a view, it redraws as that changes.
pub fn of(id: i64) -> Option<Stage> {
    let now = now();
    WATCHES.with(|w| w.with(|w| w.iter().find(|w| w.post_id == id).map(|w| stage(w, now))))
}

/// Whether the AI finished with post `id` a moment ago.
pub fn just_finished(id: i64) -> bool {
    FINISHED.with(|f| f.with(|f| f.iter().any(|d| d.post_id == id)))
}

/// The posts the AI finished with a moment ago.
pub fn finished() -> Vec<Finished> {
    FINISHED.with(|f| f.get())
}

/// What a tag suggestion should take here, when the server has said.
pub fn suggest_ms() -> Option<u64> {
    SUGGEST_MS.get()
}

/// Asks the server on the next check: new posts are in.
pub fn refresh() {
    STALE.set(true);
}

/// Keeps the clock going while something counts time of its own. Undone by
/// dropping what it returns.
pub fn timing() -> Timer {
    TIMERS.set(TIMERS.get().saturating_add(1));
    Timer
}

pub struct Timer;

impl Drop for Timer {
    fn drop(&mut self) {
        TIMERS.set(TIMERS.get().saturating_sub(1));
    }
}

async fn poll() {
    if UNKNOWN.get() {
        return;
    }
    let owner = store::owner();
    let answer = match api::fetch(|c| async move { c.analyzing().await }).await {
        Ok(answer) => answer,
        Err(failure) => {
            // An older server: nothing to follow.
            UNKNOWN.set(failure.missing);
            return;
        }
    };
    if store::owner() != owner {
        return;
    }
    SUGGEST_MS.set(answer.suggest_ms);
    let at = Utc::now();
    let old = WATCHES.with(|w| w.get_untracked());
    let (watches, ended) = take(&old, &answer, at);
    if watches != old {
        WATCHES.with(|w| w.set(watches));
    }
    for id in ended {
        spawn_local(read_again(id, at));
    }
}

/// Reads a finished post again, for its new tags and rating, and tells the
/// pages.
async fn read_again(id: i64, at: DateTime<Utc>) {
    let post = api::call(move |c| async move { c.post(id).await })
        .await
        .ok()
        .map(Arc::new);
    if let Some(post) = &post {
        post::restored(post);
        gallery::update_post(Arc::clone(post));
    }
    api::forget_tags();
    FINISHED.with(|f| {
        f.update(|f| {
            f.push(Finished {
                post_id: id,
                at,
                post,
            });
        });
    });
}

/// Moves the clock while a percentage or a finished mark shows, and lets
/// finished marks go.
fn tick() -> bool {
    let busy = WATCHES.with(|w| w.with_untracked(|w| !w.is_empty()))
        || TIMERS.get() > 0
        || FINISHED.with(|f| f.with_untracked(|f| !f.is_empty()));
    if !busy {
        return false;
    }
    let now = Utc::now();
    CLOCK.with(|c| c.set(now));
    let old = TimeDelta::milliseconds(DONE_MS);
    let stale = FINISHED.with(|f| f.with_untracked(|f| f.iter().any(|d| now - d.at > old)));
    if stale {
        FINISHED.with(|f| f.update(|f| f.retain(|d| now - d.at <= old)));
    }
    true
}

/// Follows the AI while `alive`: asks the server often while it is looking
/// at something, and seldom otherwise.
pub fn follow(alive: Arc<AtomicBool>) {
    let polling = Arc::clone(&alive);
    spawn_local(async move {
        let mut waited = 0u32;
        while polling.load(Ordering::Relaxed) {
            let every = WATCHES.with(|w| w.with_untracked(|w| poll_every(w)));
            if STALE.replace(false) || waited >= every {
                waited = 0;
                poll().await;
            }
            dom::sleep(1000).await;
            waited = waited.saturating_add(1);
        }
    });
    spawn_local(async move {
        while alive.load(Ordering::Relaxed) {
            let wait = if tick() { TICK_MS } else { 1000 };
            dom::sleep(wait).await;
        }
    });
}

/// Forgets everything, at sign-out.
pub fn reset() {
    WATCHES.with(|w| w.set(Vec::new()));
    FINISHED.with(|f| f.set(Vec::new()));
    SUGGEST_MS.set(None);
    STALE.set(true);
    UNKNOWN.set(false);
}
