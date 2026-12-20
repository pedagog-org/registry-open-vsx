//! The Open VSX requests this interface makes.

use std::cmp::Ordering;

use pedagog_registry::v1::Error;
use serde::de::DeserializeOwned;

use crate::api::{Extension, Id, PAGE, Query, Reference, References};
use crate::upstream::{Upstream, all};

/// Every version of `id` for `platform`, with its details.
pub async fn query(upstream: &Upstream, id: &Id, platform: &str) -> Result<Vec<Extension>, Error> {
    let base = upstream.api(&format!(
        "v2/-/query?extensionId={id}&includeAllVersions=true&targetPlatform={platform}&size={PAGE}"
    ));
    paged(upstream, base, |page: Query| {
        (page.total_size, page.extensions)
    })
    .await
}

/// Every version of `id` for `platform`, without details.
pub async fn references(
    upstream: &Upstream,
    id: &Id,
    platform: &str,
) -> Result<Vec<Reference>, Error> {
    let base = upstream.api(&format!(
        "{}/{platform}/version-references?size={PAGE}",
        id.path()
    ));
    paged(upstream, base, |page: References| {
        (page.total_size, page.versions)
    })
    .await
}

/// One version of `id` for `platform`, if Open VSX has it.
pub async fn extension(
    upstream: &Upstream,
    id: &Id,
    platform: &str,
    version: &str,
) -> Result<Option<Extension>, Error> {
    if !version
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-+.".contains(c))
    {
        return Err(Error::Invalid {
            why: format!("`{version}` isn't a version"),
        });
    }
    upstream
        .json(&upstream.api(&format!("{}/{platform}/{version}", id.path())))
        .await
}

/// The newest version of `id`, if Open VSX has it at all.
pub async fn latest(upstream: &Upstream, id: &Id) -> Result<Option<Extension>, Error> {
    upstream.json(&upstream.api(&id.path())).await
}

/// Fetches the first page, then the rest at once.
async fn paged<P, T>(
    upstream: &Upstream,
    base: String,
    read: fn(P) -> (usize, Vec<T>),
) -> Result<Vec<T>, Error>
where
    P: DeserializeOwned + Send + 'static,
    T: Send + 'static,
{
    let page = |offset: usize| {
        let upstream = upstream.clone();
        let url = format!("{base}&offset={offset}");
        async move {
            Ok(upstream
                .json::<P>(&url)
                .await?
                .map(read)
                .unwrap_or((0, Vec::new())))
        }
    };
    let (total, mut items) = page(0).await?;
    let rest = all((PAGE..total).step_by(PAGE).map(page)).await?;
    for (_, more) in rest {
        items.extend(more);
    }
    Ok(items)
}

/// Newest first, by semver where both read as one.
pub fn newest_first(a: &str, b: &str) -> Ordering {
    match (semver::Version::parse(a), semver::Version::parse(b)) {
        (Ok(a), Ok(b)) => b.cmp(&a),
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
        (Err(_), Err(_)) => b.cmp(a),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_comes_first() {
        let mut versions = vec![
            "2024.11.0-dev",
            "2025.4.1",
            "nightly",
            "2025.10.0",
            "2024.11.0",
        ];
        versions.sort_by(|a, b| newest_first(a, b));
        assert_eq!(
            versions,
            [
                "2025.10.0",
                "2025.4.1",
                "2024.11.0",
                "2024.11.0-dev",
                "nightly"
            ]
        );
    }
}
