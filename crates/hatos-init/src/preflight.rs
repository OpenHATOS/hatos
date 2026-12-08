//! Check the boot-critical files while the old root is still available.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{self, File},
    io,
    os::unix::fs::{FileExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

use hatos_service::Unit;

const X86_64_ELF_MACHINE: u16 = 62;
const AARCH64_ELF_MACHINE: u16 = 183;
const NATIVE_ELF_MACHINE: Option<u16> = if cfg!(target_arch = "aarch64") {
    Some(AARCH64_ELF_MACHINE)
} else if cfg!(target_arch = "x86_64") {
    Some(X86_64_ELF_MACHINE)
} else {
    None
};

fn invalid(detail: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, detail.into())
}

fn within(root: &Path, relative: &Path) -> io::Result<PathBuf> {
    let mut current = root.to_owned();
    let mut pending = VecDeque::new();
    let mut links = 0;
    let requested = relative.strip_prefix("/").unwrap_or(relative);
    pending.extend(
        requested
            .components()
            .map(|part| part.as_os_str().to_owned()),
    );
    while let Some(part) = pending.pop_front() {
        if part == "." {
            continue;
        }
        if part == ".." {
            if current == root {
                return Err(invalid(format!(
                    "{} escapes the new root",
                    relative.display()
                )));
            }
            current.pop();
            continue;
        }

        current.push(part);
        let metadata = current
            .symlink_metadata()
            .map_err(|err| io::Error::new(err.kind(), format!("{}: {err}", relative.display())))?;
        if metadata.is_symlink() {
            let link = current.read_link()?;
            if link.is_absolute() {
                return Err(invalid(format!(
                    "{} contains an absolute symlink",
                    relative.display()
                )));
            }
            links += 1;
            if links > 40 {
                return Err(invalid(format!(
                    "{} has too many symlinks",
                    relative.display()
                )));
            }
            current.pop();
            for component in link.components().rev() {
                if component != Component::CurDir {
                    pending.push_front(component.as_os_str().to_owned());
                }
            }
        } else if !pending.is_empty() && !metadata.is_dir() {
            return Err(invalid(format!(
                "{} traverses a non-directory",
                relative.display()
            )));
        }
    }
    Ok(current)
}

fn file_within(root: &Path, relative: &Path) -> io::Result<PathBuf> {
    let path = within(root, relative)?;
    if !path.metadata()?.is_file() {
        return Err(invalid(format!(
            "{} is not a regular file",
            relative.display()
        )));
    }
    Ok(path)
}

fn executable(root: &Path, path: &str, checked: &mut BTreeSet<PathBuf>) -> io::Result<()> {
    let resolved = file_within(root, Path::new(path))?;
    if !checked.insert(resolved.clone()) {
        return Ok(());
    }
    let file = File::open(resolved)?;
    let metadata = file.metadata()?;
    if metadata.permissions().mode() & 0o111 == 0 {
        return Err(invalid(format!("{path} is not executable")));
    }
    loadable(&file, metadata.len()).map_err(|err| invalid(format!("{path}: {err}")))
}

fn loadable(file: &File, len: u64) -> io::Result<()> {
    let mut header = [0; 64];
    file.read_exact_at(&mut header, 0)?;
    if header[..7] != *b"\x7fELF\x02\x01\x01"
        || !matches!(le16(&header, 16), 2 | 3)
        || Some(le16(&header, 18)) != NATIVE_ELF_MACHINE
        || le32(&header, 20) != 1
        || le16(&header, 52) != 64
        || le16(&header, 54) != 56
    {
        return Err(invalid(
            "expected a static little-endian ELF64 executable for the running architecture",
        ));
    }
    let entry = le64(&header, 24);
    let phoff = le64(&header, 32);
    let phnum = u64::from(le16(&header, 56));
    if phoff < 64 || phoff.checked_add(56 * phnum).is_none_or(|end| end > len) {
        return Err(invalid("program headers extend outside the file"));
    }

    let mut executable_entry = false;
    for index in 0..phnum {
        let mut ph = [0; 56];
        file.read_exact_at(&mut ph, phoff + 56 * index)?;
        match le32(&ph, 0) {
            3 => return Err(invalid("dynamic interpreter is unsupported")),
            1 => executable_entry |= validate_load(&ph, len, entry)?,
            _ => {}
        }
    }
    if !executable_entry {
        return Err(invalid("entry point is outside executable load segments"));
    }
    Ok(())
}

fn validate_load(ph: &[u8; 56], len: u64, entry: u64) -> io::Result<bool> {
    let offset = le64(ph, 8);
    let address = le64(ph, 16);
    let file_size = le64(ph, 32);
    let memory_size = le64(ph, 40);
    let align = le64(ph, 48);
    let end = address
        .checked_add(memory_size)
        .ok_or_else(|| invalid("load address overflow"))?;
    if file_size > memory_size
        || offset.checked_add(file_size).is_none_or(|end| end > len)
        || !align.is_power_of_two()
        || offset % align != address % align
    {
        return Err(invalid("malformed load segment"));
    }
    Ok(le32(ph, 4) & 1 != 0 && (address..end).contains(&entry))
}

fn le16(bytes: &[u8], start: usize) -> u16 {
    u16::from_le_bytes(bytes[start..start + 2].try_into().expect("field width"))
}
fn le32(bytes: &[u8], start: usize) -> u32 {
    u32::from_le_bytes(bytes[start..start + 4].try_into().expect("field width"))
}
fn le64(bytes: &[u8], start: usize) -> u64 {
    u64::from_le_bytes(bytes[start..start + 8].try_into().expect("field width"))
}

fn check_target(
    root: &Path,
    target: &str,
    units: &BTreeMap<String, Unit>,
    checked: &mut BTreeSet<PathBuf>,
) -> io::Result<()> {
    if !target.ends_with(".target") {
        return Err(invalid(format!("{target} is not a target")));
    }
    let mut pending = vec![target];
    let mut active = BTreeSet::new();
    while let Some(name) = pending.pop() {
        if !active.insert(name) {
            continue;
        }
        let unit = units
            .get(name)
            .ok_or_else(|| invalid(format!("missing unit {name}")))?;
        pending.extend(unit.requires.iter().map(String::as_str));
        if let Some(service) = &unit.service {
            executable(root, &service.exec[0], checked)?;
        }
    }
    for name in &active {
        if let Some(conflict) = units[*name]
            .conflicts
            .iter()
            .find(|other| active.contains(other.as_str()))
        {
            return Err(invalid(format!("{name} conflicts with {conflict}")));
        }
    }
    Ok(())
}

pub fn check(root: &Path, target: &str) -> io::Result<()> {
    let root = root.canonicalize()?;
    for dir in ["dev", "proc", "sys", "run", "tmp"] {
        let path = root.join(dir);
        if !path.symlink_metadata()?.is_dir() {
            return Err(invalid(format!("/{dir} must be a directory")));
        }
    }

    let units_dir = within(&root, Path::new("etc/hatos/units"))?;
    for entry in fs::read_dir(&units_dir)? {
        let entry = entry?;
        if matches!(
            entry.path().extension().and_then(|ext| ext.to_str()),
            Some("target" | "service")
        ) {
            let relative = entry
                .path()
                .strip_prefix(&root)
                .expect("directory already checked")
                .to_owned();
            file_within(&root, &relative)?;
        }
    }
    let units = hatos_service::load(&units_dir)?;
    let mut checked = BTreeSet::new();
    for path in ["/sbin/init", "/bin/hatos-console", "/bin/hatos-shell"] {
        executable(&root, path, &mut checked)?;
    }
    check_target(&root, super::root::CONSOLE, &units, &mut checked)?;
    check_target(&root, target, &units, &mut checked)?;
    let fstab = file_within(&root, Path::new("etc/fstab"))?;
    hatos_mount::parse(&fs::read_to_string(fstab)?).map_err(|error| invalid(error.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn elf() -> [u8; 128] {
        let mut bytes = [0; 128];
        bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
        bytes[16] = 2;
        bytes[18..20].copy_from_slice(&NATIVE_ELF_MACHINE.unwrap().to_le_bytes());
        bytes[20] = 1;
        bytes[24..32].copy_from_slice(&0x1040u64.to_le_bytes());
        bytes[32] = 64;
        bytes[52] = 64;
        bytes[54] = 56;
        bytes[56] = 1;
        bytes[64] = 1;
        bytes[68] = 1;
        bytes[80..88].copy_from_slice(&0x1000u64.to_le_bytes());
        bytes[96] = 128;
        bytes[104] = 128;
        bytes[112..120].copy_from_slice(&4096u64.to_le_bytes());
        bytes
    }

    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for child in [
            "dev",
            "proc",
            "sys",
            "run",
            "tmp",
            "bin",
            "sbin",
            "etc/hatos/units",
        ] {
            fs::create_dir_all(root.join(child)).unwrap();
        }
        for path in ["bin/hatos-console", "bin/hatos-shell"] {
            fs::write(root.join(path), elf()).unwrap();
            fs::set_permissions(root.join(path), fs::Permissions::from_mode(0o755)).unwrap();
        }
        symlink("../bin/hatos-shell", root.join("sbin/init")).unwrap();
        fs::write(
            root.join("etc/hatos/units/console.target"),
            "description = 'console'\nrequires = ['console.service']\n",
        )
        .unwrap();
        fs::write(
            root.join("etc/hatos/units/console.service"),
            "description = 'console'\n[service]\nexec = ['/bin/hatos-console']\n",
        )
        .unwrap();
        fs::write(root.join("etc/fstab"), "tmpfs /tmp tmpfs defaults 0 0\n").unwrap();
        dir
    }

    #[test]
    fn complete_root_passes_and_fstab_must_parse() {
        let dir = fixture();
        assert!(check(dir.path(), "console.target").is_ok());
        fs::write(dir.path().join("etc/fstab"), "corrupt").unwrap();
        assert!(check(dir.path(), "console.target").is_err());
    }

    #[test]
    fn escapes_and_missing_executables_are_refused() {
        let dir = fixture();
        let init = dir.path().join("sbin/init");
        fs::remove_file(&init).unwrap();
        assert!(check(dir.path(), "console.target").is_err());
        symlink("../../bin/hatos-shell", &init).unwrap();
        let error = check(dir.path(), "console.target").unwrap_err().to_string();
        assert!(error.contains("escapes the new root"));
        fs::remove_file(&init).unwrap();
        symlink("/bin/hatos-shell", init).unwrap();
        assert!(
            check(dir.path(), "console.target")
                .unwrap_err()
                .to_string()
                .contains("absolute symlink")
        );
    }

    #[test]
    fn malformed_elf_and_dynamic_interpreter_are_refused() {
        let dir = fixture();
        let path = dir.path().join("bin/hatos-console");
        let foreign_machine = if NATIVE_ELF_MACHINE == Some(X86_64_ELF_MACHINE) {
            AARCH64_ELF_MACHINE
        } else {
            X86_64_ELF_MACHINE
        };
        let mut bytes = elf();
        bytes[18..20].copy_from_slice(&foreign_machine.to_le_bytes());
        fs::write(&path, bytes).unwrap();
        assert!(check(dir.path(), "console.target").is_err());

        for (offset, value) in [(64, 3), (24, 0x80), (96, 129), (112, 3)] {
            let mut bytes = elf();
            bytes[offset] = value;
            fs::write(&path, bytes).unwrap();
            assert!(
                check(dir.path(), "console.target").is_err(),
                "accepted offset {offset}"
            );
        }
        fs::write(&path, &elf()[..64]).unwrap();
        assert!(check(dir.path(), "console.target").is_err());
    }

    #[test]
    fn every_required_service_has_a_loadable_executable() {
        let dir = fixture();
        let units = dir.path().join("etc/hatos/units");
        fs::write(
            units.join("example.target"),
            "description = 'example'\nrequires = ['example.service']\n",
        )
        .unwrap();
        fs::write(
            units.join("example.service"),
            "description = 'example'\n[service]\nexec = ['/bin/missing']\n",
        )
        .unwrap();
        assert!(check(dir.path(), "console.target").is_ok());
        assert!(check(dir.path(), "example.target").is_err());
        fs::write(units.join("example.service"), "not valid TOML").unwrap();
        assert!(check(dir.path(), "console.target").is_err());
    }
}
