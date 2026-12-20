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
    Context, Error, File, Locked, Registry, Signal, Verified, Version, Wanted,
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

    async fn lock(&self, wanted: &[Wanted], context: &Context) -> Result<Vec<Locked>, Error> {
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

