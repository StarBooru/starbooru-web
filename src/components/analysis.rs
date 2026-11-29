//! That the AI is looking at a new post, and how far along it is: a ring
//! that fills as the time it usually takes goes by, and turns into a plain
//! spinning arc once that time is up, as it is nearly done. A tick shows for
//! a moment when it has finished.

use leptos::prelude::*;

use super::icons::{Ico, Icon};
use crate::analysis;
use crate::logic::analysis::Stage;

/// Where a post is with the AI, for what shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Stage(Stage),
    Done,
}

fn shown(id: i64) -> Option<Shown> {
    analysis::of(id)
        .map(Shown::Stage)
        .or_else(|| analysis::just_finished(id).then_some(Shown::Done))
}

fn stage_name(shown: Shown) -> &'static str {
    match shown {
        Shown::Stage(Stage::Waiting { .. }) => "waiting",
        Shown::Stage(Stage::Running { .. }) => "running",
        Shown::Stage(Stage::Finishing) => "finishing",
        Shown::Done => "done",
    }
}

/// What the ring says, in words.
fn said(shown: Shown) -> String {
    match shown {
        Shown::Stage(Stage::Waiting { ahead: 0 }) => t!("ai-analysis-next"),
        Shown::Stage(Stage::Waiting { ahead }) => t!("ai-analysis-waiting", count = ahead),
        Shown::Stage(Stage::Running { percent }) => t!("ai-analysis-running", percent = percent),
        Shown::Stage(Stage::Finishing) => t!("ai-analysis-finishing"),
        Shown::Done => t!("ai-analysis-done"),
    }
}

/// The same, short, for a tile.
fn said_short(shown: Shown) -> String {
    match shown {
        Shown::Stage(Stage::Waiting { ahead: 0 }) => t!("ai-analysis-short-next"),
        Shown::Stage(Stage::Waiting { ahead }) => t!("ai-analysis-short-waiting", count = ahead),
        Shown::Stage(Stage::Running { percent }) => {
            t!("ai-analysis-short-running", percent = percent)
        }
        Shown::Stage(Stage::Finishing) => t!("ai-analysis-short-finishing"),
        Shown::Done => t!("ai-analysis-short-done"),
    }
}

/// The ring itself: filled to `percent` while it runs.
#[component]
fn Ring(#[prop(into)] shown: Signal<Option<Shown>>, size: u32) -> impl IntoView {
    let percent = move || match shown.get() {
        Some(Shown::Stage(Stage::Running { percent })) => percent,
        Some(Shown::Stage(Stage::Finishing) | Shown::Done) => 100,
        _ => 0,
    };
    let icon = move || {
        if shown.get() == Some(Shown::Done) {
            view! { <Ico icon=Icon::Check size=size * 2 / 3 /> }.into_any()
        } else {
            view! { <Ico icon=Icon::Sparkle size=size / 2 /> }.into_any()
        }
    };
    view! {
        <span
            class="ai-ring"
            data-stage=move || shown.get().map(stage_name)
            style=move || format!("--p: {}; --size: {size}px", percent())
            aria-hidden="true"
        >
            <svg class="ai-ring-arc" viewBox="0 0 36 36">
                <circle class="ai-ring-track" cx="18" cy="18" r="15.5" />
                <circle class="ai-ring-fill" cx="18" cy="18" r="15.5" pathLength="100" />
            </svg>
            {icon}
        </span>
    }
}

/// The ring alone, over a gallery tile's corner, while the AI looks at its
/// post and for a moment after.
#[component]
pub fn AnalysisBadge(post_id: i64) -> impl IntoView {
    let state = Memo::new(move |_| shown(post_id));
    move || {
        state.get().map(|now| {
            view! {
                <span class="ai-badge" title=move || state.get().map(said).unwrap_or_default()>
                    <Ring shown=Signal::derive(move || state.get()) size=26 />
                    <span class="visually-hidden">{said(now)}</span>
                </span>
            }
        })
    }
}

/// The ring with what it means in words, while the AI looks at post `id`
/// and for a moment after: over the viewer's tags, and `short` on an
/// upload's tile.
#[component]
pub fn AnalysisLine(
    #[prop(into)] post_id: Signal<Option<i64>>,
    #[prop(optional)] short: bool,
) -> impl IntoView {
    let state = Memo::new(move |_| post_id.get().and_then(shown));
    // Said aloud only when the stage changes, not at every percent.
    let spoken = Memo::new(move |_| {
        state.get().map(|s| match s {
            Shown::Stage(Stage::Running { .. }) => t!("ai-analysis-started"),
            other => said(other),
        })
    });
    let progress = move || match state.get() {
        Some(Shown::Stage(Stage::Running { percent })) => Some(percent.to_string()),
        _ => None,
    };
    move || {
        state.get().map(|_| {
            view! {
                <div
                    class="ai-line"
                    data-stage=move || state.get().map(stage_name)
                    role="progressbar"
                    aria-valuemin="0"
                    aria-valuemax="100"
                    aria-valuenow=progress
                    aria-label=move || t!("ai-analysis")
                >
                    <Ring shown=Signal::derive(move || state.get()) size=24 />
                    // The words are the ring's: what the bar and the status
                    // below say aloud.
                    <span
                        class="ai-line-text"
                        aria-hidden="true"
                        title=move || state.get().map(said)
                    >
                        {move || state.get().map(|s| if short { said_short(s) } else { said(s) })}
                    </span>
                    <span class="visually-hidden" role="status">{move || spoken.get()}</span>
                </div>
            }
        })
    }
}

/// How far along a tag suggestion is, from when it was asked and what one
/// takes here: the button's words while it works.
pub fn suggest_said(stage: Stage) -> String {
    match stage {
        Stage::Running { percent } => t!("ai-suggest-running", percent = percent),
        _ => t!("ai-analysis-finishing"),
    }
}
