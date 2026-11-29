//! The viewer at `/post/:id?q=…&seed=…`: the post on its stage, the bar of
//! what can be done with it, and its tags and details beside or below.
//! Previous and next walk the gallery's results for the same search. Each
//! post that loads goes first in the history Explore lists. The tags card
//! turns into the tag editor in place, and the people card (shown while
//! People are on in Settings) into theirs, which marks faces on the stage;
//! the media editor opens over the whole window. A picture uploaded a moment
//! ago is asked for again a few times while the server finds its people.

mod edit;
mod editor;
mod faces;
pub(crate) mod glow;
mod people;
mod related;
mod side;
pub(crate) mod stage;
mod tag_votes;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use futures_util::future::{AbortHandle, Abortable};
use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::NavigateOptions;
use leptos_router::hooks::{use_location, use_navigate, use_params_map, use_query_map};
use send_wrapper::SendWrapper;
use starbooru_core::{EditKind, MediaKind, Neighbors, Post};
use wasm_bindgen::JsCast;

use self::edit::EditCard;
use self::editor::{EditorSheet, Saved, pause_stage_video};
use self::faces::{FaceLayer, Faces};
use self::glow::PostGlow;
use self::people::{PeopleCard, Picture};
use self::related::Related;
use self::side::{DetailsCard, TagsCard};
use self::stage::{Shown, Stage};
use super::share::ShareSheet;
use super::{gallery, trash};
use crate::api::{self, Failure};
use crate::components::banner::{ErrorBanner, Spinner};
use crate::components::blacklist::entry_label;
use crate::components::download::DownloadLink;
use crate::components::icons::{Ico, Icon};
use crate::components::menu::{MenuAt, beside};
use crate::components::reverse::ReverseMenu;
use crate::components::snackbar::{notify, notify_undo};
use crate::components::stars::StarVote;
use crate::components::tag_menu::TagPress;
use crate::logic::blacklist::{still_hidden, to_look_up};
use crate::logic::editor::offer;
use crate::logic::finding::{next_look, waits_for_people};
use crate::logic::people::{PeopleShown, closes_when_off, faces_pending, people_shown};
use crate::logic::reverse::offered;
use crate::logic::settings::{Group, anchored};
use crate::logic::stars::next_stars;
use crate::logic::tags::may_edit_post;
use crate::logic::viewer::{
    SETTLED_MS, back_through_history, download_name, first_picture, needs_original, queued,
    shown_url, step_target, wants_original, ways_ahead,
};
use crate::logic::votes::{Ballot, Tally, next_vote};
use crate::logic::zoom::Zoom;
use crate::{activity, blacklist, dom, instance, power, route, store};

/// Posts kept for the viewer to show at once: the tile just clicked and the
/// neighbours fetched ahead.
const KEPT: usize = 12;
/// Pictures fetched ahead, held so the browser keeps them.
const WARM: usize = 4;

thread_local! {
    static POSTS: RefCell<VecDeque<Arc<Post>>> = const { RefCell::new(VecDeque::new()) };
    /// Each with the post it's of.
    static WARMED: RefCell<VecDeque<(i64, web_sys::HtmlImageElement)>> = const { RefCell::new(VecDeque::new()) };
    /// The search of the gallery the viewer was opened from, for its Back.
    static OPENED_FROM: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn keep(post: Arc<Post>) {
    POSTS.with_borrow_mut(|kept| {
        kept.retain(|p| p.id != post.id);
        kept.push_back(post);
        while kept.len() > KEPT {
            kept.pop_front();
        }
    });
}

fn kept(id: i64) -> Option<Arc<Post>> {
    POSTS.with_borrow(|kept| kept.iter().find(|p| p.id == id).cloned())
}

fn forget(id: i64) {
    POSTS.with_borrow_mut(|kept| kept.retain(|p| p.id != id));
}

/// `post` is back from the recycle bin: a copy kept to show at once says so.
pub fn restored(post: &Arc<Post>) {
    POSTS.with_borrow_mut(|kept| {
        for p in kept.iter_mut().filter(|p| p.id == post.id) {
            *p = Arc::clone(post);
        }
    });
}

/// Drops the copies kept of posts changed elsewhere, by a mass edit or a
/// purge, so the viewer doesn't show them as they were.
pub fn forget_kept(ids: &[i64]) {
    POSTS.with_borrow_mut(|kept| kept.retain(|p| !ids.contains(&p.id)));
}

/// Drops every copy kept, after a change to what each says, such as the
/// entries of the blacklist it matches.
pub fn forget_all_kept() {
    POSTS.with_borrow_mut(VecDeque::clear);
    cool(|_| false);
}

/// The gallery is opening `post`, from its results for `q`: the viewer shows
/// it at once while it loads the rest.
pub fn opening(post: Arc<Post>, q: String) {
    keep(post);
    OPENED_FROM.with_borrow_mut(|from| *from = Some(q));
}

/// A server-relative address made absolute.
fn absolute(path: &str) -> String {
    api::client().map_or_else(|| path.to_owned(), |c| c.absolute(path))
}

/// A copy of post `id` to show at once: one kept here, or the gallery's
/// for search `q`.
fn copy_of(id: i64, q: &str) -> Option<Arc<Post>> {
    kept(id).or_else(|| gallery::copy_of(q, id))
}

/// Whether the copy of post `id` kept here is whole, with its tags'
/// details, so it needn't be asked for ahead.
fn kept_whole(id: i64) -> bool {
    kept(id).is_some_and(|p| !p.tag_details.is_empty() || p.tags.is_empty())
}

/// Asks for the picture `path` of post `id` ahead, so stepping to it shows
/// it at once.
fn warm(id: i64, path: &str) {
    let src = absolute(path);
    let had = WARMED.with_borrow(|warm| warm.iter().any(|(_, img)| img.src() == src));
    if had {
        return;
    }
    let Ok(img) = web_sys::HtmlImageElement::new() else {
        return;
    };
    img.set_decoding("async");
    img.set_src(&src);
    WARMED.with_borrow_mut(|warm| {
        warm.push_back((id, img));
        while warm.len() > WARM {
            if let Some((_, gone)) = warm.pop_front() {
                dom::stop_picture(&gone);
            }
        }
    });
}

/// Stops the pictures fetched ahead that haven't come and whose post
/// `keep` no longer wants, and lets them go.
fn cool(keep: impl Fn(i64) -> bool) {
    WARMED.with_borrow_mut(|warm| {
        warm.retain(|(id, img)| {
            let stays = img.complete() || keep(*id);
            if !stays {
                dom::stop_picture(img);
            }
            stays
        });
    });
}

/// Requests made for the post on the page, dropped once it has moved on, so
/// nothing more of a post passed by is downloaded.
#[derive(Clone, Copy)]
struct Flights(StoredValue<Vec<AbortHandle>>);

impl Flights {
    fn new() -> Self {
        Self(StoredValue::new(Vec::new()))
    }

    /// `work`, until the next [`Flights::land`]: an error once dropped.
    fn carry<F: Future>(self, work: F) -> Abortable<F> {
        let (handle, registration) = AbortHandle::new_pair();
        self.0.try_update_value(|all| all.push(handle));
        Abortable::new(work, registration)
    }

    /// Drops every request on its way.
    fn land(self) {
        if let Some(all) = self.0.try_update_value(std::mem::take) {
            for handle in all {
                handle.abort();
            }
        }
    }
}

/// The entries of the blacklist that cover post `p` opened from search
/// `q`: none once it's uncovered, or when the search names them.
fn hidden_by(p: &Post, q: &str) -> Vec<String> {
    if p.blacklisted.is_empty() || blacklist::uncovered(p.id) {
        return Vec::new();
    }
    blacklist::with_above(|above| still_hidden(&p.blacklisted, q, &p.tag_details, above))
}

/// Whether the blacklist covers the post on the page, opened from search `q`.
fn covered_now(post: RwSignal<Option<Arc<Post>>>, q: &str) -> bool {
    post.with_untracked(|p| p.as_deref().is_some_and(|p| !hidden_by(p, q).is_empty()))
}

/// What the page can show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Waiting,
    Failed,
    Ready,
}

#[component]
pub fn PostView() -> impl IntoView {
    let params = use_params_map();
    let query = use_query_map();
    let id =
        Memo::new(move |_| params.with(|p| p.get("id").and_then(|s| s.trim().parse::<i64>().ok())));
    let q = Memo::new(move |_| query.with(|m| m.get("q").unwrap_or_default()));
    let seed =
        Memo::new(move |_| query.with(|m| m.get("seed").and_then(|s| s.parse::<i64>().ok())));
    let opened_from = StoredValue::new(OPENED_FROM.with_borrow_mut(Option::take));

    // The post on the page: the one asked for, or a quicker copy of it, or the
    // one before while it comes.
    let post = RwSignal::new(None::<Arc<Post>>);
    let problem = RwSignal::new(None::<Failure>);
    let neighbours = RwSignal::new(None::<(i64, Neighbors)>);
    let zoom = RwSignal::new(Zoom::default());
    let full = RwSignal::new(false);
    let original = RwSignal::new(false);
    let enter = RwSignal::new(None::<bool>);
    let busy = RwSignal::new(false);
    let action_error = RwSignal::new(None::<String>);
    // The tags card is the tag editor, and the people card theirs, each
    // with whether leaving now would lose what it holds.
    let editing = RwSignal::new(false);
    let people_editing = RwSignal::new(false);
    let tags_unsaved = RwSignal::new(false);
    let people_unsaved = RwSignal::new(false);
    // Settings in another tab can turn People off while this page is open:
    // an edit in progress stays until it's saved or cancelled.
    let people_on = Memo::new(|_| store::prefs().people);
    let people = Memo::new(move |_| people_shown(people_on.get(), people_editing.get()));
    // Whom the card points at, and the editor's boxes, for the stage.
    let faces = Faces::new();
    // The server finds the people of a new upload by itself, when its People
    // tool is on: the card says it's looking while the post is asked again.
    let ai = LocalResource::new(api::ai_status);
    let people_tool = Memo::new(move |_| ai.get().flatten().is_some_and(|s| s.people));
    let waiting_people = RwSignal::new(false);
    let waited_for = StoredValue::new(None::<i64>);
    Effect::watch(
        move || people_on.get(),
        move |on, _, _| {
            if !*on
                && closes_when_off(
                    people_editing.get_untracked(),
                    people_unsaved.get_untracked(),
                )
            {
                people_editing.set(false);
            }
        },
        false,
    );
    // The media editor is open, and whether it's fading out, when the stage
    // under it takes keys again.
    let media_editing = RwSignal::new(false);
    let editor_leaving = RwSignal::new(false);
    // The share sheet is open, for this post.
    let sharing = RwSignal::new(None::<i64>);
    // The menu of sites to look the picture up on is open, there.
    let reversing = RwSignal::new(None::<MenuAt>);
    // Trimming needs ffmpeg on the server.
    let info = LocalResource::new(api::server_info);
    let video_editing =
        Signal::derive(move || info.get().flatten().is_some_and(|i| i.video_editing));
    let steps = StoredValue::new(0_i32);
    let generation = StoredValue::new(0_u64);
    // The post whose neighbours are being asked for, so a press doesn't ask
    // twice.
    let asking = StoredValue::new(None::<i64>);
    let flights = Flights::new();
    // The post the viewer has stayed on a moment, and the post whose picture
    // the stage has finished loading: what's around one waits for both.
    let rested = StoredValue::new(None::<i64>);
    let pictured = StoredValue::new(None::<i64>);
    // The posts around asked for already, for the post on the page.
    let asked_ahead = StoredValue::new(Vec::<i64>::new());
    // The post stepped to with no copy to show, until it comes.
    let awaited = RwSignal::new(None::<i64>);
    on_cleanup(move || {
        flights.land();
        cool(|_| false);
    });
    // Votes show at once and go to the server one at a time, the latest
    // press winning. `vote_before` is the post's tallies before the first
    // press the server hasn't answered, to put back if it fails.
    let vote_wanted = StoredValue::new(None::<(i64, Ballot)>);
    let vote_sending = StoredValue::new(false);
    let vote_before = StoredValue::new(None::<(i64, Tally)>);

    let navigate = SendWrapper::new(use_navigate());
    // For the notice's Undo, which outlives the page.
    let navigate_later = SendWrapper::new(use_navigate());
    let go = Callback::new(move |(to, replace): (String, bool)| {
        let options = NavigateOptions {
            replace,
            scroll: !replace,
            ..NavigateOptions::default()
        };
        (*navigate)(&to, options);
    });

    // Back to the gallery: through history when it's the page before, so it
    // comes back as it was.
    let back = move || {
        let q = q.get_untracked();
        let history = web_sys::window().and_then(|w| w.history().ok());
        let through = back_through_history(opened_from.get_value().as_deref(), &q)
            && history
                .as_ref()
                .and_then(|h| h.length().ok())
                .is_some_and(|n| n > 1);
        match history.filter(|_| through) {
            Some(history) => {
                let _ = history.back();
            }
            None => go.run((route::gallery(&q), false)),
        }
    };

    // The address of post `to`, in the same search. Stepping replaces the
    // address, so Back leaves the viewer.
    let step_to = move |to: i64, forward: bool| {
        enter.set(Some(forward));
        let q = q.get_untracked();
        go.run((route::post(to, &q, seed.get_untracked()), true));
    };
    // Where a step from post `of` leads: the server's answer once it has
    // come, else the gallery's kept results; `None` while neither knows.
    let way = move |of: i64, forward: bool| {
        let server = neighbours.with_untracked(|n| n.filter(|(at, _)| *at == of).map(|(_, n)| n));
        let listed = gallery::beside(&q.get_untracked(), seed.get_untracked(), of, forward).id();
        step_target(server, listed, forward)
    };
    // Both ways from post `of`, as far as they're known.
    let around = move |of: i64| Neighbors {
        prev: way(of, false).flatten(),
        next: way(of, true).flatten(),
    };

    // The pictures on either side, the way the viewer is going, once the
    // stage's own picture has come: they'd only slow it down before. One the
    // blacklist covers in this search isn't asked for.
    let warm_around = move || {
        let Some(current) = id.try_get_untracked().flatten() else {
            return;
        };
        let ready = pictured.get_value() == Some(current)
            || post.with_untracked(|p| {
                p.as_ref()
                    .is_some_and(|p| p.id == current && p.kind == MediaKind::Video)
            })
            || covered_now(post, &q.get_untracked());
        if rested.get_value() != Some(current) || !ready || power::active_untracked() {
            return;
        }
        let n = around(current);
        let search = q.get_untracked();
        let size = dom::window_size();
        let dpr = web_sys::window().map(|w| w.device_pixel_ratio());
        let originals = store::prefs_untracked().originals;
        let full = full.get_untracked();
        for &forward in ways_ahead(enter.get_untracked()) {
            let Some(p) = (if forward { n.next } else { n.prev }).and_then(|o| copy_of(o, &search))
            else {
                continue;
            };
            if !hidden_by(&p, &search).is_empty() {
                continue;
            }
            let original = wants_original(&p, originals, full, Some(size), dpr);
            if let Some(path) = first_picture(&p, original) {
                warm(p.id, path);
            }
        }
    };
    // What goes with the post once the viewer has stayed on it, unless the
    // battery saver is on: the posts on either side, whole, and their
    // pictures. Asked again as more of it becomes known.
    let ahead = move || {
        let Some(current) = id.try_get_untracked().flatten() else {
            return;
        };
        if rested.get_value() != Some(current) || power::active_untracked() {
            return;
        }
        let n = around(current);
        for other in [n.next, n.prev].into_iter().flatten() {
            if kept_whole(other) || asked_ahead.with_value(|a| a.contains(&other)) {
                continue;
            }
            asked_ahead.update_value(|a| a.push(other));
            let work = flights.carry(api::call(move |c| async move { c.post(other).await }));
            spawn_local(async move {
                if let Ok(Ok(p)) = work.await {
                    keep(Arc::new(p));
                    warm_around();
                }
            });
        }
        warm_around();
    };

    // Presses wait here until the post's neighbours are known.
    let drain = move || {
        let pending = steps.get_value();
        if pending == 0 {
            return;
        }
        let Some(current) = id.get_untracked() else {
            return;
        };
        match way(current, pending > 0) {
            None => {}
            Some(Some(to)) => {
                steps.set_value(pending - pending.signum());
                step_to(to, pending > 0);
            }
            Some(None) => steps.set_value(0),
        }
    };
    // Asks for post `id`'s neighbours. Not knowing them leaves both ways
    // open, and the next press asks again; a press waiting on them hears why
    // they didn't come. Dropped once the page moves on.
    let ask_neighbours = move |id: i64| {
        let at = generation.get_value();
        asking.set_value(Some(id));
        let (search, shuffle) = (q.get_untracked(), seed.get_untracked());
        let work = flights.carry(api::call(move |c| async move {
            c.neighbors(id, &search, shuffle).await
        }));
        spawn_local(async move {
            let Ok(result) = work.await else {
                return;
            };
            if generation.try_get_value() != Some(at) {
                return;
            }
            asking.set_value(None);
            match result {
                Ok(n) => {
                    neighbours.set(Some((id, n)));
                    drain();
                    ahead();
                }
                Err(message) => {
                    if steps.get_value() != 0 {
                        steps.set_value(0);
                        action_error.set(Some(t!("post-neighbours-failed", reason = message)));
                    }
                }
            }
        });
    };
    // An editor's changes would go with the post: they're saved or
    // cancelled first.
    let unsaved = move || {
        (editing.get_untracked() && tags_unsaved.get_untracked())
            || (people_editing.get_untracked() && people_unsaved.get_untracked())
    };
    let press = Callback::new(move |forward: bool| {
        if unsaved() {
            notify(t!("post-unsaved"));
            return;
        }
        steps.update_value(|s| *s = queued(*s, forward));
        let pending = steps.get_value();
        if let Some(current) = id.get_untracked()
            && pending != 0
            && way(current, pending > 0).is_none()
            && asking.get_value() != Some(current)
        {
            action_error.set(None);
            ask_neighbours(current);
        }
        drain();
    });

    let load = move |id: i64| {
        generation.update_value(|g| *g = g.wrapping_add(1));
        let at = generation.get_value();
        // Nothing more of the post before, unless it's next to this one.
        flights.land();
        asking.set_value(None);
        rested.set_value(None);
        asked_ahead.set_value(Vec::new());
        let near = around(id);
        cool(|of| of == id || Some(of) == near.prev || Some(of) == near.next);
        zoom.set(Zoom::default());
        original.set(false);
        problem.set(None);
        action_error.set(None);
        editing.set(false);
        people_editing.set(false);
        faces.reset();
        waiting_people.set(false);
        media_editing.set(false);
        sharing.set(None);
        reversing.set(None);
        gallery::viewed(&q.get_untracked(), id);
        // A copy shows at once, and Explore lists it as opened: the post's
        // own answer may never come if the viewer moves on first.
        let on_page = post.with_untracked(|p| p.as_ref().map(|p| p.id)) == Some(id);
        let quick = (!on_page)
            .then(|| copy_of(id, &q.get_untracked()))
            .flatten();
        let copied = quick.is_some();
        awaited.set((!on_page && !copied).then_some(id));
        if let Some(quick) = quick {
            if !quick.deleted {
                store::opened_post(id);
            }
            post.set(Some(quick));
        }
        let fresh = move || {
            let work = flights.carry(api::fetch(move |c| async move { c.post(id).await }));
            spawn_local(async move {
                let Ok(result) = work.await else {
                    return;
                };
                if generation.try_get_value() != Some(at) {
                    return;
                }
                match result {
                    Ok(p) => {
                        // Explore lists what was opened, as long as it's live.
                        if p.deleted {
                            store::forget_opened(&[id]);
                        } else {
                            store::opened_post(id);
                        }
                        let p = Arc::new(p);
                        keep(Arc::clone(&p));
                        post.set(Some(p));
                    }
                    Err(failure) => {
                        if failure.missing {
                            store::forget_opened(&[id]);
                        }
                        problem.set(Some(failure));
                    }
                }
            });
        };
        // With a copy on the page and both ways known from the gallery, the
        // server is asked only once the viewer stays: a post passed by in
        // a flick costs no requests but its picture.
        let known = way(id, true).is_some() && way(id, false).is_some();
        if !copied {
            fresh();
        }
        if !known {
            ask_neighbours(id);
        }
        let wait = flights.carry(dom::sleep(SETTLED_MS));
        spawn_local(async move {
            if wait.await.is_err() || generation.try_get_value() != Some(at) {
                return;
            }
            if copied {
                fresh();
            }
            if known && asking.get_value() != Some(id) {
                ask_neighbours(id);
            }
            rested.set_value(Some(id));
            ahead();
        });
        // Presses made meanwhile go on at once where the way is known.
        drain();
    };
    // The post again, for fresh addresses when its file didn't load, and
    // then `reload` loads the file. The editors stay as they are.
    let refetch = Callback::new(move |reload: Callback<()>| {
        let Some(id) = id.get_untracked() else {
            return;
        };
        let at = generation.get_value();
        let work = flights.carry(api::fetch(move |c| async move { c.post(id).await }));
        spawn_local(async move {
            let Ok(result) = work.await else {
                return;
            };
            if generation.try_get_value() != Some(at) {
                return;
            }
            match result {
                Ok(p) => {
                    let p = Arc::new(p);
                    keep(Arc::clone(&p));
                    post.set(Some(p));
                    reload.try_run(());
                }
                Err(failure) => problem.set(Some(failure)),
            }
        });
    });
    Effect::watch(
        move || id.get(),
        move |id, _, _| match id {
            Some(id) => load(*id),
            None => problem.set(Some(Failure {
                message: String::new(),
                missing: true,
            })),
        },
        true,
    );

    let mode = Memo::new(move |_| {
        let shown = post.with(|p| p.as_ref().map(|p| p.id));
        match (shown, problem.with(Option::is_some)) {
            (Some(shown), true) if Some(shown) != id.get() => Mode::Failed,
            (None, true) => Mode::Failed,
            (None, false) => Mode::Waiting,
            (Some(_), _) => Mode::Ready,
        }
    });
    // Stepped to a post with no copy to show: until it comes, the stage
    // holds its place, and the rest of the page, still the post before's,
    // stands back and takes no presses.
    let arriving = Memo::new(move |_| {
        let wanted = awaited.get();
        mode.get() == Mode::Ready
            && wanted.is_some()
            && wanted == id.get()
            && post.with(|p| p.as_ref().map(|p| p.id)) != wanted
    });

    // What the stage shows: the smaller copy unless the original is wanted.
    let originals = Memo::new(|_| store::prefs().originals);
    let sampled = Memo::new(move |_| {
        post.with(|p| {
            p.as_ref()
                .is_some_and(|p| p.kind != MediaKind::Video && p.sample_url.is_some())
        }) && !original.get()
            && !originals.get()
    });
    let src = Memo::new(move |_| {
        let wanted = !sampled.get();
        post.with(|p| {
            p.as_ref()
                .map(|p| absolute(shown_url(p, wanted)))
                .unwrap_or_default()
        })
    });
    // What the blacklist covers the post with, if anything; nothing of its
    // picture is asked for until Show.
    let covering = Memo::new(move |_| {
        blacklist::track_uncovered();
        let q = q.get();
        post.with(|p| p.as_deref().map(|p| hidden_by(p, &q)).unwrap_or_default())
    });
    let covered = Memo::new(move |_| covering.with(|c| !c.is_empty()));
    // A search may name a tag under an entry, deeper than the post's tags
    // say: where its tags sit in the tree is asked, and the cover follows.
    Effect::new(move |_| {
        if !covered.get() {
            return;
        }
        let q = q.get();
        let wanted = post.with(|p| {
            p.as_deref()
                .filter(|p| !q.trim().is_empty() && !blacklist::uncovered(p.id))
                .map(|p| {
                    blacklist::with_above(|above| {
                        to_look_up(&p.blacklisted, &q, &p.tag_details, above)
                    })
                })
                .unwrap_or_default()
        });
        if !wanted.is_empty() {
            blacklist::look_up(wanted);
        }
    });
    let thumb = Memo::new(move |_| {
        if covered.get() {
            return None;
        }
        post.with(|p| {
            p.as_ref()
                .and_then(|p| p.thumb_url.as_deref())
                .map(absolute)
        })
    });
    // Zooming in, or a screen with more pixels than the copy, brings the original.
    Effect::new(move |_| {
        if !sampled.get() {
            return;
        }
        let grown = zoom.with(Zoom::is_zoomed);
        let sharp_enough = !full.get() || {
            let window = web_sys::window();
            let size = window.as_ref().and_then(|w| {
                let width = w.inner_width().ok()?.as_f64()?;
                let height = w.inner_height().ok()?.as_f64()?;
                Some((width, height))
            });
            let dpr = window.map(|w| w.device_pixel_ratio());
            !post.with_untracked(|p| p.as_ref().is_some_and(|p| needs_original(p, size, dpr)))
        };
        if grown || !sharp_enough {
            original.set(true);
        }
    });

    // Until the neighbours are known, either way may be open.
    let end = move |forward: bool| {
        neighbours.track();
        id.get()
            .is_some_and(|current| way(current, forward) == Some(None))
    };
    let first = Signal::derive(move || end(false));
    let last = Signal::derive(move || end(true));

    let delete = move || {
        let Some(p) = post.get_untracked() else {
            return;
        };
        // Not while the page still shows the post before.
        if busy.get_untracked() || Some(p.id) != id.get_untracked() {
            return;
        }
        busy.set(true);
        action_error.set(None);
        let current = id;
        let id = p.id;
        let next = way(id, true).flatten();
        spawn_local(async move {
            let result = api::call(move |c| async move { c.delete_post(id).await }).await;
            busy.try_set(false);
            match result {
                Ok(()) => {
                    forget(id);
                    gallery::forget_post(id);
                    notify_undo(t!("press-deleted"), t!("press-undo"), move || {
                        trash::undo_delete(vec![id]);
                    });
                    // Only if the page is still on it, and hasn't stepped on
                    // to a post still coming.
                    if post.try_with_untracked(|p| p.as_ref().map(|p| p.id)) == Some(Some(id))
                        && current.try_get_untracked() == Some(Some(id))
                    {
                        match next {
                            Some(next) => step_to(next, true),
                            None => back(),
                        }
                    }
                }
                Err(message) => {
                    action_error.try_set(Some(message));
                }
            }
        });
    };

    let restore = move || {
        let Some(p) = post.get_untracked() else {
            return;
        };
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        action_error.set(None);
        let id = p.id;
        spawn_local(async move {
            // The way the bin's page restores, so the two agree.
            let trash::Restored { back, failed } = trash::restore_posts(vec![id]).await;
            busy.try_set(false);
            if let Some(fresh) = back.into_iter().next() {
                keep(Arc::clone(&fresh));
                post.try_update(|p| {
                    if let Some(p) = p.as_mut().filter(|p| p.id == id) {
                        *p = fresh;
                    }
                });
            } else if let Some(refused) = failed.into_iter().next() {
                action_error.try_set(Some(refused.message));
            }
        });
    };

    // Shows `tally` on post `of`, if the page still shows it.
    let show_vote = move |of: i64, tally: Tally| {
        post.try_update(|p| {
            if let Some(p) = p.as_mut().filter(|p| p.id == of) {
                tally.put(Arc::make_mut(p));
            }
        });
    };
    let send_votes = move || {
        vote_sending.set_value(true);
        spawn_local(async move {
            while let Some((of, ballot)) = vote_wanted.try_get_value().flatten() {
                let result = api::call(move |c| async move {
                    match ballot {
                        Ballot::Like(value) => c.vote(of, value).await,
                        Ballot::Stars(stars) => c.vote_stars(of, stars).await,
                    }
                })
                .await;
                let still = vote_wanted.try_get_value().flatten();
                match result {
                    Ok(fresh) => {
                        let fresh = Arc::new(fresh);
                        keep(Arc::clone(&fresh));
                        gallery::update_post(Arc::clone(&fresh));
                        if still != Some((of, ballot)) {
                            // Pressed again meanwhile: that one goes next,
                            // and a failure puts back what the server has now.
                            if still.is_some_and(|(id, _)| id == of) {
                                vote_before.try_set_value(Some((of, Tally::of(&fresh))));
                            }
                            continue;
                        }
                        vote_wanted.try_set_value(None);
                        vote_before.try_set_value(None);
                        post.try_update(|p| {
                            if let Some(p) = p.as_mut().filter(|p| p.id == of) {
                                *p = fresh;
                            }
                        });
                    }
                    Err(message) => {
                        if still.is_some_and(|(id, _)| id != of) {
                            continue;
                        }
                        vote_wanted.try_set_value(None);
                        if let Some((_, tally)) = vote_before
                            .try_update_value(Option::take)
                            .flatten()
                            .filter(|(id, _)| *id == of)
                        {
                            show_vote(of, tally);
                        }
                        action_error.try_set(Some(t!("vote-failed", reason = message)));
                    }
                }
                break;
            }
            vote_sending.try_set_value(false);
        });
    };
    // Up (`1`) or down (`-1`), or star 1 to 5; pressing the vote already
    // cast takes it back. A guest is asked to sign in first, and comes back
    // here.
    let cast = move |press: Ballot| {
        if instance::guest() {
            instance::ask_sign_in(Some(t!("guest-vote-why")));
            return;
        }
        let Some(p) = post.get_untracked() else {
            return;
        };
        // Not while the page still shows the post before, nor in the bin.
        if Some(p.id) != id.get_untracked() || p.deleted {
            return;
        }
        let ballot = match press {
            Ballot::Like(pressed) => Ballot::Like(next_vote(p.my_vote, pressed)),
            Ballot::Stars(star) => Ballot::Stars(next_stars(p.my_stars, star)),
        };
        let tally = Tally::of(&p);
        if vote_before.get_value().map(|(of, _)| of) != Some(p.id) {
            vote_before.set_value(Some((p.id, tally)));
        }
        show_vote(p.id, tally.after(ballot));
        action_error.set(None);
        vote_wanted.set_value(Some((p.id, ballot)));
        if !vote_sending.get_value() {
            send_votes();
        }
    };
    let vote = Callback::new(move |pressed: i16| cast(Ballot::Like(pressed)));
    let star = Callback::new(move |pressed: u8| cast(Ballot::Stars(pressed)));

    // Anyone signed in may edit a post, unless it's in the recycle bin.
    let editable = Memo::new(move |_| {
        let user = store::session().map(|s| s.user);
        post.with(|p| {
            p.as_ref()
                .is_some_and(|p| may_edit_post(user.as_ref(), p.deleted))
        })
    });
    // Not while the page still shows the post before.
    let here = move || post.with_untracked(|p| p.as_ref().map(|p| p.id)) == id.get_untracked();
    let start_edit = Callback::new(move |()| {
        if here() && editable.get_untracked() {
            editing.set(true);
        }
    });
    let start_people = Callback::new(move |()| {
        if here() && editable.get_untracked() && people_on.get_untracked() {
            // The people who just came are the card's, not the editor's.
            faces.arrived.set(Vec::new());
            people_editing.set(true);
        }
    });
    // The AI finished with the post on the page: its tags and rating as they
    // are now. An editor open on it keeps what is being changed.
    let analysed = StoredValue::new(None::<chrono::DateTime<chrono::Utc>>);
    Effect::new(move |_| {
        let done = crate::analysis::finished();
        let Some(current) = id.get_untracked() else {
            return;
        };
        let Some(latest) = done
            .iter()
            .filter(|d| d.post_id == current)
            .max_by_key(|d| d.at)
        else {
            return;
        };
        if analysed.get_value().is_some_and(|at| at >= latest.at) {
            return;
        }
        analysed.set_value(Some(latest.at));
        if let Some(p) = &latest.post
            && here()
            && !editing.get_untracked()
        {
            post.set(Some(Arc::clone(p)));
        }
    });
    // The post as an editor saved it. Whether the page is still on it.
    let take = move |p: Post| {
        let p = Arc::new(p);
        keep(Arc::clone(&p));
        // The gallery's kept results and the suggestions show the old tags.
        gallery::forget_lists();
        api::forget_tags();
        let here = post.with_untracked(|shown| shown.as_ref().map(|s| s.id)) == Some(p.id);
        if here {
            post.set(Some(p));
        }
        here
    };
    let saved = Callback::new(move |p: Post| {
        if take(p) {
            editing.set(false);
        }
    });
    // The server cuts new faces out a moment after saving: the post is
    // asked for again a few times until it has them all.
    let wait_for_faces = move |id: i64| {
        let at = generation.get_value();
        spawn_local(async move {
            for ms in [1200, 2500, 5000] {
                dom::sleep(ms).await;
                if generation.try_get_value() != Some(at) {
                    return;
                }
                let Ok(p) = api::call(move |c| async move { c.post(id).await }).await else {
                    return;
                };
                if generation.try_get_value() != Some(at) {
                    return;
                }
                let done = !faces_pending(&p);
                let p = Arc::new(p);
                keep(Arc::clone(&p));
                post.try_update(|shown| {
                    if let Some(shown) = shown.as_mut().filter(|s| s.id == id) {
                        *shown = p;
                    }
                });
                if done {
                    return;
                }
            }
        });
    };
    // Asks for a new upload again at 3, 8 and 20 seconds, then every ten
    // while it's under three minutes old (`logic::finding::next_look`),
    // until its people come, the page moves on or someone starts marking
    // them by hand. They come in one after another, their boxes passing
    // over the picture.
    let wait_for_people = move |id: i64, created: DateTime<Utc>| {
        let at = generation.get_value();
        waiting_people.set(true);
        spawn_local(async move {
            let still = move || {
                generation.try_get_value() == Some(at)
                    && people_editing.try_get_untracked() == Some(false)
            };
            let mut looked = 0;
            while let Some(ms) = next_look(looked, Utc::now() - created) {
                looked += 1;
                dom::sleep(ms).await;
                if !still() {
                    break;
                }
                let Ok(p) = api::call(move |c| async move { c.post(id).await }).await else {
                    continue;
                };
                if !still() {
                    break;
                }
                if p.figures.is_empty() {
                    continue;
                }
                let (count, cutting) = (p.figures.len(), faces_pending(&p));
                let p = Arc::new(p);
                keep(Arc::clone(&p));
                gallery::update_post(Arc::clone(&p));
                faces.arrive((0..u64::try_from(count).unwrap_or(0)).collect());
                post.try_update(|shown| {
                    if let Some(shown) = shown.as_mut().filter(|s| s.id == id) {
                        *shown = p;
                    }
                });
                waiting_people.try_set(false);
                if cutting {
                    // After they've come in, or they'd come in again.
                    dom::sleep(4_500).await;
                    if still() {
                        wait_for_faces(id);
                    }
                }
                return;
            }
            if generation.try_get_value() == Some(at) {
                waiting_people.try_set(false);
            }
        });
    };
    Effect::new(move |_| {
        if !people_on.get() || !people_tool.get() {
            return;
        }
        let Some(p) = post.get() else {
            return;
        };
        let fresh = id.get_untracked() == Some(p.id) && waited_for.get_value() != Some(p.id);
        let looked_for = activity::people_looked_for(p.id);
        if fresh && waits_for_people(&p, Utc::now(), true, looked_for) {
            waited_for.set_value(Some(p.id));
            wait_for_people(p.id, p.created_at);
        }
    });
    let people_saved = Callback::new(move |p: Post| {
        let (id, waiting) = (p.id, faces_pending(&p));
        if take(p) {
            people_editing.set(false);
            if waiting {
                wait_for_faces(id);
            }
        }
    });
    // A vote on one of its tags: the lists show the post's tags too.
    let tag_voted = Callback::new(move |p: Post| {
        let p = Arc::new(p);
        keep(Arc::clone(&p));
        gallery::update_post(Arc::clone(&p));
        post.try_update(|shown| {
            if let Some(shown) = shown.as_mut().filter(|s| s.id == p.id) {
                *shown = p;
            }
        });
    });

    // Not while the page still shows the post before, nor one in the bin.
    let share = Callback::new(move |()| {
        let shown = post.with_untracked(|p| p.as_ref().filter(|p| !p.deleted).map(|p| p.id));
        if shown.is_some() && shown == id.get_untracked() {
            sharing.set(shown);
        }
    });
    let reverse = Callback::new(move |at: MenuAt| {
        let shown = post.with_untracked(|p| p.as_deref().filter(|p| offered(p)).map(|p| p.id));
        if shown.is_some() && shown == id.get_untracked() {
            reversing.set(Some(at));
        }
    });

    let open_editor = Callback::new(move |()| {
        if instance::guest() {
            return;
        }
        let offered = post.with_untracked(|p| {
            p.as_ref()
                .and_then(|p| offer(p, video_editing.get_untracked()))
        });
        if here() && offered.is_some() && !media_editing.get_untracked() {
            pause_stage_video();
            editor_leaving.set(false);
            media_editing.set(true);
        }
    });
    // The edit is a new post: the page goes to it, and the notice can take it
    // back.
    let media_saved = Callback::new(move |saved: Saved| {
        media_editing.set(false);
        if saved.binned {
            forget(saved.original);
            gallery::forget_post(saved.original);
        }
        gallery::forget_lists();
        let q = q.get_untracked();
        go.run((route::post(saved.id, &q, None), false));
        let message = if saved.binned {
            t!("editor-saved-binned")
        } else {
            t!("editor-saved")
        };
        let navigate = (*navigate_later).clone();
        notify_undo(message, t!("editor-undo-save"), move || {
            undo_edit(saved, q.clone(), navigate.clone());
        });
    });

    let failed = move || {
        let failure = problem.get().unwrap_or(Failure {
            message: String::new(),
            missing: false,
        });
        let wanted = id.get();
        let gallery_href = move || route::gallery(&q.get());
        if failure.missing {
            let title = move || match wanted {
                Some(id) => t!("post-missing-title", id = id),
                None => t!("notfound-title"),
            };
            view! {
                <div class="center-page">
                    <div class="card empty">
                        <h1 class="break">{title}</h1>
                        <p class="muted">{move || t!("post-missing-body")}</p>
                        <a class="btn" href=gallery_href>
                            {move || t!("notfound-back")}
                        </a>
                    </div>
                </div>
            }
            .into_any()
        } else {
            let retry = Callback::new(move |()| {
                if let Some(id) = id.get_untracked() {
                    load(id);
                }
            });
            view! {
                <div class="page narrow">
                    <ErrorBanner message=failure.message on_retry=retry />
                    <a class="btn tonal" href=gallery_href>
                        <Ico icon=Icon::ArrowBack />
                        {move || t!("notfound-back")}
                    </a>
                </div>
            }
            .into_any()
        }
    };

    let shown = Memo::new(move |_| {
        if arriving.get() {
            return id.get().map(Shown::coming);
        }
        post.with(|p| p.as_deref().map(Shown::of))
    });
    // The cover is the post before's while the next one comes.
    let stage_covered = Memo::new(move |_| covered.get() && !arriving.get());
    // Faces show on a still picture the blacklist doesn't cover. The
    // server cuts an animation's or a video's from a frame the stage may not
    // be showing.
    let on_picture = Memo::new(move |_| {
        !covered.get()
            && !arriving.get()
            && post.with(|p| p.as_ref().is_some_and(|p| p.kind == MediaKind::Image))
    });
    let picture = Picture {
        src: Signal::derive(move || on_picture.get().then(|| src.get())),
        size: Signal::derive(move || shown.with(|s| s.as_ref().and_then(|s| s.size))),
        boxes: on_picture.into(),
        covered: covered.into(),
    };
    let saved_faces = Memo::new(move |_| {
        Arc::new(post.with(|p| {
            p.as_ref()
                .map(|p| p.figures.iter().map(|f| f.face).collect::<Vec<_>>())
                .unwrap_or_default()
        }))
    });
    // A link to the post's people (`#people`) shows the card once it's there.
    let hash = use_location().hash;
    Effect::watch(
        move || (mode.get() == Mode::Ready, hash.get()),
        move |(ready, hash), _, _| {
            if *ready && hash == "#people" {
                request_animation_frame(show_people);
            }
        },
        true,
    );
    let ready = move || {
        let post = Signal::derive(move || post.get());
        view! {
            <div
                class="page post-layout"
                class:full-open=move || full.get()
                class:arriving=move || arriving.get()
            >
                <PostGlow thumb=thumb />
                <TagPress q=q />
                <div class="post-main">
                    <Stage
                        shown=shown
                        src=src
                        thumb=thumb
                        zoom=zoom
                        full=full
                        first=first
                        last=last
                        enter=enter
                        editing=Signal::derive(move || {
                            editing.get() || people_editing.get()
                                || media_editing.get() && !editor_leaving.get()
                                || sharing.with(Option::is_some)
                                || reversing.with(Option::is_some)
                        })
                        on_step=press
                        on_back=Callback::new(move |()| back())
                        on_edit=start_edit
                        on_retry=refetch
                        covered=stage_covered
                        on_loaded=Callback::new(move |key: String| {
                            if let Ok(of) = key.parse::<i64>()
                                && pictured.try_set_value(Some(of)).is_none()
                            {
                                ahead();
                            }
                        })
                        over=ViewFn::from(move || {
                            on_picture
                                .get()
                                .then(|| {
                                    view! {
                                        <FaceLayer
                                            faces=faces
                                            saved=saved_faces
                                            editing=people_editing
                                            zoom=zoom
                                            size=picture.size
                                        />
                                    }
                                })
                        })
                        cover=ViewFn::from(move || {
                            view! {
                                <Cover
                                    entries=covering
                                    on_show=Callback::new(move |()| {
                                        if let Some(id) = post.with_untracked(|p| p.as_ref().map(|p| p.id)) {
                                            blacklist::uncover(id);
                                        }
                                    })
                                />
                            }
                        })
                    />
                    <PostBar
                        post=post
                        stale=arriving
                        busy=busy
                        video_editing=video_editing
                        on_vote=vote
                        on_star=star
                        on_delete=Callback::new(move |()| delete())
                        on_edit_media=open_editor
                        on_share=share
                        on_reverse=reverse
                    />
                    {move || {
                        problem
                            .get()
                            .map(|f| {
                                let retry = Callback::new(move |()| {
                                    if let Some(id) = id.get_untracked() {
                                        load(id);
                                    }
                                });
                                view! { <ErrorBanner message=f.message on_retry=retry /> }
                            })
                    }}
                    {move || action_error.get().map(|message| view! { <ErrorBanner message=message /> })}
                    <Show when=move || post.with(|p| p.as_ref().is_some_and(|p| p.deleted))>
                        <div class="banner warn">
                            <span>{move || t!("post-in-trash")}</span>
                            <button
                                type="button"
                                class="btn tonal"
                                disabled=move || busy.get()
                                on:click=move |_| restore()
                            >
                                <Ico icon=Icon::Restore />
                                {move || t!("trash-restore")}
                            </button>
                        </div>
                    </Show>
                    <Related
                        id=id
                        held=Signal::derive(move || {
                            editing.get() && tags_unsaved.get()
                                || people_editing.get() && people_unsaved.get()
                        })
                        on_open=Callback::new(move |p: Arc<Post>| {
                            keep(p);
                            enter.set(None);
                        })
                    />
                </div>
                <aside class="side" inert=move || arriving.get()>
                    {move || {
                        if editing.get() {
                            post.get_untracked()
                                .map(|p| {
                                    view! {
                                        <EditCard
                                            post=p
                                            current=post
                                            unsaved=tags_unsaved
                                            on_cancel=Callback::new(move |()| editing.set(false))
                                            on_saved=saved
                                        />
                                    }
                                        .into_any()
                                })
                        } else {
                            Some(
                                view! {
                                    <TagsCard
                                        post=post
                                        editable=editable
                                        on_edit=start_edit
                                        on_voted=tag_voted
                                    />
                                }
                                    .into_any(),
                            )
                        }
                    }}
                    <Show when=move || people.get() != PeopleShown::Hidden>
                        <PeopleCard
                            post=post
                            editable=editable
                            editing=people_editing
                            unsaved=people_unsaved
                            kept=Signal::derive(move || people.get() == PeopleShown::Kept)
                            waiting=waiting_people
                            faces=faces
                            picture=picture
                            on_edit=start_people
                            on_cancel=Callback::new(move |()| people_editing.set(false))
                            on_saved=people_saved
                        />
                    </Show>
                    <DetailsCard
                        post=post
                        sampled=sampled
                        on_original=Callback::new(move |()| original.set(true))
                    />
                </aside>
                {move || {
                    if !media_editing.get() {
                        return None;
                    }
                    let p = post.get_untracked()?;
                    let kind = offer(&p, video_editing.get_untracked())?;
                    // The picture the stage already has; a video's own file.
                    let src = match kind {
                        EditKind::Image => src.get_untracked(),
                        EditKind::Video => absolute(&p.file_url),
                    };
                    Some(
                        view! {
                            <EditorSheet
                                post=p
                                kind=kind
                                src=src
                                on_leave=Callback::new(move |()| editor_leaving.set(true))
                                on_close=Callback::new(move |()| media_editing.set(false))
                                on_saved=media_saved
                            />
                        },
                    )
                }}
                {move || {
                    sharing
                        .get()
                        .map(|id| {
                            view! {
                                <ShareSheet
                                    post_ids=vec![id]
                                    on_close=Callback::new(move |()| sharing.set(None))
                                />
                            }
                        })
                }}
                {move || {
                    let at = reversing.get()?;
                    let p = post.get_untracked()?;
                    Some(
                        view! {
                            <ReverseMenu
                                post=p
                                at=at
                                on_close=Callback::new(move |()| reversing.set(None))
                            />
                        },
                    )
                }}
            </div>
        }
    };

    view! {
        {move || match mode.get() {
            Mode::Waiting => {
                view! {
                    <div class="center-page">
                        <Spinner />
                    </div>
                }
                    .into_any()
            }
            Mode::Failed => failed().into_any(),
            Mode::Ready => ready().into_any(),
        }}
    }
}

/// What stands in for a post the blacklist hides: the entries it matched,
/// Show, which uncovers it for the rest of the visit, and the way to the
/// list in Settings.
#[component]
fn Cover(entries: Memo<Vec<String>>, on_show: Callback<()>) -> impl IntoView {
    let chips = move || {
        entries
            .get()
            .into_iter()
            .map(|e| {
                let rated = e.starts_with("rating:");
                view! { <span class="chip" class:rated=rated>{entry_label(&e)}</span> }
            })
            .collect_view()
    };
    view! {
        <div class="cover-body" role="group" aria-label=move || t!("cover-title")>
            <span class="cover-icon" aria-hidden="true">
                <Ico icon=Icon::EyeOff size=28 />
            </span>
            <p class="cover-title">{move || t!("cover-title")}</p>
            <div class="chips cover-entries">{chips}</div>
            <div class="cover-actions">
                <button type="button" class="btn" on:click=move |_| on_show.run(())>
                    <Ico icon=Icon::Eye />
                    {move || t!("cover-show")}
                </button>
                <a class="btn text" href=anchored(Group::Viewing, "blacklist")>
                    {move || t!("cover-edit")}
                </a>
            </div>
        </div>
    }
}

/// Brings the People card into sight, with the focus on its button, for a
/// link that leads to marking the people.
fn show_people() {
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    let Some(card) = doc.get_element_by_id("people") else {
        return;
    };
    let options = web_sys::ScrollIntoViewOptions::new();
    options.set_block(web_sys::ScrollLogicalPosition::Center);
    if !dom::reduced_motion() {
        options.set_behavior(web_sys::ScrollBehavior::Smooth);
    }
    card.scroll_into_view_with_scroll_into_view_options(&options);
    if let Some(button) = card
        .query_selector(".card-head .btn")
        .ok()
        .flatten()
        .and_then(|b| b.dyn_into::<web_sys::HtmlElement>().ok())
    {
        let _ = button.focus();
    }
}

/// What can be done with the post, apart from looking at it: an opinion, what
/// leaves with the file or a link to it, and, away from the rest, the one
/// that removes it. The opinion is a like or a dislike, or on a server that
/// counts stars, one to five of them. A guest's shows the opinions, which
/// ask to sign in, and nothing that changes the post.
#[component]
fn PostBar(
    post: Signal<Option<Arc<Post>>>,
    /// The post before's, while the next one comes: it takes no presses.
    #[prop(into)]
    stale: Signal<bool>,
    busy: RwSignal<bool>,
    video_editing: Signal<bool>,
    on_vote: Callback<i16>,
    on_star: Callback<u8>,
    on_delete: Callback<()>,
    on_edit_media: Callback<()>,
    on_share: Callback<()>,
    on_reverse: Callback<MenuAt>,
) -> impl IntoView {
    let guest = untrack(instance::guest);
    let stars = Memo::new(|_| instance::stars());
    let shown = Memo::new(move |_| post.with(Option::is_some));
    let deleted = Memo::new(move |_| post.with(|p| p.as_ref().is_some_and(|p| p.deleted)));
    // Its own part of the bar, so the stars keep the focus as a vote
    // changes the post.
    let opinion = move || {
        if !shown.get() {
            return None;
        }
        if stars.get() {
            let read = move |f: fn(&Post) -> u8| move || post.with(|p| p.as_deref().map_or(0, f));
            return Some(
                view! {
                    <StarVote
                        mine=Signal::derive(read(|p| p.my_stars))
                        stars=Signal::derive(move || post.with(|p| p.as_ref().and_then(|p| p.stars)))
                        votes=Signal::derive(move || post.with(|p| p.as_ref().map_or(0, |p| p.votes)))
                        disabled=deleted
                        on_press=on_star
                    />
                }
                .into_any(),
            );
        }
        let likes = move || {
            let p = post.get()?;
            let (up, down) = (p.my_vote > 0, p.my_vote < 0);
            let deleted = p.deleted;
            Some(view! {
                <button
                    type="button"
                    class="icon-btn"
                    class:on=up
                    disabled=deleted
                    aria-pressed=up.to_string()
                    title=move || t!("post-upvote")
                    aria-label=move || t!("post-upvote")
                    on:click=move |_| on_vote.run(1)
                >
                    <Ico icon=Icon::ThumbUp />
                </button>
                <span class="score" title=move || t!("post-score")>
                    {p.score}
                </span>
                <button
                    type="button"
                    class="icon-btn"
                    class:on=down
                    disabled=deleted
                    aria-pressed=down.to_string()
                    title=move || t!("post-downvote")
                    aria-label=move || t!("post-downvote")
                    on:click=move |_| on_vote.run(-1)
                >
                    <Ico icon=Icon::ThumbDown />
                </button>
            })
        };
        Some(
            view! {
                <div class="vote" role="group" aria-label=move || t!("post-votes")>
                    {likes}
                </div>
            }
            .into_any(),
        )
    };
    let bar = move || {
        let p = post.get()?;
        let deleted = p.deleted;
        let edit = offer(&p, video_editing.get())
            .filter(|_| !guest)
            .map(|kind| {
                let icon = match kind {
                    EditKind::Video => Icon::Cut,
                    EditKind::Image => Icon::Crop,
                };
                let label = move || match kind {
                    EditKind::Video => t!("editor-video-short"),
                    EditKind::Image => t!("editor-image-short"),
                };
                view! {
                    <button
                        type="button"
                        class="icon-btn"
                        title=move || t!("editor-open")
                        aria-label=move || t!("editor-open")
                        aria-haspopup="dialog"
                        on:click=move |_| on_edit_media.run(())
                    >
                        <Ico icon=icon />
                        <span class="bar-label">{label}</span>
                    </button>
                }
            });
        let share = (!deleted).then(|| {
            view! {
                <button
                    type="button"
                    class="icon-btn"
                    title=move || t!("share-button")
                    aria-label=move || t!("share-button")
                    aria-haspopup="dialog"
                    on:click=move |_| on_share.run(())
                >
                    <Ico icon=Icon::Share />
                    <span class="bar-label">{move || t!("share-button")}</span>
                </button>
            }
        });
        let reverse = offered(&p).then(|| {
            view! {
                <button
                    type="button"
                    class="icon-btn"
                    title=move || t!("reverse-title")
                    aria-label=move || t!("reverse-title")
                    aria-haspopup="menu"
                    on:click=move |e| {
                        if let Some(button) = e
                            .current_target()
                            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                        {
                            on_reverse.run(beside(&button));
                        }
                    }
                >
                    <Ico icon=Icon::Search />
                    <span class="bar-label">{move || t!("reverse-button")}</span>
                </button>
            }
        });
        let remove = (!deleted && !guest).then(|| {
            view! {
                <button
                    type="button"
                    class="icon-btn danger bar-delete"
                    title=move || t!("post-delete-title")
                    aria-label=move || t!("post-delete")
                    disabled=move || busy.get()
                    on:click=move |_| on_delete.run(())
                >
                    <Ico icon=Icon::Delete />
                </button>
            }
        });
        Some(view! {
            <div class="bar-acts">
                <DownloadLink
                    href=absolute(&p.file_url)
                    name=download_name(&p.sha256, &p.file_url, &p.mime)
                />
                {share}
                {reverse}
                {edit}
            </div>
            {remove}
        })
    };
    view! {
        <div
            class="post-bar glass float"
            class:starred=move || stars.get()
            inert=move || stale.get()
            role="toolbar"
            aria-label=move || t!("post-actions")
        >
            {opinion}
            {bar}
        </div>
    }
}

/// Takes an edit back from the notice after saving: the original comes out of
/// the recycle bin, the edited copy is deleted for good, and the original
/// shows again if the copy is still on the screen.
fn undo_edit(saved: Saved, q: String, navigate: impl Fn(&str, NavigateOptions) + 'static) {
    spawn_local(async move {
        if saved.binned {
            let trash::Restored { failed, .. } = trash::restore_posts(vec![saved.original]).await;
            if let Some(refused) = failed.into_iter().next() {
                notify(refused.message);
                return;
            }
        }
        // For good: left in the bin, the same edit would be a duplicate the
        // next time. If the purge fails, it just stays in the bin.
        let copy = saved.id;
        match api::call(move |c| async move { c.delete_post(copy).await }).await {
            Ok(()) => {
                let _ = api::call(move |c| async move { c.purge_post(copy).await }).await;
            }
            // The copy is still there, and still shown.
            Err(message) => {
                notify(message);
                return;
            }
        }
        forget(copy);
        gallery::forget_post(copy);
        gallery::forget_lists();
        let on_copy = web_sys::window()
            .and_then(|w| w.location().pathname().ok())
            .is_some_and(|path| path == format!("/post/{copy}"));
        if on_copy {
            let options = NavigateOptions {
                replace: true,
                ..NavigateOptions::default()
            };
            navigate(&route::post(saved.original, &q, None), options);
        }
    });
}
