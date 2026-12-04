//! Filesystem labels: reading them from a device and resolving `LABEL=` specs.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use hatos_fsprobe::{Ext4Super, ReadAt, fat_label, swap_label};

/// Read the label of an ext4, FAT32 or swap volume; `None` when the device
/// holds none of them or the label is empty.
///
/// # Errors
/// An I/O error other than a device too short to hold a header.
pub fn read_label(dev: &mut impl ReadAt) -> io::Result<Option<String>> {
    let mut head = [0_u8; 4096];
    match dev.read_exact_at_offset(&mut head, 0) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let mut sb = [0_u8; 1024];
    sb.copy_from_slice(&head[1024..2048]);
    let mut sector = [0_u8; 512];
    sector.copy_from_slice(&head[..512]);
    let label = Ext4Super::parse(&sb)
        .map(|s| s.label)
        .or_else(|_| fat_label(&sector))
        .or_else(|_| swap_label(&head))
        .ok();
    Ok(label.filter(|l| !l.is_empty()))
}

/// Resolve a block spec to a device node. `/dev/...` is returned as is;
/// `LABEL=x` scans the partitions under `sys_block` and opens `dev/<name>`.
///
/// # Errors
/// `NotFound` when no partition has the label, `InvalidData` naming both
/// devices when two do, `InvalidInput` for any other spec form.
pub fn resolve_spec(spec: &str, sys_block: &Path, dev: &Path) -> io::Result<PathBuf> {
    if spec.starts_with("/dev/") {
        return Ok(PathBuf::from(spec));
    }
    let Some(wanted) = spec.strip_prefix("LABEL=") else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsupported device spec {spec:?}; use LABEL= or /dev/"),
        ));
    };
    let mut names: Vec<String> = fs::read_dir(sys_block)
        .map_err(|e| {
            io::Error::new(
                e.kind(),
                format!(
                    "no partition labelled {wanted}: {}: {e}",
                    sys_block.display()
                ),
            )
        })?
        .filter_map(Result::ok)
        .filter(|e| e.path().join("partition").exists())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    let mut found: Vec<PathBuf> = Vec::new();
    for name in names {
        let node = dev.join(&name);
        let mut file = match fs::File::open(&node) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(io::Error::new(e.kind(), format!("{}: {e}", node.display()))),
        };
        if read_label(&mut file)?.as_deref() == Some(wanted) {
            found.push(node);
        }
    }
    match found.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("no partition labelled {wanted}"),
        )),
        [a, b, ..] => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "label {wanted} is on both {} and {}",
                a.display(),
                b.display()
            ),
        )),
    }
}
