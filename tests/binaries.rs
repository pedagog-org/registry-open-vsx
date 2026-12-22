//! Both binaries as Pedagog runs them: `open-vsx` per call and with `listen`,
//! asking `open-vsx-replay` for the recorded responses.

// The helpers below panic like the tests do.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

use pedagog_registry::v1::{Client, Context, Missing, ProcessRunner, Target, Wanted};

/// A child process, killed when dropped.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Starts `command` and waits for the log line naming the address it listens
/// on, after `marker`.
fn listening(mut command: Command, marker: &str) -> (Running, String) {
    let mut child = command.stderr(Stdio::piped()).spawn().unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let running = Running(child);
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(stderr.read_line(&mut line).unwrap(), 0, "exited early");
        if let Some((_, address)) = line.trim().split_once(marker) {
            let address = address.to_owned();
            // Keep draining its log so it never blocks on a full pipe.
            std::thread::spawn(move || for _ in stderr.lines() {});
            return (running, format!("http://{address}"));
        }
    }
}

fn replay() -> (Running, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_open-vsx-replay"));
    command.env("OPEN_VSX_REPLAY_LISTEN", "127.0.0.1:0").env(
        "OPEN_VSX_FIXTURES",
        concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures"),
    );
    let (running, url) = listening(command, " on ");
    (running, url)
}

fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

fn lock_request() -> (Vec<Wanted>, Context) {
    (
        vec![Wanted {
            id: "ms-python.debugpy".into(),
            version: "2026.6.0".into(),
        }],
        Context {
            targets: vec![Target::LinuxArm64, Target::LinuxX64],
            requires: [("vscode".into(), "1.127.0".into())].into(),
            missing: [(
                "ms-python.vscode-pylance".into(),
                Missing {
                    why: "Microsoft licenses Pylance only for its own VS Code.".into(),
                    remedy: Some("For the same features, add detachhead.basedpyright.".into()),
                },
            )]
            .into(),
        },
    )
}

#[test]
fn one_call_per_process() {
    let (_replay, url) = replay();
    let client = Client::new(
        ProcessRunner::new(env!("CARGO_BIN_EXE_open-vsx")).env("OPEN_VSX_URL", url.clone()),
    );
    let (wanted, context) = lock_request();
    let lock = block_on(client.lock(&wanted, &context)).unwrap();
    let locked = &lock.locked;
    let ids: Vec<&str> = locked.iter().map(|l| l.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "ms-python.debugpy",
            "ms-python.python",
            "ms-python.vscode-python-envs"
        ]
    );
    assert!(
        locked[0].files[&Target::LinuxArm64]
            .download
            .url
            .starts_with(&format!(
                "{url}/api/ms-python/debugpy/linux-arm64/2026.6.0/file/"
            ))
    );
    assert_eq!(
        lock.notes[0].id.as_deref(),
        Some("ms-python.python"),
        "Pylance is left out of its pack"
    );
    assert!(
        lock.notes[0].text.ends_with("add detachhead.basedpyright."),
        "with the recipes' remedy: {}",
        lock.notes[0].text
    );
    let versions = block_on(client.versions("ms-python.debugpy")).unwrap();
    assert_eq!(versions[0].version, "2026.6.0");
}

#[test]
fn listening_over_http() {
    let (_replay, upstream) = replay();
    let mut command = Command::new(env!("CARGO_BIN_EXE_open-vsx"));
    command
        .arg("listen")
        .env("OPEN_VSX_URL", &upstream)
        .env("PEDAGOG_LISTEN", "127.0.0.1:0");
    let (_interface, url) = listening(command, "listening on ");
    block_on(async {
        let http = reqwest::Client::new();
        let ready = http.get(format!("{url}/ready")).send().await.unwrap();
        assert!(ready.status().is_success());

        let (wanted, context) = lock_request();
        let request = serde_json::json!({
            "contract": 1, "operation": "lock", "wanted": wanted, "context": context,
        });
        let answer: serde_json::Value = http
            .post(format!("{url}/v1/lock"))
            .body(request.to_string())
            .send()
            .await
            .unwrap()
            .json_or_text()
            .await;
        assert_eq!(answer["contract"], 1, "{answer}");
        assert_eq!(
            answer["ok"]["locked"][0]["id"], "ms-python.debugpy",
            "{answer}"
        );
        assert_eq!(
            answer["ok"]["notes"][0]["id"], "ms-python.python",
            "the note on Pylance comes through: {answer}"
        );
        assert_eq!(
            answer["ok"]["notes"][0]["label"], "extension pack",
            "{answer}"
        );
        assert_eq!(
            answer["ok"]["locked"][0]["files"]["linux-x64"]["sha256"],
            "c7744af4bf72978f5792624a71c80e2b622a1118574fada3a903d70ac03d5bca"
        );

        let request = serde_json::json!({ "contract": 1, "operation": "signals", "ids": [] });
        let answer: serde_json::Value = http
            .post(format!("{url}/v1/signals"))
            .body(request.to_string())
            .send()
            .await
            .unwrap()
            .json_or_text()
            .await;
        assert_eq!(
            answer,
            serde_json::json!({ "contract": 1, "ok": { "signals": [] } })
        );
    });
}

trait JsonOrText {
    async fn json_or_text(self) -> serde_json::Value;
}

impl JsonOrText for reqwest::Response {
    async fn json_or_text(self) -> serde_json::Value {
        let text = self.text().await.unwrap();
        serde_json::from_str(&text).unwrap_or_else(|_| panic!("not JSON: {text}"))
    }
}
