//! What Open VSX answers, the parts this interface reads.

use std::collections::BTreeMap;

use pedagog_registry::v1::{Error, Target};
use serde::Deserialize;

/// Results come in pages of at most this many.
pub const PAGE: usize = 100;

/// An extension's id, `namespace.name`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Id {
    pub namespace: String,
    pub name: String,
}

impl Id {
    pub fn parse(id: &str) -> Result<Id, Error> {
        match id.split_once('.') {
            Some((namespace, name))
                if !namespace.is_empty()
                    && !name.is_empty()
                    && !name.contains('.')
                    && id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) =>
            {
                Ok(Id {
                    namespace: namespace.into(),
                    name: name.into(),
                })
            }
            _ => Err(Error::Invalid {
                why: format!("`{id}` isn't an Open VSX extension id (`namespace.name`)"),
            }),
        }
    }

    pub fn path(&self) -> String {
        format!("{}/{}", self.namespace, self.name)
    }
}

impl std::fmt::Display for Id {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.namespace, self.name)
    }
}

/// Open VSX's name for one of Pedagog's targets.
pub fn platform(target: &Target) -> Result<&'static str, Error> {
    match target {
        Target::LinuxArm64 => Ok("linux-arm64"),
        Target::LinuxX64 => Ok("linux-x64"),
        Target::Any => Ok(UNIVERSAL),
        Target::Other(other) => Err(Error::Incompatible {
            why: format!("Open VSX has no target for {other}"),
        }),
    }
}

pub const UNIVERSAL: &str = "universal";

/// The Open VSX platforms that are Pedagog targets.
pub const PLATFORMS: [&str; 3] = [UNIVERSAL, "linux-x64", "linux-arm64"];

/// Pedagog's target for an Open VSX platform, if it is one.
pub fn target(platform: &str) -> Option<Target> {
    match platform {
        UNIVERSAL => Some(Target::Any),
        "linux-x64" => Some(Target::LinuxX64),
        "linux-arm64" => Some(Target::LinuxArm64),
        _ => None,
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct Engines {
    pub vscode: Option<String>,
}

/// A page of `GET /api/<ns>/<name>/<platform>/version-references`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct References {
    #[serde(default)]
    pub total_size: usize,
    #[serde(default)]
    pub versions: Vec<Reference>,
}

/// One version for one platform, without its details.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reference {
    pub version: String,
    pub target_platform: String,
    #[serde(default)]
    pub engines: Engines,
}

/// A page of `GET /api/v2/-/query`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Query {
    #[serde(default)]
    pub total_size: usize,
    #[serde(default)]
    pub extensions: Vec<Extension>,
}

/// One version for one platform (`GET /api/<ns>/<name>/<platform>/<version>`).
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Extension {
    pub namespace: String,
    pub name: String,
    pub version: String,
    pub target_platform: String,
    #[serde(default)]
    pub pre_release: bool,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub engines: Engines,
    /// `extensionDependencies`.
    #[serde(default)]
    pub dependencies: Vec<Link>,
    /// `extensionPack`.
    #[serde(default)]
    pub bundled_extensions: Vec<Link>,
    #[serde(default)]
    pub deprecated: bool,
    #[serde(default)]
    pub replacement: Option<Replacement>,
    #[serde(default = "yes")]
    pub downloadable: bool,
    #[serde(default)]
    pub files: Files,
    #[serde(default)]
    pub download_sizes: BTreeMap<String, u64>,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, Deserialize)]
pub struct Link {
    pub namespace: String,
    pub extension: String,
}

impl Link {
    pub fn id(&self) -> String {
        format!("{}.{}", self.namespace, self.extension)
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Replacement {
    /// Its page: `https://open-vsx.org/extension/<ns>/<name>`.
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
}

impl Replacement {
    pub fn id(&self) -> Option<String> {
        let url = self.url.as_deref()?;
        let (_, rest) = url.rsplit_once("/extension/")?;
        let mut parts = rest.trim_end_matches('/').split('/');
        match (parts.next(), parts.next(), parts.next()) {
            (Some(namespace), Some(name), None) if !namespace.is_empty() && !name.is_empty() => {
                Some(format!("{namespace}.{name}"))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Files {
    pub download: Option<String>,
    /// The `.sigzip`.
    pub signature: Option<String>,
    /// A text file holding the VSIX's sha256.
    pub sha256: Option<String>,
    /// The signing key, PEM.
    pub public_key: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_namespace_dot_name() {
        assert_eq!(
            Id::parse("ms-python.debugpy").unwrap(),
            Id {
                namespace: "ms-python".into(),
                name: "debugpy".into()
            }
        );
        assert_eq!(
            Id::parse("ms-python.debugpy").unwrap().path(),
            "ms-python/debugpy"
        );
        for bad in [
            "debugpy",
            ".debugpy",
            "ms-python.",
            "a.b.c",
            "a/b.c",
            "a.b?x=1",
        ] {
            assert!(
                matches!(Id::parse(bad), Err(Error::Invalid { .. })),
                "{bad}"
            );
        }
    }

    #[test]
    fn targets_map_both_ways() {
        for target in [Target::LinuxArm64, Target::LinuxX64, Target::Any] {
            assert_eq!(super::target(platform(&target).unwrap()), Some(target));
        }
        assert_eq!(super::target("darwin-arm64"), None);
        assert!(matches!(
            platform(&Target::Other("linux-riscv64".into())),
            Err(Error::Incompatible { .. })
        ));
    }

    #[test]
    fn replacements_name_an_id() {
        let replacement = |url: &str| Replacement {
            url: Some(url.into()),
            display_name: None,
        };
        assert_eq!(
            replacement("https://open-vsx.org/extension/rust-lang/rust-analyzer").id(),
            Some("rust-lang.rust-analyzer".into())
        );
        assert_eq!(
            replacement("http://127.0.0.1:9/extension/a/b/").id(),
            Some("a.b".into())
        );
        assert_eq!(replacement("https://example.org/a/b").id(), None);
        assert_eq!(
            replacement("https://open-vsx.org/extension/a/b/c").id(),
            None
        );
    }
}
