//! Plugin settings, as entered on the plugin's page in Navidrome.

use serde::Deserialize;

pub const DEFAULT_SCHEDULE: &str = "0 * * * *";
pub const DEFAULT_MAX_CHANGES: usize = 200;

/// One account on the local server and its counterpart in the cloud.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pair {
    pub local_username: String,
    pub local_password: String,
    pub cloud_username: String,
    pub cloud_password: String,
}

impl Pair {
    pub fn label(&self) -> String {
        format!("{} <-> {}", self.local_username, self.cloud_username)
    }
}

#[derive(Clone)]
pub struct Config {
    pub local_url: String,
    pub cloud_url: String,
    pub pairs: Vec<Pair>,
    pub schedule: String,
    pub dry_run: bool,
    pub max_changes: usize,
    pub merge_releases: bool,
}

impl Config {
    /// Builds the settings from `get`, which returns the raw value of a key. Navidrome hands over
    /// strings as they are and everything else as JSON.
    pub fn load(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let get = |key: &str| {
            get(key)
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        };
        let local_url = server_url("localUrl", get("localUrl"))?;
        let cloud_url = server_url("cloudUrl", get("cloudUrl"))?;

        // The parser's message could quote a password, so it is not passed on.
        let pairs: Vec<Pair> = serde_json::from_str(&get("pairs").unwrap_or_default())
            .map_err(|_| "setting \"pairs\" is missing or malformed".to_string())?;
        if pairs.is_empty() {
            return Err("setting \"pairs\" has no accounts".into());
        }
        for (index, pair) in pairs.iter().enumerate() {
            let fields = [
                &pair.local_username,
                &pair.local_password,
                &pair.cloud_username,
                &pair.cloud_password,
            ];
            if fields.iter().any(|field| field.is_empty()) {
                return Err(format!(
                    "account pair {} needs both usernames and both passwords",
                    index + 1
                ));
            }
            if local_url.eq_ignore_ascii_case(&cloud_url)
                && pair.local_username.eq_ignore_ascii_case(&pair.cloud_username)
            {
                return Err(format!("account pair {} is the same account twice", index + 1));
            }
        }

        let max_changes = match get("maxChanges") {
            None => DEFAULT_MAX_CHANGES,
            Some(value) => value
                .parse()
                .map_err(|_| "setting \"maxChanges\" is not a whole number".to_string())?,
        };
        Ok(Self {
            local_url,
            cloud_url,
            pairs,
            schedule: get("schedule").unwrap_or_else(|| DEFAULT_SCHEDULE.into()),
            dry_run: boolean("dryRun", get("dryRun"), true)?,
            max_changes,
            merge_releases: boolean("mergeReleases", get("mergeReleases"), true)?,
        })
    }
}

fn server_url(key: &str, value: Option<String>) -> Result<String, String> {
    let url = value.ok_or_else(|| format!("setting \"{key}\" is missing"))?;
    let url = url.trim_end_matches('/');
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .ok_or_else(|| format!("setting \"{key}\" must start with http:// or https://"))?;
    if rest.is_empty() || rest.contains(['@', '?', '#']) {
        return Err(format!(
            "setting \"{key}\" must be a plain server address, without a login or a query"
        ));
    }
    Ok(url.to_string())
}

fn boolean(key: &str, value: Option<String>, default: bool) -> Result<bool, String> {
    match value.as_deref() {
        None => Ok(default),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(_) => Err(format!("setting \"{key}\" must be true or false")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAIRS: &str = r#"[{"localUsername":"a","localPassword":"p1","cloudUsername":"b","cloudPassword":"p2"}]"#;

    fn load(overrides: &[(&str, &str)]) -> Result<Config, String> {
        Config::load(|key| {
            if let Some((_, value)) = overrides.iter().find(|(name, _)| *name == key) {
                return Some(value.to_string());
            }
            match key {
                "localUrl" => Some("http://127.0.0.1:4533/".into()),
                "cloudUrl" => Some("https://music.example.com/nd/".into()),
                "pairs" => Some(PAIRS.into()),
                _ => None,
            }
        })
    }

    #[test]
    fn defaults_are_safe() {
        let config = load(&[]).unwrap();
        assert!(config.dry_run);
        assert!(config.merge_releases);
        assert_eq!(config.max_changes, 200);
        assert_eq!(config.schedule, "0 * * * *");
        assert_eq!(config.local_url, "http://127.0.0.1:4533");
        assert_eq!(config.cloud_url, "https://music.example.com/nd");
    }

    #[test]
    fn reads_explicit_values() {
        let config = load(&[("dryRun", "false"), ("maxChanges", "5"), ("mergeReleases", "false")]).unwrap();
        assert!(!config.dry_run);
        assert!(!config.merge_releases);
        assert_eq!(config.max_changes, 5);
    }

    #[test]
    fn rejects_bad_values_without_leaking_passwords() {
        for bad in [
            ("dryRun", "maybe"),
            ("maxChanges", "-1"),
            ("localUrl", "127.0.0.1:4533"),
            ("cloudUrl", "https://user:secret@example.com"),
            ("cloudUrl", ""),
            ("pairs", "[]"),
            ("pairs", r#"[{"localUsername":"a","localPassword":"secret"}]"#),
            (
                "pairs",
                r#"[{"localUsername":"a","localPassword":"secret","cloudUsername":"","cloudPassword":"x"}]"#,
            ),
        ] {
            let error = load(&[bad]).err().unwrap_or_else(|| panic!("{bad:?} was accepted"));
            assert!(!error.contains("secret"), "{error}");
        }
    }

    #[test]
    fn rejects_an_account_paired_with_itself() {
        let same = PAIRS.replace(r#""b""#, r#""A""#);
        let bad = [("cloudUrl", "http://127.0.0.1:4533"), ("pairs", same.as_str())];
        assert!(load(&bad).is_err());
    }
}
