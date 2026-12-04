use super::Frame;
use std::{io, path::Path};
pub fn write_ppm(path: &Path, frame: &Frame) -> io::Result<()> {
    use std::io::Write as _;
    if frame.pixels.len() != 1024 * 768 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected 1024x768 RGB565 frame",
        ));
    }
    let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
    file.write_all(b"P6\n1024 768\n255\n")?;
    for &p in &frame.pixels {
        let red = u8::try_from(((p >> 11) & 31) * 255 / 31).unwrap();
        let green = u8::try_from(((p >> 5) & 63) * 255 / 63).unwrap();
        let blue = u8::try_from((p & 31) * 255 / 31).unwrap();
        file.write_all(&[red, green, blue])?;
    }
    file.flush()
}
#[test]
fn ppm_encodes_rgb565_and_rejects_wrong_size() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("image.ppm");
    let mut frame = Frame {
        pixels: vec![0; 1024 * 768],
        damaged: true,
    };
    frame.pixels[0] = 0xf800;
    frame.pixels[1] = 0x07e0;
    frame.pixels[2] = 0x001f;
    write_ppm(&path, &frame).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let header = b"P6\n1024 768\n255\n";
    assert!(bytes.starts_with(header));
    assert_eq!(
        &bytes[header.len()..header.len() + 9],
        &[255, 0, 0, 0, 255, 0, 0, 0, 255]
    );
    assert_eq!(bytes.len(), header.len() + 1024 * 768 * 3);
    frame.pixels.pop();
    assert!(write_ppm(&path, &frame).is_err());
}
fn export_snapshots(root: &Path) -> io::Result<()> {
    use super::{IcedHarness, UiHarness, fixture_env};
    std::fs::create_dir_all(root)?;
    for role in std::iter::once("launcher").chain(hatos_apps::APPS.iter().map(|a| a.id)) {
        let dir = tempfile::tempdir()?;
        let (env, _) = fixture_env(dir.path());
        let mut h = IcedHarness::start(role, env);
        if role == "console" {
            assert!(super::run_until(
                &mut h,
                std::time::Duration::from_secs(3),
                |s| s.terminal_rows.iter().any(|row| row.contains("hatos>"))
            ));
        }
        write_ppm(&root.join(format!("{role}.ppm")), &h.frame())?;
    }
    Ok(())
}

#[test]
#[ignore = "writes optional visual snapshots"]
fn export_iced_snapshots() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../build/ui-snapshots/iced");
    export_snapshots(&root).unwrap();
}

#[test]
fn exports_snapshots_to_requested_directory() {
    let dir = tempfile::tempdir().unwrap();
    export_snapshots(dir.path()).unwrap();
    for role in std::iter::once("launcher").chain(hatos_apps::APPS.iter().map(|a| a.id)) {
        assert!(dir.path().join(format!("{role}.ppm")).is_file());
    }
}
