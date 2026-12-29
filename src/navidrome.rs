//! Client for one account on one Navidrome server. Reads go through the native API, because the Subsonic
//! API does not tell when a rating was set; writes go through the Subsonic API.

use std::{cell::Cell, collections::HashSet};

use serde::Deserialize;
use serde_json::{Value, json};
use time::{
    OffsetDateTime,
    format_description::well_known::{Rfc2822, Rfc3339},
};

use crate::sync::{Field, Item, Kind, Side, Stamped};

/// Song entries can be large (lyrics, tags, credits), and Navidrome cuts plugin responses at 10 MB.
const PAGE_SIZE: usize = 200;
const TIMEOUT_MS: i32 = 60_000;
const CLIENT_NAME: &str = "navidrome-annotation-sync";

pub struct Request {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(&'static str, String)>,
    pub body: String,
    pub timeout_ms: i32,
}

pub struct Response {
    pub status: i32,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Sends one request without following redirects.
pub trait Http {
    fn send(&self, request: Request) -> Result<Response, String>;
}

pub struct Client<'a> {
    http: &'a dyn Http,
    side: Side,
    base_url: String,
    username: String,
    token: String,
    subsonic_token: String,
    subsonic_salt: String,
    clock: Cell<Option<i128>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Login {
    token: String,
    subsonic_token: String,
    subsonic_salt: String,
}

/// The fields read from a song, album or artist. Navidrome leaves out empty ones, except for `id` and
/// `missing`: without these the response is not what this plugin was written for.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    id: String,
    missing: bool,
    #[serde(default)]
    rating: u8,
    rated_at: Option<String>,
    #[serde(default)]
    starred: bool,
    starred_at: Option<String>,
    // Songs have a title, albums and artists have a name.
    title: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SongKeys {
    album_id: String,
    disc_number: i64,
    track_number: i64,
    #[serde(rename = "mbzRecordingID")]
    mbz_recording_id: Option<String>,
    #[serde(default)]
    tags: Value,
}

impl<'a> Client<'a> {
    pub fn login(
        http: &'a dyn Http,
        side: Side,
        base_url: &str,
        username: &str,
        password: &str,
    ) -> Result<Self, String> {
        let response = send(
            http,
            side,
            "login",
            Request {
                method: "POST",
                url: format!("{base_url}/auth/login"),
                headers: vec![("Content-Type", "application/json".into())],
                body: json!({ "username": username, "password": password }).to_string(),
                timeout_ms: TIMEOUT_MS,
            },
        )?;
        // The parser's message could quote a token, so it is not passed on.
        let login: Login = serde_json::from_slice(&response.body)
            .map_err(|_| format!("{} server: unexpected login response", side.name()))?;
        let clock = Cell::new(response_time(&response));
        Ok(Self {
            http,
            side,
            base_url: base_url.into(),
            username: username.into(),
            token: login.token,
            subsonic_token: login.subsonic_token,
            subsonic_salt: login.subsonic_salt,
            clock,
        })
    }

    /// The server's time at its last answer to a read or the login, in nanoseconds since the Unix epoch.
    /// `None` if it did not tell.
    pub fn clock(&self) -> Option<i128> {
        self.clock.get()
    }

    /// Reads all items of a kind, without the missing ones.
    pub fn list(&self, kind: Kind) -> Result<Vec<Item>, String> {
        let what = format!("list of {}s", kind.name());
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        let mut expected = None;
        loop {
            let start = seen.len();
            let query = format!("?_sort=id&_order=ASC&_start={start}&_end={}", start + PAGE_SIZE);
            let response = self.get(kind, &query, &what)?;
            let total: usize = response
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("X-Total-Count"))
                .and_then(|(_, value)| value.trim().parse().ok())
                .ok_or_else(|| self.error(&what, "no total count in the response"))?;
            if *expected.get_or_insert(total) != total {
                return Err(self.error(&what, "the library changed while it was being read"));
            }
            let page: Vec<Value> = serde_json::from_slice(&response.body)
                .map_err(|error| self.error(&what, &format!("unexpected response: {error}")))?;
            let received = page.len();
            for value in page {
                let (id, item) = parse_item(kind, value).map_err(|error| self.error(&what, &error))?;
                if !seen.insert(id) {
                    return Err(self.error(&what, "the same item came twice"));
                }
                items.extend(item);
            }
            if seen.len() == total {
                return Ok(items);
            }
            if received == 0 || seen.len() > total {
                let problem = format!("got {} items instead of {total}", seen.len());
                return Err(self.error(&what, &problem));
            }
        }
    }

    /// Reads one item again; `None` if its files are missing now.
    pub fn read(&self, kind: Kind, id: &str) -> Result<Option<Item>, String> {
        let what = format!("{} {id}", kind.name());
        let response = self.get(kind, &format!("/{}", encode(id)), &what)?;
        let value = serde_json::from_slice(&response.body)
            .map_err(|error| self.error(&what, &format!("unexpected response: {error}")))?;
        let (received, item) = parse_item(kind, value).map_err(|error| self.error(&what, &error))?;
        if received != id {
            return Err(self.error(&what, "the server returned another item"));
        }
        Ok(item)
    }

    pub fn write(&self, id: &str, field: Field, value: u8) -> Result<(), String> {
        let endpoint = match (field, value) {
            (Field::Rating, _) => "setRating",
            (Field::Favourite, 0) => "unstar",
            (Field::Favourite, _) => "star",
        };
        // Sent as a form, so that the credentials do not end up in the servers' access logs.
        let mut form = format!(
            "u={}&t={}&s={}&v=1.16.1&c={CLIENT_NAME}&f=json&id={}",
            encode(&self.username),
            encode(&self.subsonic_token),
            encode(&self.subsonic_salt),
            encode(id),
        );
        if field == Field::Rating {
            form.push_str(&format!("&rating={value}"));
        }
        let response = send(
            self.http,
            self.side,
            endpoint,
            Request {
                method: "POST",
                url: format!("{}/rest/{endpoint}", self.base_url),
                headers: vec![("Content-Type", "application/x-www-form-urlencoded".into())],
                body: form,
                timeout_ms: TIMEOUT_MS,
            },
        )?;
        let body: Value =
            serde_json::from_slice(&response.body).map_err(|_| self.error(endpoint, "unexpected response"))?;
        let body = &body["subsonic-response"];
        if body["status"] == "ok" {
            return Ok(());
        }
        let message = body["error"]["message"].as_str().unwrap_or("unexpected response");
        Err(self.error(endpoint, message))
    }

    fn get(&self, kind: Kind, path: &str, what: &str) -> Result<Response, String> {
        let response = send(
            self.http,
            self.side,
            what,
            Request {
                method: "GET",
                url: format!("{}/api/{}{path}", self.base_url, kind.name()),
                headers: vec![("X-ND-Authorization", format!("Bearer {}", self.token))],
                body: String::new(),
                timeout_ms: TIMEOUT_MS,
            },
        )?;
        self.clock.set(response_time(&response));
        Ok(response)
    }

    fn error(&self, what: &str, problem: &str) -> String {
        format!("{} server, {what}: {problem}", self.side.name())
    }
}

fn send(http: &dyn Http, side: Side, what: &str, request: Request) -> Result<Response, String> {
    let error = |problem: String| format!("{} server, {what}: {problem}", side.name());
    let response = http.send(request).map_err(error)?;
    match response.status {
        200 => Ok(response),
        300..=399 => Err(error(
            "the server redirects to another address; enter its final address in the settings".into(),
        )),
        401 | 403 => Err(error(format!("access denied (HTTP {})", response.status))),
        status => Err(error(format!("HTTP {status}"))),
    }
}

/// Returns the ID and, unless its files are missing, the item.
fn parse_item(kind: Kind, value: Value) -> Result<(String, Option<Item>), String> {
    let unexpected = |error: serde_json::Error| format!("unexpected {}: {error}", kind.name());
    let entry = Entry::deserialize(&value).map_err(unexpected)?;
    if entry.id.is_empty() {
        return Err(format!("a {} without an ID", kind.name()));
    }
    if entry.missing {
        return Ok((entry.id, None));
    }
    if entry.rating > 5 {
        return Err(format!("unexpected rating {}", entry.rating));
    }
    let mut item = Item {
        rating: Stamped {
            at: parse_time(entry.rated_at)?,
            value: entry.rating,
        },
        favourite: Stamped {
            at: parse_time(entry.starred_at)?,
            value: entry.starred.into(),
        },
        name: entry.title.or(entry.name).unwrap_or_default(),
        ..Item::default()
    };
    if kind == Kind::Song {
        let keys = SongKeys::deserialize(&value).map_err(unexpected)?;
        item.file_uid = normalize(keys.tags["file_uid"][0].as_str());
        item.recording_id = normalize(keys.mbz_recording_id.as_deref());
        item.location = Some(format!(
            "{}|{}|{}|{}",
            keys.album_id, keys.disc_number, keys.track_number, item.name
        ));
    }
    item.id = entry.id.clone();
    Ok((entry.id, Some(item)))
}

fn normalize(id: Option<&str>) -> Option<String> {
    id.map(|id| id.trim().to_lowercase()).filter(|id| !id.is_empty())
}

fn parse_time(text: Option<String>) -> Result<Option<i128>, String> {
    let Some(text) = text else { return Ok(None) };
    let time = OffsetDateTime::parse(&text, &Rfc3339).map_err(|_| format!("unexpected time {text:?}"))?;
    // Year 1 is Go's empty time.
    Ok((time.year() > 1).then(|| time.unix_timestamp_nanos()))
}

fn response_time(response: &Response) -> Option<i128> {
    let (_, date) = response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("Date"))?;
    let time = OffsetDateTime::parse(date.trim(), &Rfc2822).ok()?;
    Some(time.unix_timestamp_nanos())
}

fn encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(byte.into());
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(extra: Value) -> Value {
        let mut song = json!({
            "id": "s1", "missing": false, "title": "T", "albumId": "a", "discNumber": 1, "trackNumber": 2,
        });
        song.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        song
    }

    #[test]
    fn reads_a_song() {
        let value = song(json!({
            "rating": 4, "ratedAt": "2026-01-02T03:04:05.123456789+01:00",
            "starredAt": "1970-01-01T00:00:01Z",
            "mbzRecordingID": "ABC", "tags": { "file_uid": ["UID"] },
        }));
        let item = parse_item(Kind::Song, value).unwrap().1.unwrap();
        assert_eq!(
            item.rating,
            Stamped {
                at: Some(1_767_319_445_123_456_789),
                value: 4
            }
        );
        assert_eq!(
            item.favourite,
            Stamped {
                at: Some(1_000_000_000),
                value: 0
            }
        );
        assert_eq!(item.recording_id.as_deref(), Some("abc"));
        assert_eq!(item.file_uid.as_deref(), Some("uid"));
        assert_eq!(item.location.as_deref(), Some("a|1|2|T"));
    }

    #[test]
    fn untouched_song_has_no_times() {
        let item = parse_item(Kind::Song, song(json!({ "ratedAt": "0001-01-01T00:00:00Z" })))
            .unwrap()
            .1
            .unwrap();
        assert_eq!(item.rating, Stamped::default());
        assert_eq!(item.favourite, Stamped::default());
        assert_eq!(item.file_uid, None);
    }

    #[test]
    fn missing_song_is_skipped() {
        let (id, item) = parse_item(Kind::Song, song(json!({ "missing": true }))).unwrap();
        assert_eq!((id.as_str(), item), ("s1", None));
    }

    #[test]
    fn unexpected_shapes_are_errors() {
        for extra in [
            json!({ "rating": 6 }),
            json!({ "rating": "4" }),
            json!({ "rating": -1 }),
            json!({ "ratedAt": "yesterday" }),
            json!({ "starred": 1 }),
            json!({ "id": "" }),
            json!({ "missing": null }),
            json!({ "albumId": null }),
        ] {
            assert!(parse_item(Kind::Song, song(extra.clone())).is_err(), "{extra}");
        }
        assert!(parse_item(Kind::Album, json!({ "id": "a" })).is_err());
    }

    #[test]
    fn reads_the_servers_clock() {
        let clock = |date: &str| {
            response_time(&Response {
                status: 200,
                headers: vec![("date".into(), date.into())],
                body: vec![],
            })
        };
        assert_eq!(clock("Thu, 01 Jan 1970 00:01:00 GMT"), Some(60_000_000_000));
        assert_eq!(clock("today"), None);
    }

    #[test]
    fn encodes_form_values() {
        assert_eq!(encode("a b&c=ż"), "a%20b%26c%3D%C5%BC");
    }
}
