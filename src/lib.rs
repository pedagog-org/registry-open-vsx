//! The Open VSX registry interface for Pedagog, and a replay of Open VSX for
//! tests.

mod api;
mod fetch;
mod lock;
pub mod replay;
mod signals;
mod upstream;
mod verify;
mod versions;

use std::path::Path;

use pedagog_registry::v1::{
    Context, Error, File, Lock, Registry, Signal, Verified, Version, Wanted,
};

/// Where Open VSX is, when `OPEN_VSX_URL` doesn't say.
pub const DEFAULT_URL: &str = "https://open-vsx.org";

pub struct OpenVsx {
    upstream: upstream::Upstream,
}

impl OpenVsx {
    /// Open VSX at `url` (`https://open-vsx.org`).
    pub fn new(url: &str) -> Result<OpenVsx, String> {
        Ok(OpenVsx {
            upstream: upstream::Upstream::new(url)?,
        })
    }

    /// Open VSX at `OPEN_VSX_URL`, or open-vsx.org.
    pub fn from_env() -> Result<OpenVsx, String> {
        OpenVsx::new(
            std::env::var("OPEN_VSX_URL")
                .ok()
                .filter(|url| !url.trim().is_empty())
                .as_deref()
                .unwrap_or(DEFAULT_URL),
        )
    }
}

impl Registry for OpenVsx {
    async fn versions(&self, id: &str) -> Result<Vec<Version>, Error> {
        versions::versions(&self.upstream, id).await
    }

    async fn lock(&self, wanted: &[Wanted], context: &Context) -> Result<Lock, Error> {
        lock::lock(&self.upstream, wanted, context).await
    }

    async fn verify(
        &self,
        file: &File,
        path: &Path,
        signature: Option<&Path>,
    ) -> Result<Verified, Error> {
        verify::verify(file, path, signature).await
    }

    async fn signals(&self, ids: &[String]) -> Result<Vec<Signal>, Error> {
        signals::signals(&self.upstream, ids).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use std::collections::BTreeMap;

    use pedagog_registry::v1::{Missing, Note, Target};

    use super::*;
    use crate::replay::Replay;

    /// Serves `replay` on its own thread and runtime, for the life of the
    /// tests; answers its URL.
    pub(crate) fn serve(replay: Replay) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                    axum::serve(listener, replay.router()).await.unwrap();
                })
        });
        url
    }

    /// The replay of `fixtures/`, shared by the tests. `OPEN_VSX_RECORD=1`
    /// records what's missing from open-vsx.org.
    fn replay() -> &'static str {
        static URL: OnceLock<String> = OnceLock::new();
        URL.get_or_init(|| {
            let record = std::env::var("OPEN_VSX_RECORD").is_ok_and(|v| v == "1");
            let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures");
            serve(Replay::load(fixtures.as_ref(), record).unwrap())
        })
    }

    fn open_vsx() -> OpenVsx {
        OpenVsx::new(replay()).unwrap()
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn context(targets: &[Target], vscode: &str) -> Context {
        Context {
            targets: targets.to_vec(),
            requires: [("vscode".into(), vscode.into())].into(),
            missing: Default::default(),
        }
    }

    /// What the recipes say Open VSX lacks: Pylance, with why and instead.
    fn pylance_listed() -> BTreeMap<String, Missing> {
        [(
            "ms-python.vscode-pylance".into(),
            Missing {
                why: "Microsoft licenses Pylance only for its own VS Code.".into(),
                remedy: Some(
                    "For the same features, add detachhead.basedpyright (open source, on Open VSX)."
                        .into(),
                ),
            },
        )]
        .into()
    }

    fn debugpy(version: &str) -> Vec<Wanted> {
        vec![Wanted {
            id: "ms-python.debugpy".into(),
            version: version.into(),
        }]
    }

    fn both() -> Context {
        context(&[Target::LinuxArm64, Target::LinuxX64], "1.127.0")
    }

    #[test]
    fn versions_are_newest_first_with_linux_targets() {
        let versions = block_on(open_vsx().versions("ms-python.debugpy")).unwrap();
        assert_eq!(versions.len(), 20);
        assert_eq!(
            versions[0],
            Version {
                version: "2026.6.0".into(),
                prerelease: false,
                licence: Some("MIT".into()),
                targets: vec![Target::LinuxArm64, Target::LinuxX64, Target::Any],
                requires: [("vscode".into(), "^1.92.0".into())].into(),
            }
        );
        let version = |v: &str| versions.iter().find(|x| x.version == v).unwrap();
        assert!(version("2024.11.0-dev").prerelease);
        assert_eq!(version("2024.4.0").targets, [Target::LinuxX64]);
        assert_eq!(version("2024.0.0").requires["vscode"], "^1.78.0");
    }

    #[test]
    fn versions_of_a_missing_extension_are_not_found() {
        assert_eq!(
            block_on(open_vsx().versions("ms-python.vscode-pylance")),
            Err(Error::NotFound {
                what: "ms-python.vscode-pylance on Open VSX".into()
            })
        );
        assert!(matches!(
            block_on(open_vsx().versions("debugpy")),
            Err(Error::Invalid { .. })
        ));
    }

    #[test]
    fn lock_takes_dependencies_and_pack_members() {
        let listed = Context {
            missing: pylance_listed(),
            ..both()
        };
        let Lock { locked, notes } =
            block_on(open_vsx().lock(&debugpy("2026.6.0"), &listed)).unwrap();
        let summary: Vec<(&str, &str, bool, Vec<&str>)> = locked
            .iter()
            .map(|l| {
                (
                    l.id.as_str(),
                    l.version.as_str(),
                    l.requested,
                    l.depends.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        // ms-python.python's pack also names ms-python.vscode-pylance, which
        // isn't on Open VSX: left out, with a note saying why from the list.
        assert_eq!(
            notes,
            [Note {
                id: Some("ms-python.python".into()),
                label: Some("extension pack".into()),
                text: "ms-python.vscode-pylance is left out.\n\
                       Open VSX doesn't have it: Microsoft licenses Pylance only for its own VS Code.\n\
                       For the same features, add detachhead.basedpyright (open source, on Open VSX)."
                    .into(),
            }]
        );
        assert_eq!(
            summary,
            [
                (
                    "ms-python.debugpy",
                    "2026.6.0",
                    true,
                    vec!["ms-python.python"]
                ),
                (
                    "ms-python.python",
                    "2026.14.0",
                    false,
                    vec!["ms-python.debugpy", "ms-python.vscode-python-envs"]
                ),
                ("ms-python.vscode-python-envs", "1.46.0", false, vec![]),
            ]
        );
        for locked in &locked {
            assert_eq!(
                locked.files.keys().collect::<Vec<_>>(),
                [&Target::LinuxArm64, &Target::LinuxX64],
                "{}",
                locked.id
            );
        }
        assert_eq!(locked[0].licence.as_deref(), Some("MIT"));

        let file = &locked[0].files[&Target::LinuxX64];
        let api = format!("{}/api/ms-python/debugpy/linux-x64/2026.6.0/file", replay());
        assert_eq!(file.name, "ms-python.debugpy-2026.6.0@linux-x64.vsix");
        assert_eq!(
            file.download.url,
            format!("{api}/ms-python.debugpy-2026.6.0@linux-x64.vsix")
        );
        assert_eq!(
            file.download.sha256,
            "c7744af4bf72978f5792624a71c80e2b622a1118574fada3a903d70ac03d5bca"
        );
        assert_eq!(file.download.size, 4_700_833);
        let provenance = file.provenance.as_ref().unwrap();
        assert_eq!(provenance.kind, "open-vsx-signature");
        assert_eq!(
            provenance.key.as_deref(),
            Some(
                "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEAje+vAaSS1zHV5WHCJSa5UXvxRo6+yerEU3IEmtuEuF4=\n-----END PUBLIC KEY-----"
            )
        );
        let signature = provenance.signature.as_ref().unwrap();
        assert_eq!(
            signature.url,
            format!("{api}/ms-python.debugpy-2026.6.0@linux-x64.sigzip")
        );
        assert_eq!(
            signature.sha256,
            "8a6b39a4842ed84b13b31216ea5d54db24a33004d7b79ef2e9ad97aca7a3e222"
        );
        assert_eq!(signature.size, 17_853);
    }

    #[test]
    fn a_missing_version_is_not_found() {
        assert_eq!(
            block_on(open_vsx().lock(&debugpy("9.9.9"), &both())),
            Err(Error::NotFound {
                what: "ms-python.debugpy 9.9.9 on Open VSX".into()
            })
        );
    }

    #[test]
    fn an_older_vscode_is_incompatible() {
        let old = context(&[Target::LinuxArm64, Target::LinuxX64], "1.80.0");
        assert_eq!(
            block_on(open_vsx().lock(&debugpy("2026.6.0"), &old)),
            Err(Error::Incompatible {
                why: "ms-python.debugpy 2026.6.0 for linux-arm64 needs vscode ^1.92.0, but the context has 1.80.0".into()
            })
        );
    }

    #[test]
    fn signals_name_deprecations_and_replacements() {
        let ids = [
            "ms-python.debugpy",
            "rust-lang.rust",
            "coenraads.bracket-pair-colorizer-2",
            "ms-python.vscode-pylance",
        ]
        .map(String::from);
        let signals = block_on(open_vsx().signals(&ids)).unwrap();
        assert_eq!(
            signals,
            [
                Signal {
                    id: "rust-lang.rust".into(),
                    kind: pedagog_registry::v1::SignalKind::Deprecated,
                    version: None,
                    replacement: Some("rust-lang.rust-analyzer".into()),
                    note: Some("Open VSX marks it deprecated and suggests rust-analyzer; it no longer offers it for download".into()),
                },
                Signal {
                    id: "coenraads.bracket-pair-colorizer-2".into(),
                    kind: pedagog_registry::v1::SignalKind::Deprecated,
                    version: None,
                    replacement: None,
                    note: Some("Open VSX marks it deprecated".into()),
                },
            ]
        );
        assert_eq!(block_on(open_vsx().signals(&[])), Ok(vec![]));
    }

    /// A replay of hand-written responses, in a fresh folder.
    struct Synthetic {
        dir: std::path::PathBuf,
        url: String,
    }

    impl Synthetic {
        fn new(name: &str, responses: serde_json::Value) -> Synthetic {
            let dir = std::env::temp_dir()
                .join(format!("open-vsx-synthetic-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let mut manifest = serde_json::Map::new();
            for (index, (key, response)) in responses.as_object().unwrap().iter().enumerate() {
                let mut entry = serde_json::json!({ "status": response["status"] });
                if let Some(body) = response.get("json") {
                    let file = format!("{index}.json");
                    std::fs::write(dir.join(&file), body.to_string()).unwrap();
                    entry["body"] = file.into();
                    entry["content_type"] = "application/json".into();
                }
                if let Some(text) = response.get("text") {
                    let file = format!("{index}.body");
                    std::fs::write(dir.join(&file), text.as_str().unwrap()).unwrap();
                    entry["body"] = file.into();
                    entry["content_type"] = "text/plain".into();
                }
                manifest.insert(key.clone(), entry);
            }
            std::fs::write(
                dir.join("responses.json"),
                serde_json::Value::Object(manifest).to_string(),
            )
            .unwrap();
            let url = serve(Replay::load(&dir, false).unwrap());
            Synthetic { dir, url }
        }

        fn open_vsx(&self) -> OpenVsx {
            OpenVsx::new(&self.url).unwrap()
        }
    }

    impl Drop for Synthetic {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// `pedagog.<name>` 1.0.0, universal and unsigned.
    fn universal(name: &str, dependencies: &[&str], pack: &[&str]) -> serde_json::Value {
        let links = |ids: &[&str]| {
            ids.iter()
                .map(|id| {
                    let (namespace, extension) = id.split_once('.').unwrap();
                    serde_json::json!({ "namespace": namespace, "extension": extension })
                })
                .collect::<Vec<_>>()
        };
        let file =
            format!("https://open-vsx.org/api/pedagog/{name}/1.0.0/file/pedagog.{name}-1.0.0");
        serde_json::json!({
            "status": 200,
            "json": {
                "namespace": "pedagog", "name": name, "version": "1.0.0",
                "targetPlatform": "universal", "engines": { "vscode": "^1.90.0" },
                "dependencies": links(dependencies), "bundledExtensions": links(pack),
                "files": { "download": format!("{file}.vsix"), "sha256": format!("{file}.sha256") },
                "downloadSizes": { "universal": 3 },
            },
        })
    }

    fn sha256(name: &str) -> (String, serde_json::Value) {
        (
            format!("open-vsx.org /api/pedagog/{name}/1.0.0/file/pedagog.{name}-1.0.0.sha256"),
            serde_json::json!({ "status": 200, "text": "A".repeat(64) }),
        )
    }

    fn wanted(name: &str) -> Vec<Wanted> {
        vec![Wanted {
            id: format!("pedagog.{name}"),
            version: "1.0.0".into(),
        }]
    }

    #[test]
    fn a_missing_pack_member_is_left_out() {
        let (key, sum) = sha256("pack");
        let synthetic = Synthetic::new(
            "pack",
            serde_json::json!({
                "open-vsx.org /api/pedagog/pack/universal/1.0.0": universal("pack", &[], &["pedagog.gone"]),
                key: sum,
            }),
        );
        let Lock { locked, notes } =
            block_on(synthetic.open_vsx().lock(&wanted("pack"), &both())).unwrap();
        assert_eq!(
            notes,
            [Note {
                id: Some("pedagog.pack".into()),
                label: Some("extension pack".into()),
                text: "pedagog.gone is left out.\n\
                       Open VSX doesn't have it; it may be licensed only for Microsoft's VS Code.\n\
                       Search open-vsx.org for an alternative."
                    .into(),
            }]
        );
        assert_eq!(locked.len(), 1);
        assert_eq!(locked[0].depends, Vec::<String>::new());
        let file = &locked[0].files[&Target::Any];
        assert_eq!(file.download.sha256, "a".repeat(64));
        assert_eq!(file.download.size, 3);
        assert_eq!(file.provenance, None);
    }

    #[test]
    fn a_missing_dependency_is_an_error() {
        let synthetic = Synthetic::new(
            "dependency",
            serde_json::json!({
                "open-vsx.org /api/pedagog/needs/universal/1.0.0": universal("needs", &["pedagog.gone"], &[]),
            }),
        );
        assert_eq!(
            block_on(synthetic.open_vsx().lock(&wanted("needs"), &both())),
            Err(Error::NotFound {
                what: "pedagog.gone on Open VSX (needed by pedagog.needs)".into()
            })
        );
    }

    #[test]
    fn open_vsx_failing_is_unavailable() {
        let synthetic = Synthetic::new(
            "down",
            serde_json::json!({
                "open-vsx.org /api/pedagog/down": { "status": 503 },
            }),
        );
        assert!(matches!(
            block_on(synthetic.open_vsx().signals(&["pedagog.down".into()])),
            Err(Error::Unavailable { .. })
        ));
        assert!(matches!(
            block_on(
                OpenVsx::new("http://127.0.0.1:9")
                    .unwrap()
                    .signals(&["a.b".into()])
            ),
            Err(Error::Unavailable { .. })
        ));
    }
}
