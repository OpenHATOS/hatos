//! Local development key material; no private key is checked into the source tree.
use hatos_russh::keys::{Algorithm, PrivateKey, PublicKey, ssh_key::LineEnding};
use std::{
    fs, io,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};
pub fn generate(directory: &Path) -> Result<(), Box<dyn std::error::Error>> {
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
