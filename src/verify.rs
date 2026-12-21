//! Open VSX signs the whole VSIX with Ed25519; the `.sigzip` holds the raw
//! signature as `.signature.sig`.

use std::io::Read;
use std::path::{Path, PathBuf};

use base64::Engine;
use pedagog_registry::v1::{Error, File, Verified};
use ring::signature::{ED25519, UnparsedPublicKey};
use sha2::{Digest, Sha256};

use crate::lock::{SIGNED, hex};

/// The DER that comes before an Ed25519 key's 32 bytes in a PEM public key.
const ED25519_SPKI: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

pub async fn verify(file: &File, path: &Path, signature: Option<&Path>) -> Result<Verified, Error> {
    let file = file.clone();
    let path = path.to_owned();
    let signature = signature.map(Path::to_owned);
    tokio::task::spawn_blocking(move || checked(&file, &path, signature.as_deref()))
        .await
        .unwrap_or_else(|e| {
            if e.is_panic() {
                std::panic::resume_unwind(e.into_panic())
            }
            Err(Error::Invalid {
                why: format!("verifying was cancelled: {e}"),
            })
        })
}

fn checked(file: &File, path: &Path, signature: Option<&Path>) -> Result<Verified, Error> {
    let vsix = read(path)?;
    if let Some(why) = differs(&file.name, &vsix, &file.download.sha256, file.download.size) {
        return Ok(Verified::Mismatch { why });
    }
    let Some(provenance) = &file.provenance else {
        return Ok(Verified::Matches { key: None });
    };
    if provenance.kind != SIGNED {
        return Err(Error::Invalid {
            why: format!(
                "{}'s provenance is `{}`, not `{SIGNED}`",
                file.name, provenance.kind
            ),
        });
    }
    let Some(pem) = &provenance.key else {
        return Err(Error::Invalid {
            why: format!("{}'s provenance has no key", file.name),
        });
    };
    let key = public_key(pem)?;
    let Some(signature) = signature else {
        return Err(Error::Invalid {
            why: format!("{}'s signature wasn't given", file.name),
        });
    };
    let sigzip = read(signature)?;
    if let Some(expected) = &provenance.signature
        && let Some(why) = differs(
            &format!("{}'s signature", file.name),
            &sigzip,
            &expected.sha256,
            expected.size,
        )
    {
        return Ok(Verified::Mismatch { why });
    }
    let raw = match signature_in(&sigzip) {
        Ok(raw) => raw,
        Err(why) => {
            return Ok(Verified::Mismatch {
                why: format!("{}'s signature doesn't read: {why}", file.name),
            });
        }
    };
    match UnparsedPublicKey::new(&ED25519, key).verify(&vsix, &raw) {
        Ok(()) => Ok(Verified::Matches {
            key: Some(pem.clone()),
        }),
        Err(_) => Ok(Verified::Mismatch {
            why: format!("{} isn't signed by its key", file.name),
        }),
    }
}

fn read(path: &Path) -> Result<Vec<u8>, Error> {
    std::fs::read(path).map_err(|e| Error::Invalid {
        why: format!("couldn't read {}: {e}", PathBuf::from(path).display()),
    })
}

/// Why the bytes aren't the ones expected, if they aren't.
fn differs(what: &str, bytes: &[u8], sha256: &str, size: u64) -> Option<String> {
    if bytes.len() as u64 != size {
        return Some(format!("{what} is {} bytes, not {size}", bytes.len()));
    }
    let actual = hex(&Sha256::digest(bytes));
    (!actual.eq_ignore_ascii_case(sha256))
        .then(|| format!("{what}'s sha256 is {actual}, not {sha256}"))
}

/// The 32 bytes of an Ed25519 public key in PEM.
fn public_key(pem: &str) -> Result<[u8; 32], Error> {
    let invalid = || Error::Invalid {
        why: "the key isn't an Ed25519 public key in PEM".into(),
    };
    let body: String = pem
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("-----"))
        .collect();
    let der = base64::engine::general_purpose::STANDARD
        .decode(body)
        .map_err(|_| invalid())?;
    match der.strip_prefix(&ED25519_SPKI[..]) {
        Some(key) => key.try_into().map_err(|_| invalid()),
        None => Err(invalid()),
    }
}

fn signature_in(sigzip: &[u8]) -> Result<Vec<u8>, String> {
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(sigzip)).map_err(|e| e.to_string())?;
    let mut entry = archive
        .by_name(".signature.sig")
        .map_err(|e| format!(".signature.sig: {e}"))?;
    let mut raw = Vec::new();
    entry
        .by_ref()
        .take(1024)
        .read_to_end(&mut raw)
        .map_err(|e| e.to_string())?;
    if raw.len() != 64 {
        return Err(format!(
            ".signature.sig is {} bytes, not an Ed25519 signature",
            raw.len()
        ));
    }
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use pedagog_registry::v1::{Download, Provenance};
    use ring::rand::SystemRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    use super::*;

    struct Signed {
        dir: PathBuf,
        file: File,
        pem: String,
    }

    fn pem_of(public: &[u8]) -> String {
        let der = [&ED25519_SPKI[..], public].concat();
        format!(
            "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----",
            base64::engine::general_purpose::STANDARD.encode(der)
        )
    }

    fn sigzip(signature: &[u8]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zip.start_file(".signature.sig", options).unwrap();
        zip.write_all(signature).unwrap();
        zip.start_file(".signature.manifest", options).unwrap();
        zip.write_all(b"{}").unwrap();
        zip.finish().unwrap().into_inner()
    }

    /// A VSIX and its sigzip in a fresh folder, signed by a fresh key.
    fn signed(name: &str) -> Signed {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let vsix = format!("pretend {name} archive").into_bytes();
        let sigzip = sigzip(pair.sign(&vsix).as_ref());
        let dir =
            std::env::temp_dir().join(format!("open-vsx-verify-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.vsix"), &vsix).unwrap();
        std::fs::write(dir.join("a.sigzip"), &sigzip).unwrap();
        let pem = pem_of(pair.public_key().as_ref());
        let file = File {
            name: "a.vsix".into(),
            download: Download {
                url: "http://example.invalid/a.vsix".into(),
                sha256: hex(&Sha256::digest(&vsix)),
                size: vsix.len() as u64,
            },
            provenance: Some(Provenance {
                kind: SIGNED.into(),
                key: Some(pem.clone()),
                signature: Some(Download {
                    url: "http://example.invalid/a.sigzip".into(),
                    sha256: hex(&Sha256::digest(&sigzip)),
                    size: sigzip.len() as u64,
                }),
                data: Default::default(),
            }),
        };
        Signed { dir, file, pem }
    }

    impl Signed {
        fn verify(&self) -> Result<Verified, Error> {
            checked(
                &self.file,
                &self.dir.join("a.vsix"),
                Some(&self.dir.join("a.sigzip")),
            )
        }
    }

    impl Drop for Signed {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn mismatch(verified: Result<Verified, Error>) -> String {
        match verified {
            Ok(Verified::Mismatch { why }) => why,
            other => panic!("expected a mismatch, got {other:?}"),
        }
    }

    #[test]
    fn a_signed_vsix_matches_with_its_key() {
        let signed = signed("matches");
        assert_eq!(
            signed.verify(),
            Ok(Verified::Matches {
                key: Some(signed.pem.clone())
            })
        );
    }

    #[test]
    fn another_key_is_a_mismatch() {
        let mut signed = signed("other-key");
        let other = signed_key();
        if let Some(provenance) = &mut signed.file.provenance {
            provenance.key = Some(other);
        }
        assert_eq!(mismatch(signed.verify()), "a.vsix isn't signed by its key");
    }

    fn signed_key() -> String {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        pem_of(pair.public_key().as_ref())
    }

    #[test]
    fn a_changed_vsix_is_a_mismatch() {
        let signed = signed("changed");
        let path = signed.dir.join("a.vsix");
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[0] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        assert!(
            mismatch(signed.verify()).starts_with("a.vsix's sha256 is "),
            "checked against the lock first"
        );

        let mut signed = signed;
        signed.file.download.sha256 = hex(&Sha256::digest(&bytes));
        assert_eq!(mismatch(signed.verify()), "a.vsix isn't signed by its key");
    }

    #[test]
    fn a_wrong_size_is_a_mismatch() {
        let mut signed = signed("size");
        signed.file.download.size += 1;
        assert!(mismatch(signed.verify()).contains("bytes, not"));
    }

    #[test]
    fn a_changed_sigzip_is_a_mismatch() {
        let signed = signed("sigzip");
        std::fs::write(signed.dir.join("a.sigzip"), sigzip(&[0; 64])).unwrap();
        assert!(mismatch(signed.verify()).starts_with("a.vsix's signature is "));
    }

    #[test]
    fn an_unreadable_sigzip_is_a_mismatch() {
        let mut signed = signed("unreadable");
        std::fs::write(signed.dir.join("a.sigzip"), b"not a zip").unwrap();
        if let Some(provenance) = &mut signed.file.provenance {
            provenance.signature = None;
        }
        assert!(mismatch(signed.verify()).starts_with("a.vsix's signature doesn't read"));
    }

    #[test]
    fn an_unsigned_vsix_is_checked_by_its_checksum() {
        let mut signed = signed("unsigned");
        signed.file.provenance = None;
        assert_eq!(signed.verify(), Ok(Verified::Matches { key: None }));
    }

    #[test]
    fn missing_pieces_are_invalid() {
        let mut signed = signed("missing");
        assert!(matches!(
            checked(&signed.file, &signed.dir.join("a.vsix"), None),
            Err(Error::Invalid { .. })
        ));
        assert!(matches!(
            checked(&signed.file, &signed.dir.join("gone.vsix"), None),
            Err(Error::Invalid { .. })
        ));
        if let Some(provenance) = &mut signed.file.provenance {
            provenance.key =
                Some("-----BEGIN PUBLIC KEY-----\nAAAA\n-----END PUBLIC KEY-----".into());
        }
        assert!(matches!(signed.verify(), Err(Error::Invalid { .. })));
        if let Some(provenance) = &mut signed.file.provenance {
            provenance.kind = "pypi-attestation".into();
        }
        assert!(matches!(signed.verify(), Err(Error::Invalid { .. })));
    }

    #[test]
    fn open_vsxs_key_reads() {
        let pem = "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEAje+vAaSS1zHV5WHCJSa5UXvxRo6+yerEU3IEmtuEuF4=\n-----END PUBLIC KEY-----";
        assert_eq!(public_key(pem).unwrap()[..4], [0x8d, 0xef, 0xaf, 0x01]);
    }
}
