//! What counts as a listen (decision 44): Last.fm's rule. The track lasts
//! at least 30 s and was heard for half its length or 4 minutes, whichever
//! comes first.

/// Tracks shorter than this never count.
pub const MIN_TRACK_MS: u64 = 30_000;
/// Heard this long, a listen counts whatever the length.
pub const ENOUGH_MS: u64 = 240_000;

/// How long a track of this length must be heard to count; `None` when it
/// is too short to ever count.
pub fn needed_ms(duration_ms: u64) -> Option<u64> {
    (duration_ms >= MIN_TRACK_MS).then(|| (duration_ms / 2).min(ENOUGH_MS))
}

pub fn counts(duration_ms: u64, heard_ms: u64) -> bool {
    needed_ms(duration_ms).is_some_and(|n| heard_ms >= n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rule_at_its_edges() {
        assert_eq!(needed_ms(29_999), None);
        assert_eq!(needed_ms(30_000), Some(15_000));
        assert!(counts(200_000, 100_000) && !counts(200_000, 99_999));
        // Long tracks: four minutes is enough.
        assert_eq!(needed_ms(3_600_000), Some(240_000));
        assert!(counts(3_600_000, 240_000));
        assert!(!counts(20_000, 20_000), "too short ever to count");
    }
}
