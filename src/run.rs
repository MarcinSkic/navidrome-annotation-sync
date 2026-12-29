//! One sync run for one pair of accounts.

use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    config::{Config, Pair},
    navidrome::{Client, Http},
    sync::{Decision, Field, Group, Item, Kind, Member, Side, Stamped, decide, group_by_id, group_songs},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
}

pub type Log<'a> = &'a dyn Fn(Level, String);

/// How many planned changes are listed when there are too many to apply.
const LISTED_OVER_LIMIT: usize = 50;

struct Library {
    local: Vec<Item>,
    cloud: Vec<Item>,
}

impl Library {
    fn item(&self, member: Member) -> &Item {
        match member.side {
            Side::Local => &self.local[member.index],
            Side::Cloud => &self.cloud[member.index],
        }
    }
}

struct Change<'a> {
    kind: Kind,
    field: Field,
    library: &'a Library,
    group: &'a Group,
    decision: Decision,
}

impl Change<'_> {
    fn item(&self, position: usize) -> &Item {
        self.library.item(self.group[position])
    }

    fn describe(&self, target: usize) -> String {
        let (from, to) = (self.item(target), self.item(self.decision.winner));
        let (old, new) = (from.get(self.field), to.get(self.field));
        format!(
            "{} {} {:?} ({}): {} -> {}; newest: {} server, {}",
            self.group[target].side.name(),
            self.kind.name(),
            from.name,
            from.id,
            show(self.field, old.value),
            show(self.field, new.value),
            self.group[self.decision.winner].side.name(),
            show_time(new),
        )
    }
}

fn show(field: Field, value: u8) -> String {
    match (field, value) {
        (Field::Rating, 0) => "no rating".into(),
        (Field::Rating, value) => format!("rating {value}"),
        (Field::Favourite, 0) => "not a favourite".into(),
        (Field::Favourite, _) => "favourite".into(),
    }
}

fn show_time(stamped: Stamped) -> String {
    stamped
        .at
        .and_then(|at| OffsetDateTime::from_unix_timestamp_nanos(at).ok())
        .and_then(|time| time.replace_nanosecond(0).ok())
        .and_then(|time| time.format(&Rfc3339).ok())
        .unwrap_or_else(|| "time unknown".into())
}

/// Syncs one pair of accounts and returns a summary.
pub fn sync_pair(http: &dyn Http, log: Log, config: &Config, pair: &Pair) -> Result<String, String> {
    let local = Client::login(
        http,
        Side::Local,
        &config.local_url,
        &pair.local_username,
        &pair.local_password,
    )?;
    let cloud = Client::login(
        http,
        Side::Cloud,
        &config.cloud_url,
        &pair.cloud_username,
        &pair.cloud_password,
    )?;

    let mut libraries = Vec::new();
    for kind in Kind::ALL {
        let library = Library {
            local: local.list(kind)?,
            cloud: cloud.list(kind)?,
        };
        let groups = match kind {
            Kind::Song => group_songs(&library.local, &library.cloud, config.merge_releases),
            Kind::Album | Kind::Artist => group_by_id(&library.local, &library.cloud),
        };
        log(
            Level::Info,
            format!(
                "{}s: {} local, {} cloud, {} groups to compare",
                kind.name(),
                library.local.len(),
                library.cloud.len(),
                groups.len(),
            ),
        );
        libraries.push((kind, library, groups));
    }
    for side in [Side::Local, Side::Cloud] {
        for field in Field::ALL {
            let items = libraries.iter().flat_map(|(_, library, _)| match side {
                Side::Local => &library.local,
                Side::Cloud => &library.cloud,
            });
            check_times(side, field, items)?;
        }
    }

    let mut changes = Vec::new();
    for (kind, library, groups) in &libraries {
        for group in groups {
            for field in Field::ALL {
                let values: Vec<_> = group.iter().map(|&member| library.item(member).get(field)).collect();
                if let Some(decision) = decide(&values) {
                    changes.push(Change {
                        kind: *kind,
                        field,
                        library,
                        group,
                        decision,
                    });
                }
            }
        }
    }

    let planned: usize = changes.iter().map(|change| change.decision.targets.len()).sum();
    let over_limit = planned > config.max_changes;
    if config.dry_run || over_limit {
        let listed = if over_limit { LISTED_OVER_LIMIT } else { usize::MAX };
        let lines = changes
            .iter()
            .flat_map(|change| change.decision.targets.iter().map(|&target| change.describe(target)));
        for line in lines.take(listed) {
            log(Level::Info, format!("planned, not written: {line}"));
        }
    }
    if over_limit {
        let problem = format!(
            "{planned} changes are over the limit of {}, nothing was written",
            config.max_changes
        );
        // A dry run is for looking, so there it is not a failure.
        return if config.dry_run {
            Ok(format!("dry run: {problem}"))
        } else {
            Err(problem)
        };
    }
    if config.dry_run {
        return Ok(format!("dry run: {planned} changes planned, nothing was written"));
    }

    let (mut written, mut skipped) = (0, 0);
    for change in &changes {
        let client = |side| match side {
            Side::Local => &local,
            Side::Cloud => &cloud,
        };
        apply(&client, log, change, &mut written, &mut skipped)
            .map_err(|error| format!("stopped after {written} of {planned} changes: {error}"))?;
    }
    Ok(format!("{written} changes written, {skipped} left for the next run"))
}

/// If a server has ratings but no times at all, its API has most likely changed, and the times of the
/// other server would win everywhere.
fn check_times<'a>(side: Side, field: Field, items: impl Iterator<Item = &'a Item>) -> Result<(), String> {
    let mut without_time = false;
    for item in items {
        let stamped = item.get(field);
        if stamped.at.is_some() {
            return Ok(());
        }
        without_time |= stamped.value != 0;
    }
    if !without_time {
        return Ok(());
    }
    let what = match field {
        Field::Rating => "ratings",
        Field::Favourite => "favourites",
    };
    Err(format!(
        "{} server: none of the {what} has a time, so there is no telling which change is newer",
        side.name()
    ))
}

fn apply<'c, 'h: 'c>(
    client: &dyn Fn(Side) -> &'c Client<'h>,
    log: Log,
    change: &Change,
    written: &mut usize,
    skipped: &mut usize,
) -> Result<(), String> {
    // All members are read again, not only the winner and the target: a write gets the current time, so
    // it would also beat a newer change made meanwhile on another member.
    for (position, member) in change.group.iter().enumerate() {
        let before = change.item(position);
        let now = client(member.side).read(change.kind, &before.id)?;
        if now.is_none_or(|now| now.get(change.field) != before.get(change.field)) {
            *skipped += change.decision.targets.len();
            log(
                Level::Info,
                format!(
                    "changed during the run, left for the next one: {} {:?}",
                    change.kind.name(),
                    before.name
                ),
            );
            return Ok(());
        }
    }
    let value = change.item(change.decision.winner).get(change.field).value;
    for &target in &change.decision.targets {
        let id = &change.item(target).id;
        let client = client(change.group[target].side);
        client.write(id, change.field, value)?;
        *written += 1;
        log(Level::Info, format!("written: {}", change.describe(target)));
        // Navidrome reports success even for a favourite it could not set.
        let now = client.read(change.kind, id)?;
        if now.is_none_or(|now| now.get(change.field).value != value) {
            log(
                Level::Warn,
                format!("the server did not keep the new value of {} {id}", change.kind.name()),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod tests;
