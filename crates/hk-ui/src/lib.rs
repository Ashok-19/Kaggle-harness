//! hk-ui: iced 0.14 widgets for the hk desktop app's transcript.
//!
//! iced 0.14 has no selectable rich text and no virtual list, and the stock markdown widget is
//! parsed and laid out again on every update. This crate closes those gaps with one model and
//! one widget.
//!
//! # Model: [`Transcript`]
//!
//! Owned by the app and mutated from `update`. Items are [`ItemContent`]: `Markdown`
//! (assistant text), `User` (right-aligned bubble), `Tool` (one muted line that expands),
//! `Card` (result card with fixed-width digits) and `Divider` ("since you last looked").
//!
//! | Area | API |
//! |---|---|
//! | Items | `push`, `extend`, `insert` (keeps the view in place), `remove`, `replace`, `len`, `id`, `index_of`, `content` |
//! | Streaming | `stream_push` / `stream_begin(i)`, `stream_append(i, text)` (cheap, laid out once per frame), `stream_end(i)`; [`StreamBatcher`] to coalesce chunks at the source |
//! | Groups / filters | `set_expanded(i, bool)`, `set_all_tools_expanded(bool)`, `set_role_filter(mask of Role bits)` |
//! | Divider | `set_divider(index, label)`, `clear_divider()` |
//! | Viewport | `is_following`, `new_below` ("N new ↓"), `jump_to_bottom`, `scroll_to_item`, `scroll_by`, `scroll_state` / `restore_scroll` (item-relative, exact in the first frame) |
//! | Selection | `selection`, `set_selection`, `select_all`, `clear_selection`, `selected_text(CopyFormat::{Plain, Markdown})`, `item_text(i, fmt)` (copy message) |
//! | Find | `find(query) -> count` (whole transcript), `find_next` / `find_prev -> (current, total)`, `find_status`, `find_clear` |
//! | Look / power | `set_style(Style)`, `set_zoom(f32)`, `set_power(PowerSettings)`, `reduce_motion()`, `on_battery()` |
//! | Diagnostics | `stats()`, `prepare()`, `set_viewport()`, `wait_idle()` (tests and benches) |
//!
//! # Widget: [`TranscriptView`]
//!
//! `transcript_view(&transcript).on_link(Message::Link)` in `view`. It fills its space, centres
//! a column of at most `Style::column_width`, and handles by itself, without messages:
//! wheel and scrollbar drag; drag-select within and across items (autoscroll past the edges);
//! double-click word, triple-click block, Shift+click extend; Shift+arrows/Home/End; Ctrl+A
//! (when focused by a click); Ctrl+C plain text, Ctrl+Shift+C markdown; the X11 primary
//! selection on release; a Copy button on hovered code blocks; tool-line expand on click; the
//! "N new ↓" pill; PageUp/PageDown/Ctrl+Home/Ctrl+End. Clicking a URL or an id such as
//! `exp-0042` publishes `on_link(Link)`.
//!
//! # How it stays fast
//!
//! - **Virtualisation**: heights live in a Fenwick tree; the viewport is an anchor (item,
//!   offset), so replacing an estimated height by a measured one never moves what is on screen.
//! - **Off-thread shaping**: a worker parses markdown and shapes text (cosmic-text, through
//!   iced's font system) for items around the viewport, scroll direction first, into an LRU
//!   cache keyed by item revision and layout generation (width, zoom, style). When idle it
//!   builds the find index. Only a visible item the worker has not reached is shaped on the UI
//!   thread.
//! - **Streaming**: finished paragraphs are frozen into shared segments; each frame re-parses
//!   and re-shapes only the paragraph being written, once, however many appends arrived.
//! - **Idle**: no timers or polling; frames are drawn only for input, app messages and
//!   animations (none when reduce-motion is on). On battery, redraws from scrolling are
//!   capped (60 fps by default).
//!
//! ```ignore
//! struct App { t: hk_ui::Transcript }
//! // update:
//! app.t.push(ItemContent::Markdown("## Hello".into()));
//! let i = app.t.stream_push();         // start a streamed assistant message
//! app.t.stream_append(i, "more text"); // cheap; laid out once per frame
//! app.t.find("fold");                  // whole-transcript match count
//! // view:
//! hk_ui::transcript_view(&app.t).on_link(Message::Link).into()
//! ```

pub mod doc;
pub mod find;
pub mod heights;
pub mod highlight;
pub mod layout;
pub mod motion;
pub mod power;
pub mod selection;
pub mod stream;
pub mod style;
pub mod tip;
pub mod viz;
mod transcript;
mod widget;
mod worker;

pub use doc::{Call, Card, Field, ItemContent, Link, Role, Section, Tone};
pub use power::{PowerSettings, ReduceMotion};
pub use selection::{CopyFormat, Pos, Selection};
pub use stream::StreamBatcher;
pub use style::Style;
pub use transcript::{ScrollState, Stats, Transcript, DEFAULT_CACHE_ITEMS};
pub use widget::{transcript_view, TranscriptView};
pub use worker::ItemId;
