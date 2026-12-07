//! Device SSH credentials and local development key generation.
use hatos_russh::keys::{Algorithm, PrivateKey, PublicKey, ssh_key::LineEnding};
use std::{
    fs, io,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};

pub fn credential_directory<'a>(local: &'a Path, image: &'a Path) -> io::Result<&'a Path> {
    match fs::symlink_metadata(local) {
        Ok(metadata) if metadata.is_dir() => Ok(local),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} must be an SSH credentials directory", local.display()),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(image),
        Err(error) => Err(error),
    }
}

pub fn generate(directory: &Path) -> Result<(), Box<dyn std::error::Error>> {
    // Reviewed (Aikido path traversal): `directory` is the operator-chosen key
    // directory from the command line; every file name below is a constant.
    fs::create_dir_all(directory)?;
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
    for name in ["host_key", "id_ed25519"] {
        let path = directory.join(name);
        if !path.exists() {
            let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)?;
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            file.write_all(key.to_openssh(LineEnding::LF)?.as_bytes())?;
        }
        let key = hatos_russh::keys::load_secret_key(&path, None)?;
        fs::write(
            directory.join(format!("{name}.pub")),
            format!("{}\n", key.public_key().to_openssh()?),
        )?;
    }
    let host = fs::read_to_string(directory.join("host_key.pub"))?;
    fs::write(
        directory.join("known_hosts"),
        format!("hatos {}\n", host.trim()),
    )?;
    Ok(())
}
pub fn authorized(path: &Path) -> io::Result<Vec<PublicKey>> {
    fs::read_to_string(path)?
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| PublicKey::from_openssh(line).map_err(io::Error::other))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    mod positive {
        use super::*;
        #[test]
        fn generate_creates_keys_pubkeys_and_known_hosts() {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join("keys");
            generate(&dir).unwrap();
            assert_eq!(
                fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(
                fs::metadata(dir.join("host_key"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(dir.join("id_ed25519"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
            let host = fs::read_to_string(dir.join("host_key.pub")).unwrap();
            let client = fs::read_to_string(dir.join("id_ed25519.pub")).unwrap();
            assert!(PublicKey::from_openssh(host.trim()).is_ok());
            assert!(PublicKey::from_openssh(client.trim()).is_ok());
            let known = fs::read_to_string(dir.join("known_hosts")).unwrap();
            assert!(known.starts_with("hatos ssh-ed25519 "));
            assert_eq!(known, format!("hatos {host}"));
        }
        #[test]
        fn generate_is_idempotent_and_never_rotates_existing_keys() {
            let temp = tempfile::tempdir().unwrap();
            generate(temp.path()).unwrap();
            let host = fs::read(temp.path().join("host_key")).unwrap();
            let client = fs::read(temp.path().join("id_ed25519")).unwrap();
            generate(temp.path()).unwrap();
            assert_eq!(fs::read(temp.path().join("host_key")).unwrap(), host);
            assert_eq!(fs::read(temp.path().join("id_ed25519")).unwrap(), client);
        }
        #[test]
        fn authorized_parses_keys_and_skips_comments_and_blanks() {
            let temp = tempfile::tempdir().unwrap();
            generate(temp.path()).unwrap();
            let public = fs::read_to_string(temp.path().join("id_ed25519.pub")).unwrap();
            let path = temp.path().join("authorized");
            fs::write(&path, format!("# comment\n\n {public}\n # another\n")).unwrap();
            let keys = authorized(&path).unwrap();
            assert_eq!(keys.len(), 1);
            assert_eq!(keys[0], PublicKey::from_openssh(public.trim()).unwrap());
            let startup_keys = crate::server::load_authorized_keys(&path).unwrap();
            assert_eq!(startup_keys.len(), 1);
            assert_eq!(
                startup_keys[0],
                PublicKey::from_openssh(public.trim()).unwrap()
            );
        }
    }
    mod negative {
        use super::*;
        #[test]
        fn a_present_credentials_path_must_be_a_directory() {
            let temp = tempfile::tempdir().unwrap();
            let local = temp.path().join("local");
            let image = temp.path().join("image");
            fs::write(&local, "").unwrap();
            assert_eq!(
                credential_directory(&local, &image).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            fs::remove_file(&local).unwrap();
            std::os::unix::fs::symlink(&image, &local).unwrap();
            assert_eq!(
                credential_directory(&local, &image).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }

        #[test]
        fn lookup_errors_do_not_select_image_credentials() {
            let temp = tempfile::tempdir().unwrap();
            let file = temp.path().join("file");
            fs::write(&file, "").unwrap();
            assert_eq!(
                credential_directory(&file.join("local"), temp.path())
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::NotADirectory
            );
        }

        #[test]
        fn authorized_rejects_the_whole_file_on_one_bad_line() {
            let temp = tempfile::tempdir().unwrap();
            generate(temp.path()).unwrap();
            let public = fs::read_to_string(temp.path().join("id_ed25519.pub")).unwrap();
            let path = temp.path().join("authorized");
            fs::write(&path, format!("{public}invalid\n")).unwrap();
            assert_eq!(authorized(&path).unwrap_err().to_string(), "length invalid");
            assert_eq!(
                authorized(&temp.path().join("missing")).unwrap_err().kind(),
                io::ErrorKind::NotFound
            );
        }
        #[test]
        fn generate_fails_when_the_target_is_a_file_or_a_key_is_corrupt() {
            let temp = tempfile::tempdir().unwrap();
            let file = temp.path().join("file");
            fs::write(&file, "file").unwrap();
            assert_eq!(
                generate(&file)
                    .unwrap_err()
                    .downcast_ref::<io::Error>()
                    .unwrap()
                    .kind(),
                io::ErrorKind::AlreadyExists
            );
            let dir = temp.path().join("corrupt");
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("host_key"), "invalid").unwrap();
            let error = generate(&dir).unwrap_err();
            assert!(matches!(
                error.downcast_ref::<hatos_russh::keys::Error>(),
                Some(hatos_russh::keys::Error::CouldNotReadKey)
            ));
            assert_eq!(error.to_string(), "Could not read key");
        }
    }
    mod robustness {
        use super::*;
        #[test]
        fn a_local_directory_replaces_the_whole_image_credential_set() {
            let temp = tempfile::tempdir().unwrap();
            let local = temp.path().join("local");
            let image = temp.path().join("image");
            assert_eq!(credential_directory(&local, &image).unwrap(), image);
            fs::create_dir(&local).unwrap();
            let selected = credential_directory(&local, &image).unwrap();
            assert_eq!(selected, local);
            let error =
                crate::server::load_authorized_keys(&selected.join("authorized_keys")).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::NotFound);
        }

        #[test]
        fn empty_authorized_file_parses_to_no_keys() {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("authorized");
            fs::write(&path, "").unwrap();
            assert_eq!(authorized(&path).unwrap(), []);
            let error = crate::server::load_authorized_keys(&path).unwrap_err();
            assert_eq!(error.to_string(), "no authorized SSH keys");
        }
    }
}
