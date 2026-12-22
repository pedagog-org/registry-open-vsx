use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use pedagog_registry::v1::{
    Context, Download, Error, File, Lock, Locked, Missing, Note, Provenance, Target, Wanted,
};
use sha2::{Digest, Sha256};

use crate::api::{Extension, Id, UNIVERSAL, platform};
use crate::fetch::{self, newest_first};
use crate::upstream::{Upstream, all};

/// What `verify` expects in `Provenance::kind`.
pub const SIGNED: &str = "open-vsx-signature";

/// Newest-first versions of a dependency tried before giving up, when the
/// newest that fit turn out to be pre-releases.
const TRIES: usize = 10;

/// The wanted versions and everything they need, each once: requested ones
/// first, then their dependencies and pack members as found. A pack member
/// that can't be had is left out, with a note on its pack.
pub async fn lock(
    upstream: &Upstream,
    wanted: &[Wanted],
    context: &Context,
) -> Result<Lock, Error> {
    let vscode = vscode(context)?;
    let targets = targets(context)?;
    let mut queue: VecDeque<Need> = VecDeque::new();
    let mut asked: HashMap<String, &str> = HashMap::new();
    for want in wanted {
        match asked.insert(want.id.to_ascii_lowercase(), &want.version) {
            Some(other) if other != want.version => {
                return Err(Error::Invalid {
                    why: format!("{} is wanted at both {other} and {}", want.id, want.version),
                });
            }
            Some(_) => {}
            None => queue.push_back(Need {
                id: want.id.clone(),
                how: How::Requested(want.version.clone()),
            }),
        }
    }

    let fit = Fit {
        vscode: &vscode,
        targets: &targets,
    };
    let mut seen = BTreeSet::new();
    let mut chosen: Vec<Chosen> = Vec::new();
    let mut notes: Vec<Note> = Vec::new();
    while let Some(need) = queue.pop_front() {
        if !seen.insert(need.id.to_ascii_lowercase()) {
            continue;
        }
        let id = Id::parse(&need.id)?;
        let found = match &need.how {
            How::Requested(version) => exact(upstream, &id, version, &fit).await?,
            How::Dependency { of } => newest(upstream, &id, &fit)
                .await
                .map_err(|e| needed_by(e, &id, of))?,
            How::Member { of } => match newest(upstream, &id, &fit).await {
                Ok(found) => found,
                Err(e @ (Error::NotFound { .. } | Error::Incompatible { .. })) => {
                    eprintln!("open-vsx: left {id} out of {of}'s pack: {e}");
                    notes.push(left_out(&id, of, e, &context.missing));
                    continue;
                }
                Err(e) => return Err(e),
            },
        };
        let mut children = Vec::new();
        for extension in found.values() {
            for link in &extension.dependencies {
                children.push(Need {
                    id: link.id(),
                    how: How::Dependency {
                        of: need.id.clone(),
                    },
                });
            }
            for link in &extension.bundled_extensions {
                children.push(Need {
                    id: link.id(),
                    how: How::Member {
                        of: need.id.clone(),
                    },
                });
            }
        }
        chosen.push(Chosen {
            requested: matches!(need.how, How::Requested(_)),
            id: need.id,
            children: children.iter().map(|child| child.id.clone()).collect(),
            found,
        });
        queue.extend(children);
    }
    Ok(Lock {
        locked: locked(upstream, chosen).await?,
        notes,
    })
}

/// Why Open VSX lacks a package the recipes don't list.
const UNLISTED: &str = "Open VSX doesn't have it; it may be licensed only for Microsoft's VS Code.\n\
                        Search open-vsx.org for an alternative.";

/// The note on `pack` for a member left out of it: why, from the recipes'
/// list of what Open VSX lacks (`missing`) when it's there, and what to do.
fn left_out(member: &Id, pack: &str, error: Error, missing: &BTreeMap<String, Missing>) -> Note {
    let mut lines = vec![format!("{member} is left out.")];
    match error {
        Error::NotFound { .. } => {
            let listed = missing
                .iter()
                .find(|(id, _)| id.eq_ignore_ascii_case(&member.to_string()))
                .map(|(_, listed)| listed);
            match listed {
                Some(listed) => {
                    lines.push(format!("Open VSX doesn't have it: {}", listed.why.trim()));
                    lines.extend(listed.remedy.as_deref().map(|r| r.trim().to_owned()));
                }
                None => lines.push(UNLISTED.to_owned()),
            }
        }
        Error::Incompatible { why } => lines.push(sentence(&why)),
        other => lines.push(sentence(&other.to_string())),
    }
    Note {
        id: Some(pack.to_owned()),
        label: Some("extension pack".into()),
        text: lines.join("\n"),
    }
}

/// `why` capitalised, ending in a full stop.
fn sentence(why: &str) -> String {
    let mut chars = why.trim().chars();
    let mut text: String = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    };
    if !text.ends_with('.') {
        text.push('.');
    }
    text
}

struct Need {
    id: String,
    how: How,
}

enum How {
    Requested(String),
    /// In `of`'s `extensionDependencies`: it must be found.
    Dependency {
        of: String,
    },
    /// In `of`'s `extensionPack`: left out when it can't be found.
    Member {
        of: String,
    },
}

/// A package's version: its entry for each target's file.
type Found = BTreeMap<Target, Extension>;

struct Chosen {
    id: String,
    requested: bool,
    children: Vec<String>,
    found: Found,
}

fn needed_by(error: Error, id: &Id, of: &str) -> Error {
    match error {
        Error::NotFound { what } => Error::NotFound {
            what: format!("{what} (needed by {of})"),
        },
        Error::Incompatible { why } => Error::Incompatible {
            why: format!("{why} (needed by {of}, as {id})"),
        },
        other => other,
    }
}

fn vscode(context: &Context) -> Result<semver::Version, Error> {
    let Some(text) = context.requires.get("vscode") else {
        return Err(Error::Invalid {
            why: "the context names no vscode version".into(),
        });
    };
    semver::Version::parse(text)
        .or_else(|_| semver::Version::parse(&format!("{text}.0")))
        .map_err(|_| Error::Invalid {
            why: format!("the context's vscode version `{text}` isn't a version"),
        })
}

fn targets(context: &Context) -> Result<Vec<Target>, Error> {
    let mut targets = Vec::new();
    for target in &context.targets {
        platform(target)?;
        if !targets.contains(target) {
            targets.push(target.clone());
        }
    }
    if targets.is_empty() {
        return Err(Error::Invalid {
            why: "the context names no targets".into(),
        });
    }
    Ok(targets)
}

/// What a version must fit.
struct Fit<'a> {
    vscode: &'a semver::Version,
    targets: &'a [Target],
}

impl Fit<'_> {
    /// The Open VSX platforms worth asking about.
    fn platforms(&self) -> Vec<&'static str> {
        let mut platforms = vec![UNIVERSAL];
        for target in self.targets {
            if let Ok(platform) = platform(target)
                && !platforms.contains(&platform)
            {
                platforms.push(platform);
            }
        }
        platforms
    }

    fn runs_on(&self, range: Option<&str>) -> bool {
        match range.map(str::trim) {
            None | Some("*") => true,
            Some(range) => semver::VersionReq::parse(range).is_ok_and(|r| r.matches(self.vscode)),
        }
    }

    /// The platform whose file each target takes: its own, else universal.
    /// All universal is one `any` file. `fits` says whether a platform's
    /// file exists and fits.
    fn select(
        &self,
        fits: impl Fn(&str) -> bool,
    ) -> Result<BTreeMap<Target, &'static str>, Target> {
        let mut chosen = BTreeMap::new();
        for target in self.targets {
            let own = platform(target).map_err(|_| target.clone())?;
            let platform = if fits(own) {
                own
            } else if fits(UNIVERSAL) {
                UNIVERSAL
            } else {
                return Err(target.clone());
            };
            chosen.insert(target.clone(), platform);
        }
        if chosen.values().all(|platform| *platform == UNIVERSAL) {
            return Ok([(Target::Any, UNIVERSAL)].into());
        }
        Ok(chosen)
    }
}

/// `version` of `id`, which must fit.
async fn exact(upstream: &Upstream, id: &Id, version: &str, fit: &Fit<'_>) -> Result<Found, Error> {
    let platforms = fit.platforms();
    let found = all(platforms.iter().map(|&platform| {
        let upstream = upstream.clone();
        let id = id.clone();
        let version = version.to_owned();
        async move { fetch::extension(&upstream, &id, platform, &version).await }
    }))
    .await?;
    let found: HashMap<&str, Extension> = platforms
        .into_iter()
        .zip(found)
        .filter_map(|(platform, extension)| Some((platform, extension?)))
        .collect();
    if found.is_empty() {
        return Err(Error::NotFound {
            what: format!("{id} {version} on Open VSX"),
        });
    }
    let fits = |platform: &str| {
        found
            .get(platform)
            .is_some_and(|e| e.downloadable && fit.runs_on(e.engines.vscode.as_deref()))
    };
    match fit.select(fits) {
        Ok(chosen) => Ok(chosen
            .into_iter()
            .filter_map(|(target, platform)| Some((target, found.get(platform)?.clone())))
            .collect()),
        Err(target) => Err(Error::Incompatible {
            why: unfit(id, version, &target, fit, |platform| found.get(platform)),
        }),
    }
}

/// Why no file of `version` fits `target`.
fn unfit<'a>(
    id: &Id,
    version: &str,
    target: &Target,
    fit: &Fit<'_>,
    found: impl Fn(&str) -> Option<&'a Extension>,
) -> String {
    let candidates: Vec<&Extension> = [platform(target).ok(), Some(UNIVERSAL)]
        .into_iter()
        .flatten()
        .filter_map(&found)
        .collect();
    if candidates.is_empty() {
        return format!("{id} {version} has no file for {target}");
    }
    if candidates.iter().all(|e| !e.downloadable) {
        return format!("Open VSX no longer offers {id} {version} for download");
    }
    let ranges: BTreeSet<&str> = candidates
        .iter()
        .filter_map(|e| e.engines.vscode.as_deref())
        .collect();
    let ranges: Vec<&str> = ranges.into_iter().collect();
    format!(
        "{id} {version} for {target} needs vscode {}, but the context has {}",
        ranges.join(" or "),
        fit.vscode
    )
}

/// The newest release of `id` that fits.
async fn newest(upstream: &Upstream, id: &Id, fit: &Fit<'_>) -> Result<Found, Error> {
    let platforms = fit.platforms();
    let references = all(platforms.iter().map(|&platform| {
        let upstream = upstream.clone();
        let id = id.clone();
        async move { fetch::references(&upstream, &id, platform).await }
    }))
    .await?;
    // version → platform → its vscode range
    let mut versions: BTreeMap<String, HashMap<String, Option<String>>> = BTreeMap::new();
    for reference in references.into_iter().flatten() {
        versions
            .entry(reference.version)
            .or_default()
            .insert(reference.target_platform, reference.engines.vscode);
    }
    if versions.is_empty() {
        return Err(match fetch::latest(upstream, id).await? {
            None => Error::NotFound {
                what: format!("{id} on Open VSX"),
            },
            Some(_) => Error::Incompatible {
                why: format!("{id} has no file for {}", names(fit.targets)),
            },
        });
    }
    let mut candidates: Vec<&String> = versions
        .keys()
        .filter(|version| semver::Version::parse(version).is_ok_and(|v| v.pre.is_empty()))
        .collect();
    candidates.sort_by(|a, b| newest_first(a, b));
    let mut tried = 0;
    for version in candidates {
        let platforms = &versions[version];
        let fits = |platform: &str| {
            platforms
                .get(platform)
                .is_some_and(|range| fit.runs_on(range.as_deref()))
        };
        let Ok(chosen) = fit.select(fits) else {
            continue;
        };
        if tried == TRIES {
            break;
        }
        tried += 1;
        let entries = all(chosen.iter().map(|(target, &platform)| {
            let upstream = upstream.clone();
            let id = id.clone();
            let version = version.clone();
            let target = target.clone();
            async move {
                let extension = fetch::extension(&upstream, &id, platform, &version).await?;
                Ok((target, extension))
            }
        }))
        .await?;
        let found: Option<Found> = entries
            .into_iter()
            .map(|(target, extension)| Some((target, extension?)))
            .collect();
        if let Some(found) = found
            && found.values().all(|e| e.downloadable && !e.pre_release)
        {
            return Ok(found);
        }
    }
    Err(Error::Incompatible {
        why: format!(
            "no release of {id} runs on vscode {} with a file for {}",
            fit.vscode,
            names(fit.targets)
        ),
    })
}

fn names(targets: &[Target]) -> String {
    targets
        .iter()
        .map(Target::to_string)
        .collect::<Vec<_>>()
        .join(" and ")
}

/// The chosen packages with their files' checksums, sizes and signatures.
async fn locked(upstream: &Upstream, chosen: Vec<Chosen>) -> Result<Vec<Locked>, Error> {
    let keys: BTreeSet<String> = chosen
        .iter()
        .flat_map(|c| c.found.values())
        .filter_map(|e| e.files.public_key.clone())
        .collect();
    let keys: Vec<String> = keys.into_iter().collect();
    let pems = all(keys.iter().map(|url| {
        let upstream = upstream.clone();
        let url = url.clone();
        async move { key(&upstream, &url).await }
    }))
    .await?;
    let keys: HashMap<String, String> = keys.into_iter().zip(pems).collect();

    let jobs: Vec<(usize, Target, Extension)> = chosen
        .iter()
        .enumerate()
        .flat_map(|(index, c)| {
            c.found
                .iter()
                .map(move |(target, extension)| (index, target.clone(), extension.clone()))
        })
        .collect();
    let files = all(jobs.into_iter().map(|(index, target, extension)| {
        let upstream = upstream.clone();
        let key = extension
            .files
            .public_key
            .as_ref()
            .and_then(|url| keys.get(url))
            .cloned();
        async move {
            let file = file(&upstream, &extension, key).await?;
            Ok((index, target, file))
        }
    }))
    .await?;

    let ids: HashMap<String, &str> = chosen
        .iter()
        .map(|c| (c.id.to_ascii_lowercase(), c.id.as_str()))
        .collect();
    let mut locked: Vec<Locked> = chosen
        .iter()
        .map(|c| {
            let first = c.found.values().next();
            let mut depends: Vec<String> = Vec::new();
            for child in &c.children {
                if let Some(id) = ids.get(&child.to_ascii_lowercase())
                    && !depends.iter().any(|d| d == id)
                {
                    depends.push((*id).to_owned());
                }
            }
            Locked {
                id: c.id.clone(),
                version: first.map(|e| e.version.clone()).unwrap_or_default(),
                requested: c.requested,
                licence: first.and_then(|e| e.license.clone()),
                depends,
                files: BTreeMap::new(),
            }
        })
        .collect();
    for (index, target, file) in files {
        locked[index].files.insert(target, file);
    }
    Ok(locked)
}

async fn key(upstream: &Upstream, url: &str) -> Result<String, Error> {
    let pem = upstream.bytes(url).await?;
    String::from_utf8(pem)
        .map(|pem| pem.trim().to_owned())
        .map_err(|_| Error::Unavailable {
            why: format!("the key at {url} isn't text"),
            retry_after: None,
        })
}

async fn file(
    upstream: &Upstream,
    extension: &Extension,
    key: Option<String>,
) -> Result<File, Error> {
    let what = format!(
        "{}.{} {} ({})",
        extension.namespace, extension.name, extension.version, extension.target_platform
    );
    let missing = |thing: &str| Error::Incompatible {
        why: format!("Open VSX gives no {thing} for {what}, so it can't be locked"),
    };
    let files = &extension.files;
    let url = files.download.clone().ok_or_else(|| missing("file"))?;
    let sha256_url = files.sha256.clone().ok_or_else(|| missing("sha256"))?;
    let size = *extension
        .download_sizes
        .get(&extension.target_platform)
        .ok_or_else(|| missing("size"))?;
    let name = url
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(&url)
        .to_owned();

    let signature = match (&files.signature, key) {
        (Some(sigzip), Some(key)) => Some((sigzip.clone(), key)),
        _ => None,
    };
    let (sha256, signature) = tokio::try_join!(
        async {
            let text = upstream.bytes(&sha256_url).await?;
            checksum(&text).ok_or_else(|| Error::Unavailable {
                why: format!("Open VSX's sha256 for {what} doesn't read"),
                retry_after: None,
            })
        },
        async {
            match signature {
                None => Ok(None),
                Some((url, key)) => {
                    let sigzip = upstream.bytes(&url).await?;
                    Ok(Some(Provenance {
                        kind: SIGNED.into(),
                        key: Some(key),
                        signature: Some(Download {
                            url,
                            sha256: hex(&Sha256::digest(&sigzip)),
                            size: sigzip.len() as u64,
                        }),
                        data: Default::default(),
                    }))
                }
            }
        },
    )?;
    Ok(File {
        name,
        download: Download { url, sha256, size },
        provenance: signature,
    })
}

/// A `.sha256` file's checksum, lowercase.
fn checksum(text: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(text).ok()?;
    let sum = text.split_whitespace().next()?.to_ascii_lowercase();
    (sum.len() == 64 && sum.chars().all(|c| c.is_ascii_hexdigit())).then_some(sum)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fit_check(vscode: &str, range: Option<&str>) -> bool {
        let vscode = semver::Version::parse(vscode).unwrap();
        Fit {
            vscode: &vscode,
            targets: &[],
        }
        .runs_on(range)
    }

    #[test]
    fn engines_are_semver_ranges() {
        assert!(fit_check("1.127.0", Some("^1.92.0")));
        assert!(fit_check("1.127.0", Some("^1.110.0-20260204")));
        assert!(fit_check("1.127.0", Some(">=1.60.0")));
        assert!(fit_check("1.127.0", Some("*")));
        assert!(fit_check("1.127.0", None));
        assert!(!fit_check("1.127.0", Some("^1.128.0")));
        assert!(!fit_check("1.127.0", Some("not a range")));
    }

    #[test]
    fn targets_take_their_own_file_else_universal() {
        let vscode = semver::Version::new(1, 127, 0);
        let both = [Target::LinuxArm64, Target::LinuxX64];
        let fit = Fit {
            vscode: &vscode,
            targets: &both,
        };
        let has = |platforms: &'static [&'static str]| move |p: &str| platforms.contains(&p);
        assert_eq!(
            fit.select(has(&["linux-arm64", "linux-x64", "universal"])),
            Ok([
                (Target::LinuxArm64, "linux-arm64"),
                (Target::LinuxX64, "linux-x64")
            ]
            .into())
        );
        assert_eq!(
            fit.select(has(&["linux-x64", "universal"])),
            Ok([
                (Target::LinuxArm64, "universal"),
                (Target::LinuxX64, "linux-x64")
            ]
            .into())
        );
        assert_eq!(
            fit.select(has(&["universal", "darwin-arm64"])),
            Ok([(Target::Any, "universal")].into())
        );
        assert_eq!(fit.select(has(&["linux-x64"])), Err(Target::LinuxArm64));
        let any = Fit {
            vscode: &vscode,
            targets: &[Target::Any],
        };
        assert_eq!(any.select(has(&["linux-x64"])), Err(Target::Any));
    }

    #[test]
    fn the_context_needs_a_vscode_version_and_targets() {
        let context = |requires: &[(&str, &str)], targets: Vec<Target>| Context {
            targets,
            requires: requires
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            missing: Default::default(),
        };
        assert_eq!(
            vscode(&context(&[("vscode", "1.127")], vec![])),
            Ok(semver::Version::new(1, 127, 0))
        );
        assert!(matches!(
            vscode(&context(&[], vec![])),
            Err(Error::Invalid { .. })
        ));
        assert!(matches!(
            vscode(&context(&[("vscode", "latest")], vec![])),
            Err(Error::Invalid { .. })
        ));
        assert_eq!(
            targets(&context(&[], vec![Target::LinuxX64, Target::LinuxX64])),
            Ok(vec![Target::LinuxX64])
        );
        assert!(matches!(
            targets(&context(&[], vec![])),
            Err(Error::Invalid { .. })
        ));
        assert!(matches!(
            targets(&context(&[], vec![Target::Other("linux-riscv64".into())])),
            Err(Error::Incompatible { .. })
        ));
    }

    #[test]
    fn a_left_out_member_says_why_and_what_to_do() {
        let pylance = Id::parse("ms-python.vscode-pylance").unwrap();
        let missing: BTreeMap<String, Missing> = [(
            "MS-Python.vscode-pylance".to_owned(),
            Missing {
                why: "Microsoft licenses Pylance only for its own VS Code.".into(),
                remedy: Some(
                    "For the same features, add detachhead.basedpyright (open source, on Open VSX)."
                        .into(),
                ),
            },
        )]
        .into();
        let gone = || Error::NotFound {
            what: "ms-python.vscode-pylance on Open VSX".into(),
        };
        let listed = left_out(&pylance, "ms-python.python", gone(), &missing);
        assert_eq!(listed.id.as_deref(), Some("ms-python.python"));
        assert_eq!(listed.label.as_deref(), Some("extension pack"));
        assert_eq!(
            listed.text,
            "ms-python.vscode-pylance is left out.\n\
             Open VSX doesn't have it: Microsoft licenses Pylance only for its own VS Code.\n\
             For the same features, add detachhead.basedpyright (open source, on Open VSX)."
        );

        let unlisted = left_out(&pylance, "ms-python.python", gone(), &BTreeMap::new());
        assert_eq!(
            unlisted.text,
            "ms-python.vscode-pylance is left out.\n\
             Open VSX doesn't have it; it may be licensed only for Microsoft's VS Code.\n\
             Search open-vsx.org for an alternative."
        );

        let mut no_remedy = missing.clone();
        if let Some(entry) = no_remedy.values_mut().next() {
            entry.remedy = None;
        }
        assert_eq!(
            left_out(&pylance, "ms-python.python", gone(), &no_remedy)
                .text
                .lines()
                .count(),
            2
        );

        let old = left_out(
            &pylance,
            "ms-python.python",
            Error::Incompatible {
                why: "no release of ms-python.vscode-pylance runs on vscode 1.127.0".into(),
            },
            &missing,
        );
        assert_eq!(
            old.text,
            "ms-python.vscode-pylance is left out.\n\
             No release of ms-python.vscode-pylance runs on vscode 1.127.0."
        );
    }

    #[test]
    fn checksums_are_64_hex_digits() {
        let sum = "C76E5E42853643C9D5ED04F98B1E9992BB8703FCF774A472531735FA43D425D6";
        assert_eq!(
            checksum(format!("{sum}  a.vsix\n").as_bytes()),
            Some(sum.to_ascii_lowercase())
        );
        assert_eq!(checksum(b"abc"), None);
        assert_eq!(checksum(b""), None);
    }
}
