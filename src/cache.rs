//! Small JSON cache in the app's cache directory, keyed by report kind and profile.
//!
//! Cost Explorer requests are billed per call, so cost reports are reused until they expire
//! or the user asks for a refresh.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cached<T> {
    pub saved_at: DateTime<Utc>,
    pub from_cache: bool,
    pub data: T,
}

fn file_name(kind: &str, key: &str) -> String {
    let safe: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{kind}-{safe}.json")
}

pub struct Cache {
    dir: PathBuf,
}

impl Cache {
    pub fn new(dir: impl AsRef<Path>) -> Self {
        Self {
            dir: dir.as_ref().to_path_buf(),
        }
    }

    /// The cached value if it is younger than `ttl`.
    pub fn get<T: DeserializeOwned>(
        &self,
        kind: &str,
        key: &str,
        ttl: Duration,
    ) -> Option<Cached<T>> {
        let text = std::fs::read_to_string(self.dir.join(file_name(kind, key))).ok()?;
        let mut c: Cached<T> = serde_json::from_str(&text).ok()?;
        if Utc::now() - c.saved_at > ttl {
            return None;
        }
        c.from_cache = true;
        Some(c)
    }

    pub fn put<T: Serialize + Clone>(&self, kind: &str, key: &str, data: &T) -> Cached<T> {
        let c = Cached {
            saved_at: Utc::now(),
            from_cache: false,
            data: data.clone(),
        };
        // A failed cache write only costs a future API call, so it is not an error.
        if std::fs::create_dir_all(&self.dir).is_ok() {
            if let Ok(text) = serde_json::to_string(&c) {
                let _ = std::fs::write(self.dir.join(file_name(kind, key)), text);
            }
        }
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_expiry() {
        let dir = std::env::temp_dir().join(format!("acrv-cache-test-{}", std::process::id()));
        let cache = Cache::new(&dir);
        cache.put("cost", "my profile", &vec![1, 2, 3]);
        let hit: Cached<Vec<i32>> = cache.get("cost", "my profile", Duration::hours(1)).unwrap();
        assert!(hit.from_cache);
        assert_eq!(hit.data, vec![1, 2, 3]);
        assert!(cache
            .get::<Vec<i32>>("cost", "my profile", Duration::seconds(-1))
            .is_none());
        assert!(cache
            .get::<Vec<i32>>("cost", "other", Duration::hours(1))
            .is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn file_names_are_sanitized() {
        assert_eq!(
            file_name("cost", "../evil profile"),
            "cost-___evil_profile.json"
        );
    }
}
