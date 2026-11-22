//! Smart playlist rules (decision 15, phase 3 step 5): a tree of conditions
//! kept as JSON and compiled to SQL by the server. The top level matches
//! all or any of its items; an item is a condition or a group of
//! conditions with its own all or any (one level deep: enough for "genre is
//! Rock or Pop, and the year is after 1990"). Checked here, so the
//! compiler only ever sees well-formed rules.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    Genre,
    Artist,
    AlbumArtist,
    Album,
    Title,
    Year,
    /// A year ending in 0: 1990 is 1990 to 1999.
    Decade,
    /// Seconds.
    Length,
    Format,
    /// When the track came into the library.
    Added,
    Plays,
    LastPlayed,
    Liked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Number,
    /// Days ago.
    Date,
    Flag,
    Choice,
}

impl Field {
    pub const ALL: [Field; 13] = [
        Field::Genre,
        Field::Artist,
        Field::AlbumArtist,
        Field::Album,
        Field::Title,
        Field::Year,
        Field::Decade,
        Field::Length,
        Field::Format,
        Field::Added,
        Field::Plays,
        Field::LastPlayed,
        Field::Liked,
    ];

    pub fn kind(self) -> Kind {
        match self {
            Field::Genre | Field::Artist | Field::AlbumArtist | Field::Album | Field::Title => Kind::Text,
            Field::Year | Field::Decade | Field::Length | Field::Plays => Kind::Number,
            Field::Added | Field::LastPlayed => Kind::Date,
            Field::Liked => Kind::Flag,
            Field::Format => Kind::Choice,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Field::Genre => "genre",
            Field::Artist => "artist",
            Field::AlbumArtist => "album_artist",
            Field::Album => "album",
            Field::Title => "title",
            Field::Year => "year",
            Field::Decade => "decade",
            Field::Length => "length",
            Field::Format => "format",
            Field::Added => "added",
            Field::Plays => "plays",
            Field::LastPlayed => "last_played",
            Field::Liked => "liked",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Field::Genre => "Genre",
            Field::Artist => "Artist",
            Field::AlbumArtist => "Album artist",
            Field::Album => "Album",
            Field::Title => "Title",
            Field::Year => "Year",
            Field::Decade => "Decade (like 1990)",
            Field::Length => "Length (seconds)",
            Field::Format => "Format",
            Field::Added => "Added",
            Field::Plays => "Your plays",
            Field::LastPlayed => "You last played",
            Field::Liked => "You liked",
        }
    }

    pub fn from_name(s: &str) -> Option<Field> {
        Field::ALL.into_iter().find(|f| f.name() == s)
    }

    /// The operators that make sense for this field.
    pub fn ops(self) -> &'static [Op] {
        if self == Field::Decade {
            return &[Op::Is, Op::IsNot];
        }
        match self.kind() {
            Kind::Text => &[Op::Is, Op::IsNot, Op::Contains, Op::NotContains, Op::StartsWith],
            Kind::Number => &[Op::Is, Op::IsNot, Op::Above, Op::Below, Op::Between],
            Kind::Date if self == Field::LastPlayed => &[Op::WithinDays, Op::NotWithinDays, Op::Never],
            Kind::Date => &[Op::WithinDays, Op::NotWithinDays],
            Kind::Flag => &[Op::IsTrue, Op::IsFalse],
            Kind::Choice => &[Op::Is, Op::IsNot],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Is,
    IsNot,
    Contains,
    NotContains,
    StartsWith,
    Above,
    Below,
    Between,
    WithinDays,
    NotWithinDays,
    Never,
    IsTrue,
    IsFalse,
}

impl Op {
    pub const ALL: [Op; 13] = [
        Op::Is,
        Op::IsNot,
        Op::Contains,
        Op::NotContains,
        Op::StartsWith,
        Op::Above,
        Op::Below,
        Op::Between,
        Op::WithinDays,
        Op::NotWithinDays,
        Op::Never,
        Op::IsTrue,
        Op::IsFalse,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Op::Is => "is",
            Op::IsNot => "is_not",
            Op::Contains => "contains",
            Op::NotContains => "not_contains",
            Op::StartsWith => "starts_with",
            Op::Above => "above",
            Op::Below => "below",
            Op::Between => "between",
            Op::WithinDays => "within_days",
            Op::NotWithinDays => "not_within_days",
            Op::Never => "never",
            Op::IsTrue => "is_true",
            Op::IsFalse => "is_false",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Op::Is => "is",
            Op::IsNot => "is not",
            Op::Contains => "contains",
            Op::NotContains => "does not contain",
            Op::StartsWith => "starts with",
            Op::Above => "is more than",
            Op::Below => "is less than",
            Op::Between => "is between",
            Op::WithinDays => "in the last (days)",
            Op::NotWithinDays => "not in the last (days)",
            Op::Never => "never",
            Op::IsTrue => "yes",
            Op::IsFalse => "no",
        }
    }

    pub fn from_name(s: &str) -> Option<Op> {
        Op::ALL.into_iter().find(|o| o.name() == s)
    }

    /// How many values the operator takes.
    pub fn values(self) -> usize {
        match self {
            Op::Between => 2,
            Op::Never | Op::IsTrue | Op::IsFalse => 0,
            _ => 1,
        }
    }
}

/// The formats a condition can name (the catalog's codecs).
pub const FORMATS: [&str; 6] = ["flac", "alac", "mp3", "aac", "vorbis", "opus"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cond {
    pub field: Field,
    pub op: Op,
    /// As typed; numbers and days are parsed by `check`.
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub value2: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub all: bool,
    pub conds: Vec<Cond>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum Item {
    Cond(Cond),
    Group(Group),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    Random,
    AddedNewest,
    AddedOldest,
    MostPlayed,
    RecentlyPlayed,
    LongestUnplayed,
    Title,
    Artist,
    Year,
}

impl Sort {
    pub const ALL: [Sort; 9] = [
        Sort::Random,
        Sort::AddedNewest,
        Sort::AddedOldest,
        Sort::MostPlayed,
        Sort::RecentlyPlayed,
        Sort::LongestUnplayed,
        Sort::Title,
        Sort::Artist,
        Sort::Year,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Sort::Random => "random",
            Sort::AddedNewest => "added_newest",
            Sort::AddedOldest => "added_oldest",
            Sort::MostPlayed => "most_played",
            Sort::RecentlyPlayed => "recently_played",
            Sort::LongestUnplayed => "longest_unplayed",
            Sort::Title => "title",
            Sort::Artist => "artist",
            Sort::Year => "year",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Sort::Random => "Shuffled (a new order each day)",
            Sort::AddedNewest => "Newest additions first",
            Sort::AddedOldest => "Oldest additions first",
            Sort::MostPlayed => "Most played first",
            Sort::RecentlyPlayed => "Recently played first",
            Sort::LongestUnplayed => "Longest unplayed first",
            Sort::Title => "Title",
            Sort::Artist => "Artist",
            Sort::Year => "Year",
        }
    }

    pub fn from_name(s: &str) -> Option<Sort> {
        Sort::ALL.into_iter().find(|o| o.name() == s)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "unit", content = "n")]
pub enum Limit {
    Tracks(u32),
    Minutes(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rules {
    pub all: bool,
    pub items: Vec<Item>,
    pub sort: Sort,
    #[serde(default)]
    pub limit: Option<Limit>,
}

impl Default for Rules {
    fn default() -> Self {
        Rules {
            all: true,
            items: vec![Item::Cond(Cond {
                field: Field::Genre,
                op: Op::Is,
                value: String::new(),
                value2: String::new(),
            })],
            sort: Sort::Random,
            limit: None,
        }
    }
}

/// The most songs a smart playlist holds: what the play queue takes. Its
/// order picks which, when more match.
pub const MAX_RESULTS: u32 = 1_000;
/// Conditions in all, groups included.
pub const MAX_CONDITIONS: usize = 40;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RuleError {
    #[error("{0}: {1}")]
    Value(&'static str, &'static str),
    #[error("{0} cannot be compared with \"{1}\".")]
    Op(&'static str, &'static str),
    #[error("A smart playlist needs at least one rule.")]
    Empty,
    #[error("A smart playlist holds up to {MAX_CONDITIONS} rules.")]
    TooMany,
    #[error("A limit is between 1 and {MAX_RESULTS} songs, or 1 and 100000 minutes.")]
    Limit,
}

fn number(label: &'static str, v: &str) -> Result<i64, RuleError> {
    v.trim().parse::<i64>().map_err(|_| RuleError::Value(label, "type a whole number"))
}

impl Cond {
    /// The condition's values, checked: what the compiler binds.
    pub fn check(&self) -> Result<(), RuleError> {
        let label = self.field.label();
        if !self.field.ops().contains(&self.op) {
            return Err(RuleError::Op(label, self.op.label()));
        }
        let values = [&self.value, &self.value2];
        for v in values.iter().take(self.op.values()) {
            match self.field.kind() {
                Kind::Text => {
                    if v.trim().is_empty() {
                        return Err(RuleError::Value(label, "type something to compare with"));
                    }
                    if v.chars().any(char::is_control) {
                        return Err(RuleError::Value(label, "no control characters"));
                    }
                    if v.chars().count() > 200 {
                        return Err(RuleError::Value(label, "at most 200 characters"));
                    }
                }
                Kind::Number if self.field == Field::Decade => {
                    let n = number(label, v)?;
                    if !(1000..=2990).contains(&n) || n % 10 != 0 {
                        return Err(RuleError::Value(label, "a year ending in 0, like 1990"));
                    }
                }
                Kind::Number => {
                    if number(label, v)? < 0 {
                        return Err(RuleError::Value(label, "not below zero"));
                    }
                }
                Kind::Date => {
                    let n = number(label, v)?;
                    if !(1..=36_500).contains(&n) {
                        return Err(RuleError::Value(label, "between 1 and 36500 days"));
                    }
                }
                Kind::Choice => {
                    if !FORMATS.contains(&v.trim()) {
                        return Err(RuleError::Value(label, "pick one of the formats"));
                    }
                }
                Kind::Flag => {}
            }
        }
        Ok(())
    }
}

impl Rules {
    pub fn conds(&self) -> impl Iterator<Item = &Cond> {
        self.items.iter().flat_map(|i| match i {
            Item::Cond(c) => std::slice::from_ref(c).iter(),
            Item::Group(g) => g.conds.iter(),
        })
    }

    pub fn check(&self) -> Result<(), RuleError> {
        let n = self.conds().count();
        if n == 0 {
            return Err(RuleError::Empty);
        }
        if n > MAX_CONDITIONS {
            return Err(RuleError::TooMany);
        }
        if self.items.iter().any(|i| matches!(i, Item::Group(g) if g.conds.is_empty())) {
            return Err(RuleError::Empty);
        }
        for c in self.conds() {
            c.check()?;
        }
        match self.limit {
            Some(Limit::Tracks(n)) if n == 0 || n > MAX_RESULTS => Err(RuleError::Limit),
            Some(Limit::Minutes(n)) if n == 0 || n > 100_000 => Err(RuleError::Limit),
            _ => Ok(()),
        }
    }
}

/// Starting points, offered when making a smart playlist (never forced).
pub fn presets() -> Vec<(&'static str, Rules)> {
    let c = |field, op, value: &str| Item::Cond(Cond { field, op, value: value.into(), value2: String::new() });
    vec![
        (
            "Most played this year",
            Rules {
                all: true,
                items: vec![c(Field::LastPlayed, Op::WithinDays, "365"), c(Field::Plays, Op::Above, "0")],
                sort: Sort::MostPlayed,
                limit: Some(Limit::Tracks(50)),
            },
        ),
        (
            "Liked, not played in six months",
            Rules {
                all: true,
                items: vec![c(Field::Liked, Op::IsTrue, ""), c(Field::LastPlayed, Op::NotWithinDays, "180")],
                sort: Sort::Random,
                limit: None,
            },
        ),
        (
            "Recently added",
            Rules {
                all: true,
                items: vec![c(Field::Added, Op::WithinDays, "30")],
                sort: Sort::AddedNewest,
                limit: Some(Limit::Tracks(100)),
            },
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cond(field: Field, op: Op, v: &str) -> Cond {
        Cond { field, op, value: v.into(), value2: String::new() }
    }

    #[test]
    fn conditions_are_checked() {
        assert!(cond(Field::Genre, Op::Contains, "rock").check().is_ok());
        assert!(cond(Field::Genre, Op::Above, "1").check().is_err(), "no 'above' for text");
        assert!(cond(Field::Year, Op::Above, "nineteen").check().is_err());
        assert!(cond(Field::Added, Op::WithinDays, "0").check().is_err());
        assert!(cond(Field::LastPlayed, Op::Never, "").check().is_ok());
        assert!(cond(Field::Added, Op::Never, "").check().is_err(), "never is for last played");
        assert!(cond(Field::Format, Op::Is, "wav").check().is_err());
        assert!(cond(Field::Decade, Op::Is, "1990").check().is_ok());
        assert!(cond(Field::Decade, Op::Is, "1994").check().is_err());
        assert!(cond(Field::Decade, Op::Above, "1990").check().is_err());
        let mut b = cond(Field::Year, Op::Between, "1990");
        assert!(b.check().is_err(), "between needs two values");
        b.value2 = "1999".into();
        assert!(b.check().is_ok());
    }

    #[test]
    fn rules_round_trip_and_presets_are_valid() {
        for (_, r) in presets() {
            r.check().unwrap();
            let json = serde_json::to_value(&r).unwrap();
            assert_eq!(serde_json::from_value::<Rules>(json).unwrap(), r);
        }
        let mut r = Rules::default();
        assert!(r.check().is_err(), "the empty default asks for a value");
        r.items = vec![Item::Group(Group { all: false, conds: vec![] })];
        assert_eq!(r.check(), Err(RuleError::Empty));
        r.items = vec![Item::Cond(cond(Field::Liked, Op::IsTrue, ""))];
        r.limit = Some(Limit::Tracks(0));
        assert_eq!(r.check(), Err(RuleError::Limit));
    }
}
