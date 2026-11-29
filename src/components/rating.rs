//! Picking a rating: four segments side by side, or a drop-down where room
//! is short.

use leptos::prelude::*;
use starbooru_core::Rating;

use super::icons::{Ico, Icon};
use super::select::Choice;
use crate::pages::rating_label;

/// The four ratings, one of them chosen.
#[component]
pub fn RatingPicker(value: RwSignal<Rating>) -> impl IntoView {
    let choices = Rating::ALL
        .into_iter()
        .map(|r| {
            let on = move || value.get() == r;
            view! {
                <button
                    type="button"
                    role="radio"
                    class="seg"
                    class:on=on
                    aria-checked=move || if on() { "true" } else { "false" }
                    on:click=move |_| value.set(r)
                >
                    {move || rating_label(r)}
                </button>
            }
        })
        .collect_view();
    view! {
        <div class="segmented" role="radiogroup" aria-label=move || t!("rating")>
            {choices}
        </div>
    }
}

/// A rating for uploads, which can be left unchosen: then, while the AI
/// tags them (`ai`), its first segment says the AI rates them; without the
/// AI they are safe, and Safe shows chosen.
#[component]
pub fn UploadRatingPicker(value: RwSignal<Option<Rating>>, ai: Signal<bool>) -> impl IntoView {
    let shown = move || value.get().or_else(|| (!ai.get()).then_some(Rating::Safe));
    let choices = Rating::ALL
        .into_iter()
        .map(|r| {
            let on = move || shown() == Some(r);
            view! {
                <button
                    type="button"
                    role="radio"
                    class="seg"
                    class:on=on
                    aria-checked=move || if on() { "true" } else { "false" }
                    on:click=move |_| value.set(Some(r))
                >
                    {move || rating_label(r)}
                </button>
            }
        })
        .collect_view();
    view! {
        <div class="segmented" role="radiogroup" aria-label=move || t!("rating")>
            <Show when=move || ai.get()>
                <button
                    type="button"
                    role="radio"
                    class="seg seg-ai"
                    class:on=move || value.get().is_none()
                    aria-checked=move || if value.get().is_none() { "true" } else { "false" }
                    title=move || t!("rating-ai-hint")
                    on:click=move |_| value.set(None)
                >
                    <Ico icon=Icon::Sparkle size=16 />
                    {move || t!("rating-ai")}
                </button>
            </Show>
            {choices}
        </div>
    }
}

/// The value of an upload rating in a drop-down: empty for the AI's.
pub fn upload_rating_value(rating: Option<Rating>, ai: bool) -> String {
    match rating {
        Some(r) => r.as_str().to_owned(),
        None if ai => String::new(),
        None => Rating::Safe.as_str().to_owned(),
    }
}

/// The ratings for uploads as a drop-down's choices, after the AI's when it
/// tags them.
pub fn upload_rating_choices(ai: bool) -> Vec<Choice> {
    let mut choices = Vec::new();
    if ai {
        choices.push(Choice::new("", t!("rating-ai-choice")));
    }
    choices.extend(rating_choices());
    choices
}

/// What an unchosen upload rating comes to, in words.
pub fn unchosen_rating_label(ai: bool) -> String {
    if ai {
        t!("rating-ai-choice")
    } else {
        rating_label(Rating::Safe)
    }
}

/// The ratings as the choices of a drop-down.
pub fn rating_choices() -> Vec<Choice> {
    Rating::ALL
        .into_iter()
        .map(|r| Choice::new(r.as_str(), rating_label(r)))
        .collect()
}

/// The same, after a first choice with no rating of its own that goes with
/// the rest: `usual` says which rating that is.
pub fn own_rating_choices(usual: String) -> Vec<Choice> {
    let mut choices = vec![Choice::new("", usual)];
    choices.extend(rating_choices());
    choices
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item_can_go_with_the_rest_or_have_its_own_rating() {
        let choices = own_rating_choices("Same as the rest (safe)".into());
        assert_eq!(choices.len(), Rating::ALL.len() + 1);
        assert_eq!(choices.first().map(|c| c.value.as_str()), Some(""));
        assert_eq!(Rating::parse(""), None);
        for (choice, rating) in choices.iter().skip(1).zip(Rating::ALL) {
            assert_eq!(Rating::parse(&choice.value), Some(rating));
        }
    }

    #[test]
    fn an_upload_rating_is_left_to_the_ai_only_while_it_tags() {
        assert_eq!(upload_rating_choices(true).len(), Rating::ALL.len() + 1);
        assert_eq!(upload_rating_choices(false).len(), Rating::ALL.len());
        assert_eq!(upload_rating_value(None, true), "");
        // Without the AI an unchosen rating is safe, and shows so.
        assert_eq!(upload_rating_value(None, false), "safe");
        assert_eq!(
            upload_rating_value(Some(Rating::Explicit), true),
            "explicit"
        );
    }
}
