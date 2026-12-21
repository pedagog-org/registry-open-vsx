//! A fake Open VSX: answers with the responses recorded in `fixtures/`,
//! redirects included, with Open VSX's own URLs in them pointing back at
//! itself. Recording asks the real Open VSX for anything not yet recorded.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

/// The hosts a recording follows, and where the replay serves each: the API,
/// and the CDN its file URLs redirect to.
const UPSTREAMS: [(&str, &str); 2] = [
    ("/cdn", "https://openvsx.eclipsecontent.org"),
    ("", "https://open-vsx.org"),
];

const MANIFEST: &str = "responses.json";

/// One recorded response. Its body is a file beside the manifest.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Recorded {
    status: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body: Option<String>,
    #[serde(skip)]
    bytes: Vec<u8>,
}

pub struct Replay {
    fixtures: PathBuf,
    /// `<host> <path and query>` → its response.
    recorded: Mutex<BTreeMap<String, Recorded>>,
    /// Set when recording.
    upstream: Option<reqwest::Client>,
}

impl Replay {
    /// The recordings in `fixtures`; with `record`, missing ones are fetched
    /// from Open VSX and added.
    pub fn load(fixtures: &Path, record: bool) -> Result<Replay, String> {
        let manifest = fixtures.join(MANIFEST);
        let mut recorded: BTreeMap<String, Recorded> = match std::fs::read(&manifest) {
            Ok(text) => serde_json::from_slice(&text)
                .map_err(|e| format!("{} doesn't read: {e}", manifest.display()))?,
            Err(e) if record && e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(format!("couldn't read {}: {e}", manifest.display())),
        };
        for response in recorded.values_mut() {
            if let Some(body) = &response.body {
                let path = fixtures.join(body);
                response.bytes = std::fs::read(&path)
                    .map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
            }
        }
        let upstream = if record {
            Some(
                reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(Duration::from_secs(30))
                    .build()
                    .map_err(|e| format!("couldn't make an HTTP client: {e}"))?,
            )
        } else {
            None
        };
        Ok(Replay {
            fixtures: fixtures.to_owned(),
            recorded: Mutex::new(recorded),
            upstream,
        })
    }

    pub fn router(self) -> Router {
        Router::new().fallback(answer).with_state(Arc::new(self))
    }

    fn lookup(&self, key: &str) -> Option<Recorded> {
        self.recorded
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(key)
            .cloned()
    }

    async fn record(&self, key: &str, origin: &str, path: &str) -> Result<Recorded, String> {
        let Some(client) = &self.upstream else {
            return Err(format!("not recorded: {key}"));
        };
        let file = body_file(key).ok_or_else(|| format!("won't record {key}"))?;
        let response = client
            .get(format!("{origin}{path}"))
            .send()
            .await
            .map_err(|e| format!("couldn't record {key}: {e}"))?;
        let text = |name| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let status = response.status().as_u16();
        let location = text(header::LOCATION);
        let content_type = text(header::CONTENT_TYPE);
        let bytes = response
            .bytes()
            .await
            .map_err(|e| format!("couldn't record {key}: {e}"))?
            .to_vec();
        let file = if content_type.as_deref().is_some_and(is_json) {
            format!("{file}.json")
        } else {
            format!("{file}.body")
        };
        let recorded = Recorded {
            status,
            location,
            content_type,
            body: (!bytes.is_empty()).then_some(file),
            bytes,
        };
        let mut all = self
            .recorded
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        all.insert(key.to_owned(), recorded.clone());
        self.save(&all, &recorded)?;
        eprintln!("open-vsx-replay: recorded {key} ({status})");
        Ok(recorded)
    }

    fn save(&self, all: &BTreeMap<String, Recorded>, recorded: &Recorded) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("couldn't save a recording: {e}");
        if let Some(body) = &recorded.body {
            let path = self.fixtures.join(body);
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(failed)?;
            }
            std::fs::write(&path, &recorded.bytes).map_err(failed)?;
        }
        let mut manifest = serde_json::to_string_pretty(all)
            .map_err(|e| format!("couldn't save a recording: {e}"))?;
        manifest.push('\n');
        std::fs::create_dir_all(&self.fixtures).map_err(failed)?;
        std::fs::write(self.fixtures.join(MANIFEST), manifest).map_err(failed)
    }
}

fn is_json(content_type: &str) -> bool {
    content_type.starts_with("application/json")
}

fn is_text(content_type: &str) -> bool {
    is_json(content_type) || content_type.starts_with("text/")
}

/// Where a response's body is kept: its host and path, then `~` and its
/// query. `None` for paths that would leave the folder.
fn body_file(key: &str) -> Option<String> {
    let (host, path_and_query) = key.split_once(' ')?;
    let (path, query) = match path_and_query.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (path_and_query, None),
    };
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let safe = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.@+=&,~%".contains(c))
    };
    if segments.is_empty() || !segments.iter().all(|s| safe(s)) || !query.is_none_or(safe) {
        return None;
    }
    let mut file = format!("{host}/{}", segments.join("/"));
    if let Some(query) = query {
        file.push('~');
        file.push_str(query);
    }
    Some(file)
}

async fn answer(State(replay): State<Arc<Replay>>, headers: HeaderMap, uri: Uri) -> Response {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("localhost");
    let base = format!("http://{host}");
    let requested = uri.path_and_query().map_or("/", |p| p.as_str());
    let (prefix, origin) = UPSTREAMS
        .into_iter()
        .find(|(prefix, _)| {
            prefix.is_empty()
                || requested
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
        .unwrap_or(UPSTREAMS[1]);
    let path = &requested[prefix.len()..];
    let key = format!("{} {path}", origin.trim_start_matches("https://"));
    let recorded = match replay.lookup(&key) {
        Some(recorded) => recorded,
        None => match replay.record(&key, origin, path).await {
            Ok(recorded) => recorded,
            Err(why) => {
                eprintln!("open-vsx-replay: {why}");
                return (
                    StatusCode::NOT_FOUND,
                    [(header::CONTENT_TYPE, "application/json")],
                    serde_json::json!({ "error": why }).to_string(),
                )
                    .into_response();
            }
        },
    };
    respond(recorded, &base)
}

/// Open VSX's URLs in `text`, pointing at the replay at `base` instead.
fn pointed_here(text: &str, base: &str) -> String {
    UPSTREAMS
        .into_iter()
        .fold(text.to_owned(), |text, (prefix, origin)| {
            text.replace(origin, &format!("{base}{prefix}"))
        })
}

fn respond(recorded: Recorded, base: &str) -> Response {
    let status = StatusCode::from_u16(recorded.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut response = match &recorded.content_type {
        Some(content_type) if is_text(content_type) => {
            pointed_here(&String::from_utf8_lossy(&recorded.bytes), base).into_response()
        }
        _ => recorded.bytes.into_response(),
    };
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.remove(header::CONTENT_TYPE);
    if let Some(content_type) = recorded
        .content_type
        .as_deref()
        .and_then(|v| v.parse().ok())
    {
        headers.insert(header::CONTENT_TYPE, content_type);
    }
    if let Some(location) = recorded
        .location
        .as_deref()
        .and_then(|v| pointed_here(v, base).parse().ok())
    {
        headers.insert(header::LOCATION, location);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bodies_are_kept_by_host_and_path() {
        assert_eq!(
            body_file("open-vsx.org /api/ms-python/debugpy").as_deref(),
            Some("open-vsx.org/api/ms-python/debugpy")
        );
        assert_eq!(
            body_file("open-vsx.org /api/a/b/universal/version-references?size=100&offset=0")
                .as_deref(),
            Some("open-vsx.org/api/a/b/universal/version-references~size=100&offset=0")
        );
        assert_eq!(
            body_file("openvsx.eclipsecontent.org /a/b/1.0.0/a.b-1.0.0@linux-x64.sigzip")
                .as_deref(),
            Some("openvsx.eclipsecontent.org/a/b/1.0.0/a.b-1.0.0@linux-x64.sigzip")
        );
        for bad in [
            "open-vsx.org /api/../../etc/passwd",
            "open-vsx.org /",
            "open-vsx.org /api/a?x=../b",
            "open-vsx.org /api/a b",
        ] {
            assert_eq!(body_file(bad), None, "{bad}");
        }
    }

    #[test]
    fn open_vsxs_urls_point_at_the_replay() {
        assert_eq!(
            pointed_here(
                r#"{"a":"https://open-vsx.org/api/x","b":"https://openvsx.eclipsecontent.org/x/y"}"#,
                "http://127.0.0.1:9"
            ),
            r#"{"a":"http://127.0.0.1:9/api/x","b":"http://127.0.0.1:9/cdn/x/y"}"#
        );
    }
}
