//! Requests to Open VSX, with its answers turned into the contract's errors.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use pedagog_registry::v1::Error;
use reqwest::StatusCode;
use serde::de::DeserializeOwned;

/// `listen` drops a call after 15 s, so one request gives up well before.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// An Open VSX: open-vsx.org, a self-hosted one, or the replay.
#[derive(Clone)]
pub struct Upstream {
    client: reqwest::Client,
    base: Arc<str>,
}

impl Upstream {
    pub fn new(base: &str) -> Result<Upstream, String> {
        let client = reqwest::Client::builder()
            .user_agent(concat!("registry-open-vsx/", env!("CARGO_PKG_VERSION")))
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(|e| format!("couldn't make an HTTP client: {e}"))?;
        Ok(Upstream {
            client,
            base: base.trim_end_matches('/').into(),
        })
    }

    /// The URL of an API path (`ms-python/debugpy/versions`).
    pub fn api(&self, path: &str) -> String {
        format!("{}/api/{path}", self.base)
    }

    /// The body, or `None` when Open VSX has no such thing.
    pub async fn get(&self, url: &str) -> Result<Option<Vec<u8>>, Error> {
        let unavailable = |e: reqwest::Error| Error::Unavailable {
            why: format!("Open VSX didn't answer {url}: {e}"),
            retry_after: None,
        };
        let response = self.client.get(url).send().await.map_err(unavailable)?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
            let retry_after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse().ok());
            return Err(Error::Unavailable {
                why: format!("Open VSX answered {status} for {url}"),
                retry_after,
            });
        }
        if !status.is_success() {
            return Err(Error::Invalid {
                why: format!("Open VSX answered {status} for {url}"),
            });
        }
        Ok(Some(response.bytes().await.map_err(unavailable)?.to_vec()))
    }

    /// The body, where Open VSX promised one.
    pub async fn bytes(&self, url: &str) -> Result<Vec<u8>, Error> {
        self.get(url).await?.ok_or_else(|| Error::Unavailable {
            why: format!("Open VSX lists {url} but answers 404 for it"),
            retry_after: None,
        })
    }

    pub async fn json<T: DeserializeOwned>(&self, url: &str) -> Result<Option<T>, Error> {
        let Some(body) = self.get(url).await? else {
            return Ok(None);
        };
        serde_json::from_slice(&body)
            .map(Some)
            .map_err(|e| Error::Unavailable {
                why: format!("Open VSX's answer for {url} doesn't read: {e}"),
                retry_after: None,
            })
    }
}

/// Runs the futures at once and answers in their order, or with the first
/// error. Dropping it, or an error, cancels the rest.
pub async fn all<T, F>(futures: impl IntoIterator<Item = F>) -> Result<Vec<T>, Error>
where
    T: Send + 'static,
    F: Future<Output = Result<T, Error>> + Send + 'static,
{
    let mut set = tokio::task::JoinSet::new();
    let mut count = 0;
    for (index, future) in futures.into_iter().enumerate() {
        set.spawn(async move { (index, future.await) });
        count += 1;
    }
    let mut answers: Vec<Option<T>> = (0..count).map(|_| None).collect();
    while let Some(joined) = set.join_next().await {
        let (index, answer) = match joined {
            Ok(joined) => joined,
            Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
            Err(e) => {
                return Err(Error::Unavailable {
                    why: format!("a request was cancelled: {e}"),
                    retry_after: None,
                });
            }
        };
        answers[index] = Some(answer?);
    }
    Ok(answers.into_iter().flatten().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn all_keeps_the_order() {
        let answers = block_on(all((0..5u64).map(|n| async move {
            tokio::time::sleep(Duration::from_millis(50 - n * 10)).await;
            Ok(n)
        })));
        assert_eq!(answers, Ok(vec![0, 1, 2, 3, 4]));
    }

    #[test]
    fn all_answers_the_first_error() {
        let answers = block_on(all((0..3u64).map(|n| async move {
            if n == 1 {
                Err(Error::NotFound { what: "one".into() })
            } else {
                tokio::time::sleep(Duration::from_secs(60)).await;
                Ok(n)
            }
        })));
        assert_eq!(answers, Err(Error::NotFound { what: "one".into() }));
    }

    #[test]
    fn the_base_loses_its_trailing_slash() {
        let upstream = Upstream::new("http://localhost:1/").unwrap();
        assert_eq!(
            upstream.api("a/b/versions"),
            "http://localhost:1/api/a/b/versions"
        );
    }
}
