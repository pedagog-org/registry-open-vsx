use pedagog_registry::v1::{Error, Signal, SignalKind};

use crate::api::{Extension, Id};
use crate::fetch;
use crate::upstream::{Upstream, all};

/// Which of `ids` Open VSX marks deprecated, with the replacement it names.
/// An id Open VSX doesn't have says nothing.
pub async fn signals(upstream: &Upstream, ids: &[String]) -> Result<Vec<Signal>, Error> {
    let parsed = ids
        .iter()
        .map(|id| Id::parse(id))
        .collect::<Result<Vec<_>, _>>()?;
    let latest = all(parsed.into_iter().map(|id| {
        let upstream = upstream.clone();
        async move { fetch::latest(&upstream, &id).await }
    }))
    .await?;
    let mut signals = Vec::new();
    for (id, latest) in ids.iter().zip(latest) {
        match latest {
            None => eprintln!("open-vsx: {id} isn't on Open VSX"),
            Some(extension) => signals.extend(signal(id, &extension)),
        }
    }
    Ok(signals)
}

fn signal(id: &str, extension: &Extension) -> Option<Signal> {
    if !extension.deprecated {
        return None;
    }
    let replacement = extension.replacement.as_ref();
    let mut note = "Open VSX marks it deprecated".to_owned();
    if let Some(name) = replacement.and_then(|r| r.display_name.as_deref()) {
        note.push_str(&format!(" and suggests {name}"));
    }
    if !extension.downloadable {
        note.push_str("; it no longer offers it for download");
    }
    Some(Signal {
        id: id.to_owned(),
        kind: SignalKind::Deprecated,
        version: None,
        replacement: replacement.and_then(|r| r.id()),
        note: Some(note),
    })
}
