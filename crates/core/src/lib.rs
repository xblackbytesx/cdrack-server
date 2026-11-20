//! CDRack core: pure, no IO. The tag model, normalization, multi-disc
//! grouping, the audio identity rules (decision 5) and the overlay merge
//! (decision 7). Shared with the Android app through ffi in phase 4.
//!
//! - `tags`: the raw tag bag, as read, lossless.
//! - `model`: the effective track built from the bags (+ overlay).
//! - `album`: grouping into albums and discs, with issues for the owner.
//! - `identity`: audio identity and the scanner's ladder.
//! - `normalize`, `genres`: comparison forms, positions, dates, ID3 genres.

pub mod album;
pub mod genres;
pub mod identity;
pub mod model;
pub mod normalize;
pub mod tags;
