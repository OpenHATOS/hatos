use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};

use ed25519_dalek::{Signature, VerifyingKey};
use flate2::read::GzDecoder;
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    package::{DECODED_LIMIT, MANIFEST_LIMIT, PACKAGE_GZIP_LIMIT},
    ustar::{Archive, invalid},
};

const CATALOG_LIMIT: u64 = 1 << 20;
const TRUST_STATE_LIMIT: u64 = 16 << 20;
const SIGNATURE_PREFIX: &[u8] = b"HATOS-RACK-CATALOG\0";
const TARGET: &str = "x86_64-unknown-linux-musl";

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct BaseApi {
    pub min: u32,
    pub max: u32,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Release {
    pub id: String,
    pub version: String,
    pub revision: u32,
    pub target: String,
    pub base_api: BaseApi,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_schema: Option<std::num::NonZeroU32>,
    pub sha256: String,
    pub size: u64,
}

#[derive(Deserialize)]
struct ManifestIdentity {
    schema_version: u32,
    id: String,
    version: String,
    revision: u32,
    target: String,
    base_api: BaseApi,
    #[serde(default)]
    data_schema: Option<std::num::NonZeroU32>,
}

impl ManifestIdentity {
    fn verify(path: &Path, release: &Release) -> io::Result<()> {
        let mut package = Archive::bounded(GzDecoder::new(File::open(path)?), DECODED_LIMIT);
        let size = package.entry("manifest.json", MANIFEST_LIMIT)?;
        let mut raw = Vec::new();
        package.contents(&mut raw, size)?;
        let manifest: Self = serde_json::from_slice(&raw).map_err(io::Error::other)?;
        if manifest.schema_version != 1
            || manifest.id != release.id
            || manifest.version != release.version
            || manifest.revision != release.revision
            || manifest.target != release.target
            || manifest.base_api != release.base_api
            || manifest.data_schema != release.data_schema
        {
            return Err(invalid(
                "package manifest does not match the signed release",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    pub schema_version: u32,
    pub repository: String,
    pub revision: u64,
    pub expires_unix: u64,
    pub releases: Vec<Release>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Accepted {
    catalog: Catalog,
    digest: String,
    #[serde(default)]
    signer: String,
    bindings: BTreeMap<String, (String, u64)>,
}

impl Release {
    fn identity(&self) -> String {
        format!(
            "{}/{}/{}/{}",
            self.id, self.version, self.revision, self.target
        )
    }

    fn validate(&self) -> io::Result<()> {
        let version = Version::parse(&self.version).map_err(io::Error::other)?;
        if !is_id(&self.id)
            || !version.build.is_empty()
            || self.target != TARGET
            || self.base_api.min > self.base_api.max
            || !is_digest(&self.sha256)
            || !(1..=PACKAGE_GZIP_LIMIT).contains(&self.size)
        {
            return Err(invalid("invalid catalog release"));
        }
        Ok(())
    }
}

pub(crate) fn is_id(value: &str) -> bool {
    value.len() <= 64
        && value.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && value.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

pub(crate) fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn accepted_state(path: &Path) -> io::Result<Option<Accepted>> {
    match File::open(path) {
        Ok(file) => {
            let mut bytes = Vec::new();
            file.take(TRUST_STATE_LIMIT + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > TRUST_STATE_LIMIT {
                return Err(invalid("catalog trust state exceeds its size limit"));
            }
            serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(io::Error::other)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn accepted_catalog(
    store: &Path,
    repository: &str,
    key: &[u8; 32],
    now: Option<u64>,
) -> io::Result<(Catalog, String)> {
    if !is_id(repository) {
        return Err(invalid("invalid trusted repository ID"));
    }
    let path = store.join("catalogs").join(format!("{repository}.json"));
    let state = accepted_state(&path)?.ok_or_else(|| invalid("no accepted catalog"))?;
    if state.catalog.repository != repository || state.signer != hex::encode(key) {
        return Err(invalid("import a catalog with the currently trusted key"));
    }
    if now
        .filter(|now| *now != 0)
        .is_none_or(|now| now >= state.catalog.expires_unix)
    {
        return Err(invalid("catalog expired or credible UTC unavailable"));
    }
    Ok((state.catalog, state.digest))
}

pub(crate) fn catalog_references(store: &Path) -> io::Result<BTreeSet<String>> {
    let mut digests = BTreeSet::new();
    let Some(entries) = crate::store::rack_directory(&store.join("catalogs"))? else {
        return Ok(digests);
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(repository) = name
            .to_str()
            .and_then(|name| name.strip_suffix(".json"))
            .filter(|id| is_id(id))
        else {
            continue;
        };
        if !entry.file_type()?.is_file() {
            return Err(invalid("expected a regular catalog record"));
        }
        let state = accepted_state(&entry.path())?
            .ok_or_else(|| invalid("accepted catalog record is missing"))?;
        if state.catalog.repository != repository {
            return Err(invalid(
                "accepted catalog repository differs from record name",
            ));
        }
        for release in state.catalog.releases {
            if !is_digest(&release.sha256) {
                return Err(invalid("invalid accepted package digest"));
            }
            digests.insert(release.sha256);
        }
    }
    Ok(digests)
}

fn verify_catalog(
    archive: &mut Archive<impl Read>,
    repository: &str,
    public_key: &[u8; 32],
    now: Option<u64>,
) -> io::Result<(Catalog, String)> {
    let size = archive.entry("catalog.json", CATALOG_LIMIT)?;
    let mut raw = Vec::new();
    archive.contents(&mut raw, size)?;
    let size = archive.entry("catalog.sig", 64)?;
    if size != 64 {
        return Err(invalid("invalid catalog signature length"));
    }
    let mut signature = [0; 64];
    archive.contents(&mut signature.as_mut_slice(), size)?;
    let key = VerifyingKey::from_bytes(public_key).map_err(io::Error::other)?;
    let mut message = Vec::with_capacity(SIGNATURE_PREFIX.len() + raw.len());
    message.extend_from_slice(SIGNATURE_PREFIX);
    message.extend_from_slice(&raw);
    key.verify_strict(&message, &Signature::from_bytes(&signature))
        .map_err(|_| invalid("catalog signature did not verify"))?;

    let catalog: Catalog = serde_json::from_slice(&raw).map_err(io::Error::other)?;
    if catalog.schema_version != 1
        || catalog.repository != repository
        || catalog.revision == 0
        || !(1..=253_402_300_799).contains(&catalog.expires_unix)
        || catalog.releases.len() > 256
    {
        return Err(invalid(
            "invalid catalog identity, expiry, or release count",
        ));
    }
    let now = now
        .filter(|now| *now != 0)
        .ok_or_else(|| invalid("credible UTC is unavailable"))?;
    if now >= catalog.expires_unix {
        return Err(invalid("catalog is expired"));
    }
    Ok((catalog, digest(&raw)))
}

fn merged_bindings(
    catalog: &Catalog,
    digest: &str,
    prior: Option<Accepted>,
) -> io::Result<BTreeMap<String, (String, u64)>> {
    let mut bindings = if let Some(prior) = prior {
        if catalog.revision < prior.catalog.revision
            || (catalog.revision == prior.catalog.revision && digest != prior.digest)
        {
            return Err(invalid("catalog revision is stale or has changed bytes"));
        }
        prior.bindings
    } else {
        BTreeMap::new()
    };
    let mut identities = BTreeSet::new();
    for release in &catalog.releases {
        release.validate()?;
        let identity = release.identity();
        if !identities.insert(identity.clone()) {
            return Err(invalid("duplicate catalog release identity"));
        }
        let binding = (release.sha256.clone(), release.size);
        if bindings
            .insert(identity, binding.clone())
            .is_some_and(|old| old != binding)
        {
            return Err(invalid("a release identity maps to changed bytes"));
        }
    }
    Ok(bindings)
}

pub(crate) struct HashingWriter<W> {
    pub(crate) inner: W,
    pub(crate) hash: Sha256,
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let count = self.inner.write(bytes)?;
        self.hash.update(&bytes[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Verify and import a local bundle under a manager-owned `store`.
///
/// Supply a repository ID and key from independent trusted provisioning, and
/// supply UTC only if the caller has established that the time is credible.
/// This operation does not alter any app generation.
///
/// # Errors
///
/// Reports invalid or expired trust metadata, invalid archives, failed
/// persistence and other I/O errors.
pub fn import(
    store: &Path,
    repository: &str,
    public_key: &[u8; 32],
    now: Option<u64>,
    input: impl Read,
) -> io::Result<Catalog> {
    if !is_id(repository) {
        return Err(invalid("invalid trusted repository ID"));
    }
    let mut archive = Archive::new(input);
    let (catalog, digest) = verify_catalog(&mut archive, repository, public_key, now)?;
    let catalogs = store.join("catalogs");
    let packages = store.join("archives");
    fs::create_dir_all(&catalogs)?;
    fs::create_dir_all(&packages)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(store.join("writer.lock"))?;
    lock.lock()?;
    let state_path = catalogs.join(format!("{repository}.json"));
    let bindings = merged_bindings(&catalog, &digest, accepted_state(&state_path)?)?;
    let mut expected = BTreeMap::new();
    for release in &catalog.releases {
        if expected
            .insert(release.sha256.clone(), release.size)
            .is_some_and(|size| size != release.size)
        {
            return Err(invalid("inconsistent sizes for one package digest"));
        }
    }

    let staged = tempfile::tempdir_in(&packages)?;
    for (digest, &size) in &expected {
        let entry = format!("packages/{digest}.tar.gz");
        if archive.entry(&entry, size)? != size {
            return Err(invalid("package archive length does not match the catalog"));
        }
        let staged_path = staged.path().join(digest);
        let file = File::create(&staged_path)?;
        let mut output = HashingWriter {
            inner: file,
            hash: Sha256::new(),
        };
        archive.contents(&mut output, size)?;
        if hex::encode(output.hash.finalize()) != *digest {
            return Err(invalid("package archive digest does not match the catalog"));
        }
        output.inner.sync_all()?;
    }
    archive.finish()?;
    for release in &catalog.releases {
        ManifestIdentity::verify(&staged.path().join(&release.sha256), release)?;
    }

    let state = Accepted {
        catalog,
        digest,
        signer: hex::encode(public_key),
        bindings,
    };
    let metadata = serde_json::to_vec(&state).map_err(io::Error::other)?;
    if metadata.len() as u64 > TRUST_STATE_LIMIT {
        return Err(invalid("catalog trust state exceeds its size limit"));
    }
    let mut next = tempfile::NamedTempFile::new_in(&catalogs)?;
    next.write_all(&metadata)?;
    next.as_file().sync_all()?;
    for digest in expected.keys() {
        fs::rename(staged.path().join(digest), packages.join(digest))?;
    }
    File::open(&packages)?.sync_all()?;
    File::open(store)?.sync_all()?;
    next.persist(state_path).map_err(io::Error::other)?;
    File::open(catalogs)?.sync_all()?;
    Ok(state.catalog)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use ed25519_dalek::SigningKey;

    use crate::support::{bundle, bundle_with_base};

    use super::*;

    #[test]
    fn accepts_an_offline_bundle_and_persists_the_revision() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let key = SigningKey::from_bytes(&[7; 32]);
        let public = key.verifying_key().to_bytes();
        let second = bundle(&key, 2, "1.1.0", 1000);
        let catalog = import(
            temp.path(),
            "test",
            &public,
            Some(499),
            Cursor::new(&second),
        )?;
        assert_eq!(catalog.revision, 2);
        assert!(
            temp.path()
                .join("archives")
                .join(&catalog.releases[0].sha256)
                .is_file()
        );
        assert!(!temp.path().join("active").exists());

        let exact = import(
            temp.path(),
            "test",
            &public,
            Some(500),
            Cursor::new(&second),
        )?;
        assert_eq!(exact.revision, 2);
        for conflicting in [
            bundle(&key, 1, "1.0.0", 1000),
            bundle(&key, 2, "1.2.0", 1000),
        ] {
            let error = import(
                temp.path(),
                "test",
                &public,
                Some(500),
                Cursor::new(conflicting),
            )
            .unwrap_err();
            assert!(error.to_string().contains("catalog revision"));
        }
        Ok(())
    }

    #[test]
    fn refuses_unknown_time_expiry_and_wrong_key() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let key = SigningKey::from_bytes(&[7; 32]);
        let public = key.verifying_key().to_bytes();
        let other = SigningKey::from_bytes(&[8; 32]).verifying_key().to_bytes();
        let bytes = bundle(&key, 1, "1.0.0", 1000);
        for (key, now, reason) in [
            (&public, None, "credible UTC"),
            (&public, Some(1000), "expired"),
            (&other, Some(499), "signature did not verify"),
        ] {
            let error = import(temp.path(), "test", key, now, Cursor::new(&bytes)).unwrap_err();
            assert!(error.to_string().contains(reason), "{error}");
        }
        assert!(!temp.path().join("catalogs").exists());
        Ok(())
    }

    #[test]
    fn rejects_a_corrupt_archive_without_accepting_the_revision() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let key = SigningKey::from_bytes(&[7; 32]);
        let public = key.verifying_key().to_bytes();
        let original = bundle(&key, 4, "1.0.0", 1000);
        let mut corrupt = original.clone();
        corrupt[5 * 512 + 30] ^= 1;
        let error = import(
            temp.path(),
            "test",
            &public,
            Some(500),
            Cursor::new(corrupt),
        )
        .unwrap_err();
        assert!(error.to_string().contains("archive digest"), "{error}");
        assert!(!temp.path().join("catalogs/test.json").exists());
        let catalog = import(
            temp.path(),
            "test",
            &public,
            Some(500),
            Cursor::new(original),
        )?;
        assert_eq!(catalog.revision, 4);
        Ok(())
    }
    #[test]
    fn rejects_saved_plan_after_the_accepted_catalog_changes() -> io::Result<()> {
        use crate::{Change, Source, apply_checked, plan};
        let temp = tempfile::tempdir()?;
        let store = temp.path();
        let key = SigningKey::from_bytes(&[7; 32]);
        let source = Source {
            repository: "test",
            key: &key.verifying_key().to_bytes(),
            now: Some(500),
        };
        let accept = |revision, version| {
            import(
                store,
                source.repository,
                source.key,
                source.now,
                Cursor::new(bundle(&key, revision, version, 1000)),
            )
        };
        let install = Change::Install("sample");
        accept(1, "1.0.0")?;
        let expected = serde_json::to_value(plan(store, Some(&source), 1, install)?)?;
        accept(2, "1.1.0")?;
        let error = apply_checked(store, Some(&source), 1, install, Some(&expected)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(!store.join("active.json").exists());
        let current = serde_json::to_value(plan(store, Some(&source), 1, install)?)?;
        apply_checked(store, Some(&source), 1, install, Some(&current))?;
        assert_eq!(crate::installed(store, 1)?[0].release.version, "1.1.0");
        let error = apply_checked(store, Some(&source), 1, install, Some(&current)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        Ok(())
    }

    #[test]
    fn falls_back_without_rewriting_the_requested_generation() -> io::Result<()> {
        use crate::{Change, Source, apply, history, installed_with_status};
        let temp = tempfile::tempdir()?;
        let store = temp.path();
        let key = SigningKey::from_bytes(&[7; 32]);
        let source = Source {
            repository: "test",
            key: &key.verifying_key().to_bytes(),
            now: Some(500),
        };
        for (revision, version, max_base) in [(1, "1.0.0", 2), (2, "1.1.0", 1)] {
            import(
                store,
                source.repository,
                source.key,
                source.now,
                Cursor::new(bundle_with_base(&key, revision, version, 1000, max_base)),
            )?;
            apply(store, Some(&source), 1, Change::Install("sample"))?;
        }
        let pointer = store.join("active.json");
        let original = fs::read(&pointer)?;
        let (status, apps) = installed_with_status(store, 3)?;
        assert_eq!(apps.len(), 0);
        assert_eq!(status.effective, None);
        assert!(status.reason.unwrap().contains("incompatible"));
        let requested = status.requested.unwrap();
        let (compat, apps) = installed_with_status(store, 2)?;
        assert_eq!(compat.effective, compat.previous);
        assert_eq!(apps[0].release.version, "1.0.0");
        assert_eq!(fs::read(&pointer)?, original);
        fs::write(store.join("generations").join(&requested), b"{}")?;
        let (fallback, apps) = installed_with_status(store, 1)?;
        assert_eq!(apps[0].release.version, "1.0.0");
        assert_eq!(fallback.effective, fallback.previous);
        assert_eq!(fs::read(&pointer)?, original);
        let history = serde_json::to_value(history(store, 1)?)?;
        assert_eq!(
            history["selection"]["effective"],
            fallback.effective.as_deref().unwrap()
        );
        assert!(
            history["generations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["id"] == requested && row["error"].is_string())
        );
        apply(store, None, 1, Change::Rollback(None))?;
        let (repaired, apps) = installed_with_status(store, 1)?;
        assert_eq!(repaired.effective, fallback.effective);
        assert_eq!(repaired.previous, None);
        assert_eq!(apps[0].release.version, "1.0.0");
        fs::write(pointer, b"{")?;
        let (disabled, apps) = installed_with_status(store, 1)?;
        assert_eq!(apps.len(), 0);
        assert!(
            disabled
                .reason
                .unwrap()
                .contains("active record is invalid")
        );
        apply(
            store,
            None,
            1,
            Change::Rollback(repaired.effective.as_deref()),
        )?;
        assert_eq!(
            installed_with_status(store, 1)?.1[0].release.version,
            "1.0.0"
        );
        Ok(())
    }

    #[test]
    fn activates_upgrades_removes_and_restores_generations() -> io::Result<()> {
        use crate::{
            Change, Source, apply, gc, installed, plan, prepare_app_data, resolve_command, verify,
            wayland_apps,
        };
        let temp = tempfile::tempdir()?;
        let store = temp.path();
        let key = SigningKey::from_bytes(&[7; 32]);
        let public = key.verifying_key().to_bytes();
        let source = Source {
            repository: "test",
            key: &public,
            now: Some(500),
        };
        import(
            store,
            "test",
            &public,
            Some(500),
            Cursor::new(bundle(&key, 1, "1.0.0", 1000)),
        )?;
        plan(store, Some(&source), 1, Change::Install("sample"))?;
        assert!(!store.join("active.json").exists());
        apply(store, Some(&source), 1, Change::Install("sample"))?;
        let app = resolve_command(store, 1, "sample")?;
        let v1 = app.executable;
        assert_eq!(v1.file_name().unwrap(), "sample");
        let home = store.join("xdg-data");
        let data = prepare_app_data(&home, &app.id, app.data_schema)?;
        fs::write(data.join("saved"), b"existing data")?;
        let wayland_v1 = wayland_apps(store, 1)?.remove(0);
        assert_eq!(wayland_v1.executable, v1);
        import(
            store,
            "test",
            &public,
            Some(500),
            Cursor::new(bundle(&key, 2, "1.1.0", 1000)),
        )?;
        apply(store, Some(&source), 1, Change::Upgrade(None))?;
        assert_eq!(installed(store, 1)?[0].release.version, "1.1.0");
        assert!(v1.is_file(), "earlier payload must remain available");
        let abandoned = store.join("objects").join("f".repeat(64));
        let obsolete = store.join("archives").join("f".repeat(64));
        let staging = store.join("archives/.tmpAbc123");
        fs::create_dir(&abandoned)?;
        fs::write(&obsolete, [])?;
        fs::create_dir(&staging)?;
        let corrupt = store.join("generations").join("e".repeat(64));
        fs::write(&corrupt, b"{\"apps\":{}}\n")?;
        assert!(gc(store, false).is_err());
        assert!(abandoned.is_dir() && staging.is_dir());
        fs::remove_file(corrupt)?;
        let preview = gc(store, true)?;
        assert_eq!(preview.len(), 3);
        assert!(abandoned.is_dir() && staging.is_dir() && obsolete.is_file());
        assert_eq!(gc(store, false)?, preview);
        assert!(!abandoned.exists() && !staging.exists() && !obsolete.exists());
        assert_eq!(gc(store, false)?, Vec::<std::path::PathBuf>::new());
        assert!(v1.is_file());
        let wayland_v2 = wayland_apps(store, 1)?.remove(0);
        assert_ne!(wayland_v2.digest, wayland_v1.digest);
        apply(store, None, 1, Change::Rollback(None))?;
        assert_eq!(installed(store, 1)?[0].release.version, "1.0.0");
        assert_eq!(wayland_apps(store, 1)?, [wayland_v1]);
        apply(store, None, 1, Change::Remove("sample"))?;
        assert!(installed(store, 1)?.is_empty());
        assert!(resolve_command(store, 1, "sample").is_err());
        apply(store, None, 1, Change::Rollback(None))?;
        assert_eq!(resolve_command(store, 1, "sample")?.executable, v1);
        assert!(installed(store, 2)?.is_empty());
        assert_eq!(fs::read(data.join("saved"))?, b"existing data");
        let newer = std::num::NonZeroU32::new(2);
        assert_eq!(prepare_app_data(&home, "sample", newer)?, data);
        assert!(prepare_app_data(&home, "sample", None).is_err());
        assert_eq!(fs::read(data.join("saved"))?, b"existing data");
        assert_eq!(verify(store, 1, None)?, ["sample"]);
        assert!(verify(store, 1, Some("missing")).is_err());
        let mut altered = fs::read(&v1)?;
        altered[0] ^= 1;
        fs::write(&v1, altered)?;
        assert!(verify(store, 1, Some("sample")).is_err());
        Ok(())
    }

    #[test]
    fn release_size_limit_fits_a_firefox_sized_package() {
        let mut release = Release {
            id: "firefox".to_owned(),
            version: "153.8.0".to_owned(),
            revision: 0,
            target: TARGET.to_owned(),
            base_api: BaseApi { min: 1, max: 1 },
            data_schema: None,
            sha256: "a".repeat(64),
            size: 213_121_172,
        };
        assert!(release.validate().is_ok(), "203 MiB package is refused");
        release.size = 256 << 20;
        assert!(release.validate().is_ok(), "the 256 MiB limit is refused");
        release.size = (256 << 20) + 1;
        assert!(
            release.validate().is_err(),
            "a package above 256 MiB is accepted"
        );
    }
}
