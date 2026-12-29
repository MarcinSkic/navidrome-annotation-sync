//! Pure sync logic: which items belong together and which of them have to change.

use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Side {
    Local,
    Cloud,
}

impl Side {
    pub fn name(self) -> &'static str {
        match self {
            Side::Local => "local",
            Side::Cloud => "cloud",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Song,
    Album,
    Artist,
}

impl Kind {
    pub const ALL: [Kind; 3] = [Kind::Song, Kind::Album, Kind::Artist];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Song => "song",
            Kind::Album => "album",
            Kind::Artist => "artist",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Rating,
    Favourite,
}

impl Field {
    pub const ALL: [Field; 2] = [Field::Rating, Field::Favourite];

    pub fn name(self) -> &'static str {
        match self {
            Field::Rating => "rating",
            Field::Favourite => "favourite",
        }
    }
}

/// A rating (0-5) or a favourite (0/1), and when it was last changed. 0 means unset or removed.
/// The order is the sync rule: the later change wins and no time loses to any time. For equal times
/// the higher value wins, so that both directions give the same answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Stamped {
    /// Nanoseconds since the Unix epoch.
    pub at: Option<i128>,
    pub value: u8,
}

/// A song, album or artist on one of the servers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub name: String,
    pub file_uid: Option<String>,
    pub recording_id: Option<String>,
    /// `albumId|disc|track|title`, for songs only.
    pub location: Option<String>,
    pub rating: Stamped,
    pub favourite: Stamped,
}

impl Item {
    pub fn get(&self, field: Field) -> Stamped {
        match field {
            Field::Rating => self.rating,
            Field::Favourite => self.favourite,
        }
    }
}

/// Points at an item in the list of its server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Member {
    pub side: Side,
    pub index: usize,
}

/// Items that must share one rating and one favourite.
pub type Group = Vec<Member>;

/// Pairs albums or artists, whose IDs are the same on both servers.
pub fn group_by_id(local: &[Item], cloud: &[Item]) -> Vec<Group> {
    pair_unique(local, cloud, &mut Pairing::new(local, cloud), |item| Some(&item.id))
        .into_iter()
        .map(|(l, c)| pair_group(l, c))
        .collect()
}

/// Groups songs. The same file on both servers is found by its `file_uid`, then by its place in the
/// album, then by its recording ID. With `merge_releases`, all songs with one recording ID form one group,
/// also within a single server.
pub fn group_songs(local: &[Item], cloud: &[Item], merge_releases: bool) -> Vec<Group> {
    let mut pairing = Pairing::new(local, cloud);
    let mut pairs = pair_unique(local, cloud, &mut pairing, |item| item.file_uid.as_ref());
    pairs.extend(pair_unique(local, cloud, &mut pairing, |item| item.location.as_ref()));
    if !merge_releases {
        pairs.extend(pair_unique(local, cloud, &mut pairing, |item| {
            item.recording_id.as_ref()
        }));
        return pairs.into_iter().map(|(l, c)| pair_group(l, c)).collect();
    }

    let mut groups = Vec::new();
    let mut recordings: BTreeMap<&str, Group> = BTreeMap::new();
    for (l, c) in pairs {
        match (&local[l].recording_id, &cloud[c].recording_id) {
            // The file was retagged on one server only. Joining both recordings through it would mix
            // the ratings of two different songs.
            (Some(a), Some(b)) if a != b => groups.push(pair_group(l, c)),
            (Some(id), _) | (_, Some(id)) => {
                recordings.entry(id).or_default().extend(pair_group(l, c));
            }
            (None, None) => groups.push(pair_group(l, c)),
        }
    }
    let rest = [
        (Side::Local, local, &pairing.local),
        (Side::Cloud, cloud, &pairing.cloud),
    ];
    for (side, items, paired) in rest {
        for (index, item) in items.iter().enumerate() {
            if let (false, Some(id)) = (paired[index], &item.recording_id) {
                recordings.entry(id).or_default().push(Member { side, index });
            }
        }
    }
    groups.extend(recordings.into_values().filter(|group| group.len() > 1));
    groups
}

fn pair_group(local: usize, cloud: usize) -> Group {
    vec![
        Member {
            side: Side::Local,
            index: local,
        },
        Member {
            side: Side::Cloud,
            index: cloud,
        },
    ]
}

/// Which items already have a counterpart.
struct Pairing {
    local: Vec<bool>,
    cloud: Vec<bool>,
}

impl Pairing {
    fn new(local: &[Item], cloud: &[Item]) -> Self {
        Self {
            local: vec![false; local.len()],
            cloud: vec![false; cloud.len()],
        }
    }
}

/// Pairs the items that are still free and whose key occurs exactly once among those on each server.
fn pair_unique<'a>(
    local: &'a [Item],
    cloud: &'a [Item],
    pairing: &mut Pairing,
    key: impl Fn(&'a Item) -> Option<&'a String>,
) -> Vec<(usize, usize)> {
    let index_free = |items: &'a [Item], paired: &[bool]| {
        let mut found: HashMap<&'a str, Option<usize>> = HashMap::new();
        for (index, item) in items.iter().enumerate() {
            if let (false, Some(key)) = (paired[index], key(item)) {
                found.entry(key).and_modify(|only| *only = None).or_insert(Some(index));
            }
        }
        found
    };
    let in_local = index_free(local, &pairing.local);
    let in_cloud = index_free(cloud, &pairing.cloud);
    let mut pairs: Vec<_> = in_local
        .into_iter()
        .filter_map(|(key, l)| Some((l?, (*in_cloud.get(key)?)?)))
        .collect();
    pairs.sort_unstable();
    for &(l, c) in &pairs {
        pairing.local[l] = true;
        pairing.cloud[c] = true;
    }
    pairs
}

/// The value a group should have, and the positions of the members that do not have it yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub winner: usize,
    pub targets: Vec<usize>,
}

/// Decides from the members' values; `None` if they already agree.
pub fn decide(values: &[Stamped]) -> Option<Decision> {
    let winner = (0..values.len()).max_by_key(|&position| values[position])?;
    let targets: Vec<_> = (0..values.len())
        .filter(|&position| values[position].value != values[winner].value)
        .collect();
    (!targets.is_empty()).then_some(Decision { winner, targets })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(at: i128, value: u8) -> Stamped {
        Stamped { at: Some(at), value }
    }

    fn never(value: u8) -> Stamped {
        Stamped { at: None, value }
    }

    fn song(id: &str, uid: &str, recording: &str, location: &str) -> Item {
        let some = |text: &str| (!text.is_empty()).then(|| text.to_string());
        Item {
            id: id.into(),
            file_uid: some(uid),
            recording_id: some(recording),
            location: some(location),
            ..Item::default()
        }
    }

    /// Groups as sorted lists of IDs, for easy comparison.
    fn ids(groups: Vec<Group>, local: &[Item], cloud: &[Item]) -> Vec<Vec<String>> {
        let mut named: Vec<Vec<String>> = groups
            .into_iter()
            .map(|group| {
                let mut names: Vec<String> = group
                    .into_iter()
                    .map(|member| match member.side {
                        Side::Local => local[member.index].id.clone(),
                        Side::Cloud => cloud[member.index].id.clone(),
                    })
                    .collect();
                names.sort();
                names
            })
            .collect();
        named.sort();
        named
    }

    fn decided(winner: usize, targets: &[usize]) -> Option<Decision> {
        Some(Decision {
            winner,
            targets: targets.to_vec(),
        })
    }

    #[test]
    fn newer_change_wins_on_either_side() {
        assert_eq!(decide(&[at(2, 3), at(1, 5)]), decided(0, &[1]));
        assert_eq!(decide(&[at(1, 5), at(2, 3)]), decided(1, &[0]));
    }

    #[test]
    fn removal_is_a_change() {
        assert_eq!(decide(&[at(2, 0), at(1, 5)]), decided(0, &[1]));
        assert_eq!(decide(&[at(1, 0), at(2, 1)]), decided(1, &[0]));
    }

    #[test]
    fn no_time_loses_to_any_time() {
        assert_eq!(decide(&[never(5), at(1, 2)]), decided(1, &[0]));
        assert_eq!(decide(&[never(5), at(1, 0)]), decided(1, &[0]));
        assert_eq!(decide(&[never(0), at(1, 4)]), decided(1, &[0]));
    }

    #[test]
    fn ties_do_not_depend_on_the_order() {
        assert_eq!(decide(&[never(0), never(4)]), decided(1, &[0]));
        assert_eq!(decide(&[at(1, 4), at(1, 2)]), decided(0, &[1]));
        assert_eq!(decide(&[at(1, 2), at(1, 4)]), decided(1, &[0]));
    }

    #[test]
    fn equal_values_need_no_change() {
        assert_eq!(decide(&[at(1, 4), at(9, 4)]), None);
        assert_eq!(decide(&[never(0), never(0)]), None);
        assert_eq!(decide(&[never(0), at(3, 0)]), None);
        assert_eq!(decide(&[]), None);
    }

    #[test]
    fn newest_release_wins_not_the_highest() {
        assert_eq!(
            decide(&[at(1, 5), at(3, 2), at(2, 4), never(0)]),
            decided(1, &[0, 2, 3])
        );
    }

    #[test]
    fn second_run_changes_nothing() {
        let mut values = [at(1, 5), at(3, 2), never(0), at(2, 0)];
        let decision = decide(&values).unwrap();
        for target in decision.targets {
            values[target] = at(100 + target as i128, values[decision.winner].value);
        }
        assert_eq!(decide(&values), None);
    }

    #[test]
    fn songs_pair_by_uid_then_location_then_recording() {
        let local = [
            song("l1", "u1", "", "x"),
            song("l2", "", "", "y"),
            song("l3", "", "r3", "z"),
        ];
        let cloud = [
            song("c3", "", "r3", "other"),
            song("c2", "", "", "y"),
            song("c1", "u1", "", "moved"),
        ];
        for merge in [true, false] {
            let groups = group_songs(&local, &cloud, merge);
            assert_eq!(ids(groups, &local, &cloud), [["c1", "l1"], ["c2", "l2"], ["c3", "l3"]]);
        }
    }

    #[test]
    fn releases_share_a_group_only_when_merged() {
        let local = [song("l1", "u1", "r", "a"), song("l2", "u2", "r", "b")];
        let cloud = [
            song("c1", "u1", "r", "a"),
            song("c2", "u2", "r", "b"),
            song("c3", "", "r", "c"),
        ];
        let merged = group_songs(&local, &cloud, true);
        assert_eq!(ids(merged, &local, &cloud), [["c1", "c2", "c3", "l1", "l2"]]);
        let separate = group_songs(&local, &cloud, false);
        assert_eq!(ids(separate, &local, &cloud), [["c1", "l1"], ["c2", "l2"]]);
    }

    #[test]
    fn retagged_file_does_not_join_two_recordings() {
        let local = [song("l1", "u1", "new", "a"), song("l2", "u2", "new", "b")];
        let cloud = [
            song("c1", "u1", "old", "a"),
            song("c2", "u2", "new", "b"),
            song("c3", "", "old", "c"),
        ];
        let groups = group_songs(&local, &cloud, true);
        assert_eq!(ids(groups, &local, &cloud), [["c1", "l1"], ["c2", "l2"]]);
    }

    #[test]
    fn ambiguous_keys_are_not_guessed() {
        let local = [song("l1", "u", "", "a"), song("l2", "u", "", "a")];
        let cloud = [song("c1", "u", "", "a")];
        for merge in [true, false] {
            assert!(group_songs(&local, &cloud, merge).is_empty());
        }
    }

    #[test]
    fn songs_on_one_server_only_are_left_alone() {
        let local = [song("l1", "u1", "r1", "a")];
        let cloud = [song("c1", "u2", "r2", "b")];
        assert!(group_songs(&local, &cloud, true).is_empty());
    }

    #[test]
    fn albums_and_artists_pair_by_id() {
        let local = [song("x", "", "", ""), song("only-local", "", "", "")];
        let cloud = [song("only-cloud", "", "", ""), song("x", "", "", "")];
        assert_eq!(ids(group_by_id(&local, &cloud), &local, &cloud), [["x", "x"]]);
    }
}
