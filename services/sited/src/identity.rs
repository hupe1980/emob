//! The controller's EEBUS identity: a P-256 key and a self-signed certificate,
//! as SHIP §9.3 asks, made once by `sited identity`.
//!
//! The control box trusts the SKI, which follows the key. A new key is a new
//! device to it, so an existing file is never written over.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use eebus::cert::{self, CertParams, Identity};
use emob_service::estate::ControlledSite;

/// Where the site's certificate and key are: relative to the estate file.
#[must_use]
pub fn files(site: &ControlledSite, dir: &Path) -> (PathBuf, PathBuf) {
    let eebus = &site.spec.eebus;
    (dir.join(&eebus.certificate), dir.join(&eebus.key))
}

/// The SHIP id this controller goes by.
#[must_use]
pub fn ship_id(site: &ControlledSite) -> String {
    format!("emob-sited-{}", site.spec.id)
}

/// Read the site's identity.
///
/// # Errors
///
/// A file that is missing (naming `sited identity`), a key others may read, or
/// a pair that is not one.
pub fn read(site: &ControlledSite, dir: &Path) -> Result<Identity> {
    let (certificate, key) = files(site, dir);
    let text = |path: &Path| {
        std::fs::read_to_string(path).with_context(|| {
            format!(
                "reading {}: `sited identity` creates this site's certificate and key",
                path.display()
            )
        })
    };
    private(&key)?;
    Identity::from_pem(&text(&certificate)?, &text(&key)?).with_context(|| {
        format!(
            "{} and {} are not an EEBUS identity",
            certificate.display(),
            key.display()
        )
    })
}

/// Create the site's identity, or read the one that exists.
///
/// # Errors
///
/// As [`read`], when only one of the two files exists, and when they cannot be
/// written.
pub fn create(site: &ControlledSite, dir: &Path) -> Result<(Identity, bool)> {
    let (certificate, key) = files(site, dir);
    if certificate.exists() || key.exists() {
        return read(site, dir).map(|identity| (identity, false));
    }
    let identity = cert::self_signed(CertParams::new(ship_id(site)))
        .context("making a certificate for this site")?;
    for (path, text, mode) in [
        (&key, identity.key_pem(), 0o600),
        (&certificate, identity.certificate_pem(), 0o644),
    ] {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        write_new(path, &text, mode).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok((identity, true))
}

fn write_new(path: &Path, text: &str, mode: u32) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut file = options.open(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

/// Whoever reads the key can be this site towards the control box.
fn private(key: &Path) -> Result<()> {
    #[cfg(unix)]
    if let Ok(meta) = std::fs::metadata(key) {
        use std::os::unix::fs::PermissionsExt as _;
        anyhow::ensure!(
            meta.permissions().mode().trailing_zeros() >= 6,
            "{} can be read by others: chmod 600 it",
            key.display()
        );
    }
    #[cfg(not(unix))]
    let _ = key;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sr_505_the_key_is_private_made_once_and_never_replaced() {
        let estate: crate::daemon::Estate =
            emob_service::estate::from_str(include_str!("../../../deploy/estate.example.toml"))
                .unwrap();
        let site = estate.site(None).unwrap();
        let dir = tempfile::tempdir().unwrap();
        // As if the estate lay in `deploy/`: its paths go up from there.
        let deploy = dir.path().join("deploy");
        std::fs::create_dir(&deploy).unwrap();

        let missing = read(&site, &deploy).unwrap_err();
        assert!(format!("{missing:#}").contains("sited identity"));

        let (first, new) = create(&site, &deploy).unwrap();
        assert!(new);
        let (again, new) = create(&site, &deploy).unwrap();
        assert!(!new);
        assert_eq!(first.ski, again.ski);

        let (certificate, key) = files(&site, &deploy);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&key), 0o600);
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o640)).unwrap();
            let open = read(&site, &deploy).unwrap_err().to_string();
            assert!(open.contains("chmod 600"), "{open}");
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        }

        // Half a pair is an accident to look at, not a reason for a new key.
        let held = std::fs::read(&key).unwrap();
        std::fs::remove_file(&certificate).unwrap();
        create(&site, &deploy).unwrap_err();
        assert_eq!(std::fs::read(&key).unwrap(), held);
    }
}
