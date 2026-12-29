//! Lists the user puts in order: rows dragged by hand, the others making room
//! as if the row were dropped, or moved with the arrow keys on their grip.

use leptos::prelude::*;
use web_sys::wasm_bindgen::JsCast;

/// Moves the item at `from` so that it ends at `to`.
pub fn move_item<T>(list: &mut Vec<T>, from: usize, to: usize) {
    if from < list.len() && to < list.len() {
        let item = list.remove(from);
        list.insert(to, item);
    }
}

/// Where the item at `at` is shown while the one at `from` is dragged over
/// `to`: as if it were dropped there.
pub fn previewed(at: usize, from: usize, to: usize) -> usize {
    if at == from {
        to
    } else if from < at && at <= to {
        at - 1
    } else if to <= at && at < from {
        at + 1
    } else {
        at
    }
}

/// A row's place at rest, relative to its list.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Slot {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

/// Same line, whatever the rounding.
fn level(a: f64, b: f64) -> bool {
    (a - b).abs() < 2.0
}

/// The row a pointer is over, or the nearest one before it.
fn slot_at(slots: &[Slot], x: f64, y: f64) -> usize {
    let line = slots
        .iter()
        .rev()
        .find(|s| s.y <= y)
        .or(slots.first())
        .map_or(0.0, |s| s.y);
    let on_line = || slots.iter().enumerate().filter(|(_, s)| level(s.y, line));
    on_line()
        .rfind(|(_, s)| s.x <= x)
        .or_else(|| on_line().next())
        .map_or(0, |(i, _)| i)
}

/// How far the row at `at` moves while the one at `from` is over `to`.
fn shift(slots: &[Slot], at: usize, from: usize, to: usize) -> (f64, f64) {
    let (Some(first), Some(own)) = (slots.first(), slots.get(at)) else {
        return (0.0, 0.0);
    };
    let mut order: Vec<usize> = (0..slots.len()).collect();
    move_item(&mut order, from, to);
    let before = order.iter().take_while(|i| **i != at);
    let one_column = slots.windows(2).all(|w| !level(w[0].y, w[1].y));
    let one_line = slots.iter().all(|s| level(s.y, first.y));
    if one_column {
        let gap = slots
            .get(1)
            .map_or(0.0, |second| second.y - first.y - first.height);
        let y: f64 = before.map(|i| slots[*i].height + gap).sum();
        (0.0, first.y + y - own.y)
    } else if one_line {
        let gap = slots
            .get(1)
            .map_or(0.0, |second| second.x - first.x - first.width);
        let x: f64 = before.map(|i| slots[*i].width + gap).sum();
        (first.x + x - own.x, 0.0)
    } else {
        let place = slots[previewed(at, from, to)];
        (place.x - own.x, place.y - own.y)
    }
}

/// What a list shares with its rows.
#[derive(Clone, Copy)]
struct Sorting {
    list: NodeRef<leptos::html::Ol>,
    /// The row dragged, and the place it is over (none: outside the list).
    dragged: RwSignal<Option<usize>>,
    target: RwSignal<Option<usize>>,
    /// The rows when the drag started; they are only shifted meanwhile.
    slots: StoredValue<Vec<Slot>>,
    compact: bool,
    on_move: Callback<(usize, usize)>,
}

impl Sorting {
    fn rows(&self) -> Vec<web_sys::Element> {
        let Some(Some(list)) = self.list.try_get_untracked() else {
            return Vec::new();
        };
        let children = list.children();
        (0..children.length())
            .filter_map(|i| children.item(i))
            .filter(|el| el.class_list().contains("sort-row"))
            .collect()
    }

    fn measure(&self) -> Vec<Slot> {
        let Some(list) = self.list.get_untracked() else {
            return Vec::new();
        };
        let origin = list.get_bounding_client_rect();
        self.rows()
            .iter()
            .map(|row| {
                let rect = row.get_bounding_client_rect();
                Slot {
                    x: rect.left() - origin.left(),
                    y: rect.top() - origin.top(),
                    width: rect.width(),
                    height: rect.height(),
                }
            })
            .collect()
    }

    fn end(&self) {
        // the move may have taken the list away
        let _ = self.dragged.try_set(None);
        let _ = self.target.try_set(None);
    }

    /// Moves by key, keeping the focus on the row's grip, `label`led: the page
    /// may have built the whole list again.
    fn nudge(self, from: usize, to: usize, label: String) {
        self.on_move.run((from, to));
        request_animation_frame(move || {
            let in_list = self
                .rows()
                .get(to)
                .and_then(|row| row.query_selector(".grip").ok().flatten());
            let grip = in_list.or_else(|| {
                let grips = document().query_selector_all(".grip").ok()?;
                (0..grips.length())
                    .filter_map(|i| grips.get(i)?.dyn_into::<web_sys::Element>().ok())
                    .find(|el| el.get_attribute("aria-label").as_ref() == Some(&label))
            });
            if let Some(grip) = grip.and_then(|el| el.dyn_into::<web_sys::HtmlElement>().ok()) {
                let _ = grip.focus();
            }
        });
    }
}

/// An ordered list whose [`SortRow`]s are moved by the user: `on_move(from,
/// to)` changes the order. Other `li` may follow the rows (one adding to it).
#[component]
pub fn SortList(
    #[prop(optional)] class: &'static str,
    /// Its style folds the rows while one is dragged (`.sorting`): tall ones.
    #[prop(optional)]
    compact: bool,
    #[prop(into)] on_move: Callback<(usize, usize)>,
    children: Children,
) -> impl IntoView {
    let sorting = Sorting {
        list: NodeRef::new(),
        dragged: RwSignal::new(None),
        target: RwSignal::new(None),
        slots: StoredValue::new(Vec::new()),
        compact,
        on_move,
    };
    let Sorting {
        list,
        dragged,
        target,
        slots,
        compact: _,
        on_move: _,
    } = sorting;
    let over = move |ev: &web_sys::DragEvent| {
        let (Some(_), Some(list)) = (dragged.get_untracked(), list.get_untracked()) else {
            return;
        };
        ev.prevent_default();
        // folding: measured in a moment
        if slots.with_value(Vec::is_empty) {
            return;
        }
        let origin = list.get_bounding_client_rect();
        let x = f64::from(ev.client_x()) - origin.left();
        let y = f64::from(ev.client_y()) - origin.top();
        let at = slots.with_value(|slots| slot_at(slots, x, y));
        if target.get_untracked() != Some(at) {
            target.set(Some(at));
        }
    };
    // by position: a row shifting under the pointer is left too
    let leave = move |ev: web_sys::DragEvent| {
        let inside = list.get_untracked().is_some_and(|list| {
            let rect = list.get_bounding_client_rect();
            let (x, y) = (f64::from(ev.client_x()), f64::from(ev.client_y()));
            (rect.left()..rect.right()).contains(&x) && (rect.top()..rect.bottom()).contains(&y)
        });
        if !inside {
            target.set(None);
        }
    };
    let drop = move |ev: web_sys::DragEvent| {
        over(&ev);
        let moved = dragged.get_untracked().zip(target.get_untracked());
        sorting.end();
        if let Some((from, to)) = moved.filter(|(from, to)| from != to) {
            on_move.run((from, to));
        }
    };
    provide_context(sorting);
    view! {
        <ol node_ref=list class=format!("sort-list {class}")
            class:sorting=move || dragged.with(Option::is_some)
            class:previewing=move || target.with(Option::is_some)
            on:dragover=move |ev| over(&ev) on:dragleave=leave on:drop=drop>
            {children()}
        </ol>
    }
}

/// The place a row is shown at, its drag included.
#[derive(Clone, Copy)]
pub struct Place(pub Memo<usize>);

/// A row of a [`SortList`], after its grip. The whole row is grabbed, or only
/// its grip (`by_grip`: rows holding fields, whose text is selected by
/// dragging). [`Place`] is in its context.
#[component]
pub fn SortRow(
    /// Its place in the list.
    #[prop(into)]
    at: Signal<usize>,
    /// What it is, for screen readers.
    #[prop(into)]
    name: Signal<String>,
    #[prop(optional)] class: &'static str,
    #[prop(optional)] by_grip: bool,
    /// Not the user's to move now: no grip.
    #[prop(optional, into)]
    fixed: Signal<bool>,
    children: Children,
) -> impl IntoView {
    let sorting = expect_context::<Sorting>();
    let Sorting {
        list: _,
        dragged,
        target,
        slots,
        compact,
        on_move: _,
    } = sorting;
    let row = NodeRef::<leptos::html::Li>::new();
    let grip = NodeRef::<leptos::html::Span>::new();
    let label = Memo::new(move |_| format!("Move {}", name.get()));
    let preview = Memo::new(move |_| dragged.get().zip(target.get()));
    let shown = Memo::new(move |_| {
        let at = at.get();
        preview
            .get()
            .map_or(at, |(from, to)| previewed(at, from, to))
    });
    provide_context(Place(shown));
    let start = move |ev: web_sys::DragEvent| {
        let on_grip = grip.get_untracked().is_some_and(|grip| {
            ev.target()
                .and_then(|t| t.dyn_into::<web_sys::Node>().ok())
                .is_some_and(|t| grip.contains(Some(&t)))
        });
        if by_grip && !on_grip {
            return;
        }
        let from = at.get_untracked();
        if compact {
            slots.set_value(Vec::new());
            // a page changed during this event would end the drag
            set_timeout(
                move || {
                    let _ = dragged.try_set(Some(from));
                    request_animation_frame(move || {
                        if let Some(Some(row)) = row.try_get_untracked() {
                            row.scroll_into_view_with_bool(false);
                            slots.set_value(sorting.measure());
                        }
                    });
                },
                std::time::Duration::ZERO,
            );
        } else {
            slots.set_value(sorting.measure());
            dragged.set(Some(from));
        }
        if let Some(dt) = ev.data_transfer() {
            dt.set_effect_allowed("move");
            let _ = dt.set_data("text/plain", &name.get_untracked());
            // the whole row, also when its grip or a link of it was grabbed
            if let Some(el) = row.get_untracked().filter(|_| !compact) {
                dt.set_drag_image(&el, 12, 12);
            }
        }
    };
    let key = move |ev: web_sys::KeyboardEvent| {
        let from = at.get_untracked();
        match ev.key().as_str() {
            "ArrowUp" | "ArrowLeft" => {
                ev.prevent_default();
                if from > 0 {
                    sorting.nudge(from, from - 1, label.get_untracked());
                }
            }
            "ArrowDown" | "ArrowRight" => {
                ev.prevent_default();
                if from + 1 < sorting.rows().len() {
                    sorting.nudge(from, from + 1, label.get_untracked());
                }
            }
            _ => {}
        }
    };
    view! {
        <li node_ref=row class=format!("sort-row {class}") draggable=move || (!by_grip && !fixed.get()).then_some("true")
            class:dragged=move || dragged.get() == Some(at.get())
            style:transform=move || {
                let (from, to) = preview.get()?;
                let (x, y) = slots.with_value(|slots| shift(slots, at.get(), from, to));
                (x != 0.0 || y != 0.0).then(|| format!("translate({x}px, {y}px)"))
            }
            on:dragstart=start
            on:dragend=move |_| sorting.end()>
            <Show when=move || !fixed.get()>
                // not a button: some browsers do not drag those
                <span node_ref=grip class="grip" role="button" tabindex="0" draggable="true"
                    title="Drag to reorder, or press the arrow keys"
                    aria-label=move || label.get()
                    on:keydown=key>"⠿"</span>
            </Show>
            {children()}
        </li>
    }
}

/// The last row of a list the user adds to.
#[component]
pub fn AddRow(#[prop(into)] label: String, #[prop(into)] on_add: Callback<()>) -> impl IntoView {
    view! {
        <button type="button" class="add-row" on:click=move |_| on_add.run(())>
            <span class="plus" aria-hidden="true">"+"</span>{label}
        </button>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_make_room_as_if_dropped() {
        for (from, to) in [(0, 2), (3, 1), (2, 2), (1, 3)] {
            let rows = ["a", "b", "c", "d"];
            let mut dropped = rows.to_vec();
            move_item(&mut dropped, from, to);
            let mut shown = [""; 4];
            for (at, row) in rows.iter().enumerate() {
                shown[previewed(at, from, to)] = row;
            }
            assert_eq!(shown.to_vec(), dropped, "{from} over {to}");
        }
        let mut list = vec!["a"];
        move_item(&mut list, 0, 5);
        assert_eq!(list, ["a"]);
    }

    fn slot(x: f64, y: f64, width: f64, height: f64) -> Slot {
        Slot {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn rows_of_any_height_stack_without_overlap() {
        // heights 10, 30, 20, 5 px apart
        let slots = [
            slot(0.0, 0.0, 50.0, 10.0),
            slot(0.0, 15.0, 50.0, 30.0),
            slot(0.0, 50.0, 50.0, 20.0),
        ];
        // the first one dropped last: 30, 20, 10
        assert_eq!(shift(&slots, 1, 0, 2), (0.0, -15.0));
        assert_eq!(shift(&slots, 2, 0, 2), (0.0, -15.0));
        assert_eq!(shift(&slots, 0, 0, 2), (0.0, 60.0));
        assert_eq!(slot_at(&slots, 10.0, 48.0), 1);
        assert_eq!(slot_at(&slots, 10.0, 500.0), 2);
        assert_eq!(slot_at(&slots, 10.0, -5.0), 0);
    }

    #[test]
    fn chips_on_a_line_and_on_two() {
        let line = [slot(0.0, 0.0, 40.0, 20.0), slot(45.0, 0.0, 80.0, 20.0)];
        assert_eq!(shift(&line, 0, 0, 1), (85.0, 0.0));
        assert_eq!(shift(&line, 1, 0, 1), (-45.0, 0.0));
        assert_eq!(slot_at(&line, 60.0, 5.0), 1);
        let wrapped = [
            slot(0.0, 0.0, 40.0, 20.0),
            slot(45.0, 0.0, 80.0, 20.0),
            slot(0.0, 25.0, 40.0, 20.0),
        ];
        assert_eq!(slot_at(&wrapped, 60.0, 5.0), 1);
        assert_eq!(slot_at(&wrapped, 60.0, 30.0), 2);
        assert_eq!(shift(&wrapped, 2, 2, 0), (0.0, -25.0));
    }
}
