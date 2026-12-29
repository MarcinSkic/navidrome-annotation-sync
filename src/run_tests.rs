//! Runs the whole sync against two in-memory servers.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::*;
use crate::navidrome::{Request, Response};

const LOCAL: &str = "http://local";
const CLOUD: &str = "http://cloud";

type Hook = Box<dyn Fn(&Fake, &Request)>;

/// Items by (server, kind, id).
const TODAY: &str = "Tue, 02 Jun 2026 00:00:00 GMT";

#[derive(Default)]
struct Fake {
    items: RefCell<BTreeMap<(&'static str, &'static str, String), Value>>,
    clock: Cell<u32>,
    writes: Cell<usize>,
    log: RefCell<Vec<String>>,
    /// Runs before each request.
    hook: Option<Hook>,
    /// Overrides the total count.
    total: Option<&'static str>,
    /// Overrides the cloud server's time.
    cloud_date: Option<&'static str>,
}

impl Fake {
    fn time(&self) -> String {
        self.clock.set(self.clock.get() + 1);
        format!(
            "2026-06-01T{:02}:{:02}:00Z",
            self.clock.get() / 60,
            self.clock.get() % 60
        )
    }

    fn song(&self, server: &'static str, id: &str, recording: &str, track: u32) {
        let song = json!({
            "id": id, "missing": false, "title": format!("T{track}"), "albumId": "al",
            "discNumber": 1, "trackNumber": track, "mbzRecordingID": recording,
        });
        self.items.borrow_mut().insert((server, "song", id.into()), song);
    }

    fn named(&self, server: &'static str, kind: &'static str, id: &str) {
        let item = json!({ "id": id, "missing": false, "name": id });
        self.items.borrow_mut().insert((server, kind, id.into()), item);
    }

    fn set(&self, server: &'static str, id: &str, field: &str, value: Value) {
        let time = self.time();
        let mut items = self.items.borrow_mut();
        let (_, item) = items
            .iter_mut()
            .find(|(key, _)| key.0 == server && key.2 == id)
            .unwrap();
        item[field] = value;
        item[if field == "rating" { "ratedAt" } else { "starredAt" }] = time.into();
    }

    fn get(&self, server: &'static str, id: &str, field: &str) -> Value {
        let items = self.items.borrow();
        items.iter().find(|(key, _)| key.0 == server && key.2 == id).unwrap().1[field].clone()
    }

    fn run(&self, config: &Config) -> Result<String, String> {
        let log = |_, line| self.log.borrow_mut().push(line);
        sync_pair(self, &log, config, &config.pairs[0])
    }
}

impl Http for Fake {
    fn send(&self, request: Request) -> Result<Response, String> {
        if let Some(hook) = &self.hook {
            hook(self, &request);
        }
        let server = if request.url.starts_with(LOCAL) { LOCAL } else { CLOUD };
        let path = &request.url[server.len()..];
        let date = if server == CLOUD {
            self.cloud_date.unwrap_or(TODAY)
        } else {
            TODAY
        };
        let mut headers = vec![("Date".to_string(), date.to_string())];
        let body = if path == "/auth/login" {
            json!({ "token": "jwt", "subsonicToken": "t", "subsonicSalt": "s" })
        } else if let Some(endpoint) = path.strip_prefix("/rest/") {
            self.writes.set(self.writes.get() + 1);
            let form: BTreeMap<_, _> = request
                .body
                .split('&')
                .filter_map(|part| part.split_once('='))
                .collect();
            match endpoint {
                "setRating" => self.set(
                    server,
                    form["id"],
                    "rating",
                    json!(form["rating"].parse::<u8>().unwrap()),
                ),
                "star" => self.set(server, form["id"], "starred", json!(true)),
                "unstar" => self.set(server, form["id"], "starred", json!(false)),
                other => panic!("{other}"),
            }
            json!({ "subsonic-response": { "status": "ok" } })
        } else {
            let path = path.strip_prefix("/api/").unwrap();
            let items = self.items.borrow();
            if let Some((kind, query)) = path.split_once('?') {
                let query: BTreeMap<_, _> = query.split('&').filter_map(|part| part.split_once('=')).collect();
                let of_kind: Vec<_> = items
                    .iter()
                    .filter(|(key, _)| key.0 == server && key.1 == kind)
                    .collect();
                let total = self.total.map_or(of_kind.len().to_string(), String::from);
                headers.push(("x-total-count".to_string(), total));
                let start: usize = query["_start"].parse().unwrap();
                let end: usize = query["_end"].parse().unwrap();
                of_kind
                    .into_iter()
                    .skip(start)
                    .take(end - start)
                    .map(|(_, item)| item.clone())
                    .collect()
            } else {
                let (kind, id) = path.split_once('/').unwrap();
                items
                    .iter()
                    .find(|(key, _)| key.0 == server && key.1 == kind && key.2 == id)
                    .unwrap()
                    .1
                    .clone()
            }
        };
        Ok(Response {
            status: 200,
            headers,
            body: body.to_string().into_bytes(),
        })
    }
}

fn config() -> Config {
    Config {
        local_url: LOCAL.into(),
        cloud_url: CLOUD.into(),
        pairs: vec![Pair {
            local_username: "me".into(),
            local_password: "p".into(),
            cloud_username: "me".into(),
            cloud_password: "p".into(),
        }],
        schedule: String::new(),
        dry_run: false,
        merge_releases: true,
    }
}

/// Two songs, an album and an artist on both servers.
fn servers() -> Fake {
    let fake = Fake::default();
    for (server, prefix) in [(LOCAL, "l"), (CLOUD, "c")] {
        fake.song(server, &format!("{prefix}1"), "r1", 1);
        fake.song(server, &format!("{prefix}2"), "", 2);
        fake.named(server, "album", "al");
        fake.named(server, "artist", "ar");
    }
    fake
}

#[test]
fn syncs_both_ways_and_then_settles() {
    let fake = servers();
    fake.set(LOCAL, "l1", "rating", json!(5));
    fake.set(CLOUD, "c1", "rating", json!(3));
    fake.set(CLOUD, "c2", "starred", json!(true));
    fake.set(LOCAL, "l2", "starred", json!(false));
    fake.set(LOCAL, "al", "starred", json!(true));
    fake.set(CLOUD, "ar", "rating", json!(4));

    assert_eq!(
        fake.run(&config()).unwrap(),
        "4 changes written, 0 left for the next run"
    );
    assert_eq!(fake.get(LOCAL, "l1", "rating"), 3);
    assert_eq!(fake.get(CLOUD, "c2", "starred"), false);
    assert_eq!(fake.get(CLOUD, "al", "starred"), true);
    assert_eq!(fake.get(LOCAL, "ar", "rating"), 4);

    assert_eq!(
        fake.run(&config()).unwrap(),
        "0 changes written, 0 left for the next run"
    );
    assert_eq!(fake.writes.get(), 4);
}

#[test]
fn removed_rating_spreads() {
    let fake = servers();
    fake.set(LOCAL, "l1", "rating", json!(5));
    fake.run(&config()).unwrap();
    fake.set(CLOUD, "c1", "rating", json!(0));
    fake.run(&config()).unwrap();
    assert_eq!(fake.get(LOCAL, "l1", "rating"), 0);
}

#[test]
fn releases_follow_the_newest_change() {
    let fake = servers();
    fake.song(LOCAL, "l9", "r1", 9);
    fake.set(LOCAL, "l1", "rating", json!(5));
    fake.set(LOCAL, "l9", "rating", json!(2));

    let separate = Config {
        merge_releases: false,
        ..config()
    };
    fake.run(&separate).unwrap();
    assert_eq!(fake.get(CLOUD, "c1", "rating"), 5);
    assert_eq!(fake.get(LOCAL, "l9", "rating"), 2);

    // The copy written above is now the newest one.
    fake.run(&config()).unwrap();
    assert_eq!(fake.get(LOCAL, "l9", "rating"), 5);
}

#[test]
fn dry_run_writes_nothing() {
    let fake = servers();
    fake.set(LOCAL, "l1", "rating", json!(5));
    fake.set(LOCAL, "l2", "rating", json!(4));

    let dry = fake
        .run(&Config {
            dry_run: true,
            ..config()
        })
        .unwrap();
    assert_eq!(dry, "dry run: 2 changes planned, nothing was written");
    assert!(
        fake.log
            .borrow()
            .iter()
            .any(|line| line.contains("no rating -> rating 5"))
    );
    assert_eq!(fake.writes.get(), 0);

    fake.run(&config()).unwrap();
    assert_eq!(fake.writes.get(), 2);
}

#[test]
fn change_made_during_the_run_survives() {
    // The user changes either the winner, the target or another release right before the write.
    for (server, id) in [(LOCAL, "l1"), (CLOUD, "c1"), (LOCAL, "l9")] {
        let mut fake = servers();
        fake.song(LOCAL, "l9", "r1", 9);
        fake.set(LOCAL, "l1", "rating", json!(5));
        // The change lands just before the first re-read, after the lists were read.
        let done = Cell::new(false);
        fake.hook = Some(Box::new(move |fake, request| {
            if request.url.contains("/api/song/") && !done.replace(true) {
                fake.set(server, id, "rating", json!(1));
            }
        }));
        assert_eq!(
            fake.run(&config()).unwrap(),
            "0 changes written, 2 left for the next run",
            "{id}"
        );
        fake.run(&config()).unwrap();
        for (server, id) in [(LOCAL, "l1"), (LOCAL, "l9"), (CLOUD, "c1")] {
            assert_eq!(fake.get(server, id, "rating"), 1, "{id}");
        }
    }
}

#[test]
fn reads_all_pages() {
    let fake = Fake::default();
    for number in 0..450 {
        fake.song(LOCAL, &format!("l{number}"), "", number);
        fake.song(CLOUD, &format!("c{number}"), "", number);
    }
    fake.set(LOCAL, "l449", "rating", json!(5));
    fake.set(CLOUD, "c0", "rating", json!(1));
    fake.run(&config()).unwrap();
    assert_eq!(fake.get(CLOUD, "c449", "rating"), 5);
    assert_eq!(fake.get(LOCAL, "l0", "rating"), 1);
}

#[test]
fn unexpected_responses_stop_the_run() {
    for total in ["1", "3", "many"] {
        let mut fake = servers();
        fake.set(LOCAL, "l1", "rating", json!(5));
        fake.total = Some(total);
        assert!(fake.run(&config()).is_err(), "{total}");
        assert_eq!(fake.writes.get(), 0);
    }
}

#[test]
fn ratings_without_any_time_stop_the_run() {
    let fake = servers();
    fake.set(LOCAL, "l1", "rating", json!(5));
    fake.set(CLOUD, "c1", "rating", json!(3));
    let mut items = fake.items.borrow_mut();
    items.values_mut().for_each(|item| {
        if item["rating"] == 3 {
            item.as_object_mut().unwrap().remove("ratedAt");
        }
    });
    drop(items);
    assert!(
        fake.run(&config())
            .unwrap_err()
            .contains("none of the ratings has a time")
    );
    assert_eq!(fake.writes.get(), 0);
}

#[test]
fn many_changes_are_written_in_one_run() {
    let fake = Fake::default();
    for number in 0..450 {
        fake.song(LOCAL, &format!("l{number}"), "", number);
        fake.song(CLOUD, &format!("c{number}"), "", number);
        fake.set(LOCAL, &format!("l{number}"), "rating", json!(4));
    }
    assert_eq!(
        fake.run(&config()).unwrap(),
        "450 changes written, 0 left for the next run"
    );
}

#[test]
fn different_clocks_stop_the_run() {
    for (date, problem) in [
        ("Tue, 02 Jun 2026 00:02:01 GMT", Some("121 seconds behind")),
        ("Mon, 01 Jun 2026 23:00:00 GMT", Some("3600 seconds ahead of")),
        ("Tue, 02 Jun 2026 00:01:59 GMT", None),
    ] {
        let mut fake = servers();
        fake.set(LOCAL, "l1", "rating", json!(5));
        fake.cloud_date = Some(date);
        match (fake.run(&config()), problem) {
            (Err(error), Some(problem)) => assert!(error.contains(problem), "{error}"),
            (Ok(_), None) => {}
            (result, _) => panic!("{date}: {result:?}"),
        }
        assert_eq!(fake.writes.get(), if problem.is_some() { 0 } else { 1 });
    }
}

#[test]
fn change_from_the_future_is_skipped_alone() {
    let fake = servers();
    fake.set(LOCAL, "l1", "rating", json!(5));
    fake.set(LOCAL, "l2", "rating", json!(4));
    fake.items.borrow_mut().get_mut(&(LOCAL, "song", "l1".into())).unwrap()["ratedAt"] = json!("2030-01-01T00:00:00Z");
    assert_eq!(
        fake.run(&config()).unwrap(),
        "1 changes written, 0 left for the next run"
    );
    assert_eq!(fake.get(CLOUD, "c2", "rating"), 4);
    assert!(fake.get(CLOUD, "c1", "rating").is_null());
    assert!(
        fake.log
            .borrow()
            .iter()
            .any(|line| line.contains("changed in the future (2030-01-01T00:00:00Z)"))
    );

    // Changing it again gives it a normal time.
    fake.set(LOCAL, "l1", "rating", json!(3));
    fake.run(&config()).unwrap();
    assert_eq!(fake.get(CLOUD, "c1", "rating"), 3);
}

#[test]
fn missing_files_are_ignored() {
    let fake = servers();
    fake.set(LOCAL, "l1", "rating", json!(5));
    fake.items.borrow_mut().get_mut(&(LOCAL, "song", "l1".into())).unwrap()["missing"] = json!(true);
    assert_eq!(
        fake.run(&config()).unwrap(),
        "0 changes written, 0 left for the next run"
    );
}
