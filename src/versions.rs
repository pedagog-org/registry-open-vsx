use std::collections::BTreeMap;

use pedagog_registry::v1::{Error, Version};

use crate::api::{Extension, Id, PLATFORMS, target};
use crate::fetch::{self, newest_first};
use crate::upstream::{Upstream, all};

/// Every version with a file for one of Pedagog's targets, newest first.
pub async fn versions(upstream: &Upstream, id: &str) -> Result<Vec<Version>, Error> {
    let id = Id::parse(id)?;
    let found = all(PLATFORMS.map(|platform| {
        let upstream = upstream.clone();
        let id = id.clone();
        async move { fetch::query(&upstream, &id, platform).await }
    }))
    .await?;
    let found: Vec<Extension> = found.into_iter().flatten().collect();
    if found.is_empty() && fetch::latest(upstream, &id).await?.is_none() {
        return Err(Error::NotFound {
            what: format!("{id} on Open VSX"),
        });
    }
    Ok(merged(found))
}

/// One `Version` per version, from its entry per platform.
fn merged(found: Vec<Extension>) -> Vec<Version> {
    let mut versions: BTreeMap<String, Version> = BTreeMap::new();
    for extension in found {
        let Some(target) = target(&extension.target_platform) else {
            continue;
        };
        let version = versions
            .entry(extension.version.clone())
            .or_insert_with(|| Version {
                version: extension.version.clone(),
                prerelease: false,
                licence: extension.license.clone(),
                targets: Vec::new(),
                requires: extension
                    .engines
                    .vscode
                    .iter()
                    .map(|range| ("vscode".to_owned(), range.clone()))
                    .collect(),
            });
        version.prerelease |= extension.pre_release
            || semver::Version::parse(&extension.version).is_ok_and(|v| !v.pre.is_empty());
        if !version.targets.contains(&target) {
            version.targets.push(target);
        }
    }
    let mut versions: Vec<Version> = versions.into_values().collect();
    for version in &mut versions {
        version.targets.sort();
    }
    versions.sort_by(|a, b| newest_first(&a.version, &b.version));
    versions
}

#[cfg(test)]
mod tests {
    use pedagog_registry::v1::Target;
    use serde_json::json;

    use super::*;

    fn extension(version: &str, platform: &str, pre_release: bool) -> Extension {
        serde_json::from_value(json!({
            "namespace": "a", "name": "b", "version": version, "targetPlatform": platform,
            "preRelease": pre_release, "license": "MIT", "engines": { "vscode": "^1.90.0" },
        }))
        .unwrap()
    }

    #[test]
    fn platforms_of_one_version_merge() {
        let versions = merged(vec![
            extension("1.0.0", "linux-x64", false),
            extension("1.1.0", "universal", true),
            extension("1.0.0", "linux-arm64", false),
            extension("1.0.0", "darwin-arm64", false),
            extension("0.9.0-dev", "universal", false),
        ]);
        assert_eq!(
            versions,
            [
                Version {
                    version: "1.1.0".into(),
                    prerelease: true,
                    licence: Some("MIT".into()),
                    targets: vec![Target::Any],
                    requires: [("vscode".into(), "^1.90.0".into())].into(),
                },
                Version {
                    version: "1.0.0".into(),
                    prerelease: false,
                    licence: Some("MIT".into()),
                    targets: vec![Target::LinuxArm64, Target::LinuxX64],
                    requires: [("vscode".into(), "^1.90.0".into())].into(),
                },
                Version {
                    version: "0.9.0-dev".into(),
                    prerelease: true,
                    licence: Some("MIT".into()),
                    targets: vec![Target::Any],
                    requires: [("vscode".into(), "^1.90.0".into())].into(),
                },
            ]
        );
    }
}
