use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
};
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    #[default]
    Simple,
    Oneshot,
    Notify,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Restart {
    #[default]
    No,
    OnFailure,
    Always,
}
/// Process settings. Exec is an argument vector, never a shell command.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    pub exec: Vec<String>,
    #[serde(default)]
    pub kind: Kind,
    #[serde(default)]
    pub restart: Restart,
    #[serde(default = "restart_delay")]
    pub restart_ms: u64,
    #[serde(default = "start_timeout")]
    pub timeout_start_ms: u64,
    #[serde(default)]
    pub console: bool,
}
const fn restart_delay() -> u64 {
    1000
}
const fn start_timeout() -> u64 {
    30_000
}
/// A `.service` owns a process; a `.target` groups required units.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unit {
    pub description: String,
    #[serde(default)]
    pub requires: Vec<String>,
    #[serde(default)]
    pub after: Vec<String>,
    #[serde(default)]
    pub conflicts: Vec<String>,
    pub service: Option<Service>,
}
/// Load and validate the complete unit directory before launching anything.
/// # Errors
/// Rejects invalid TOML, unknown fields, missing dependencies, or dependency cycles.
pub fn load(directory: &Path) -> io::Result<BTreeMap<String, Unit>> {
    let mut units = BTreeMap::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| io::Error::other("invalid unit filename"))?;
        if !name.ends_with(".service") && !name.ends_with(".target") {
            continue;
        }
        let unit = toml::from_str(&fs::read_to_string(&path)?)
            .map_err(|error| io::Error::other(format!("{name}: {error}")))?;
        units.insert(name.into(), unit);
    }
    validate(&units)?;
    Ok(units)
}
/// Check all references and reject invalid process settings and cycles.
/// # Errors
/// Returns the unit or dependency responsible for invalid configuration.
pub fn validate(units: &BTreeMap<String, Unit>) -> io::Result<()> {
    if units.is_empty() || units.len() > 128 {
        return Err(io::Error::other("expected 1..128 units"));
    }
    for (name, unit) in units {
        if name.len() > 96
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return Err(io::Error::other(format!("invalid unit name: {name}")));
        }
        if name.ends_with(".service") != unit.service.is_some() {
            return Err(io::Error::other(format!(
                "{name}: service section does not match filename"
            )));
        }
        if let Some(service) = &unit.service {
            if service.exec.first().is_none_or(|p| !p.starts_with('/'))
                || service.exec.iter().any(|p| p.contains('\0'))
                || service.timeout_start_ms == 0
                || service.restart_ms == 0
            {
                return Err(io::Error::other(format!("{name}: invalid exec or timeout")));
            }
            if service.kind == Kind::Oneshot && service.restart == Restart::Always {
                return Err(io::Error::other(format!(
                    "{name}: oneshot cannot restart always"
                )));
            }
        }
        for dependency in unit
            .requires
            .iter()
            .chain(&unit.after)
            .chain(&unit.conflicts)
        {
            if !units.contains_key(dependency) {
                return Err(io::Error::other(format!("{name}: missing {dependency}")));
            }
        }
        visit(name, units, &mut BTreeSet::new(), &mut BTreeSet::new())?;
    }
    Ok(())
}
fn visit<'a>(
    name: &'a str,
    units: &'a BTreeMap<String, Unit>,
    visiting: &mut BTreeSet<&'a str>,
    done: &mut BTreeSet<&'a str>,
) -> io::Result<()> {
    if done.contains(name) {
        return Ok(());
    }
    if !visiting.insert(name) {
        return Err(io::Error::other(format!("dependency cycle at {name}")));
    }
    let unit = &units[name];
    for dependency in unit.requires.iter().chain(&unit.after) {
        visit(dependency, units, visiting, done)?;
    }
    visiting.remove(name);
    done.insert(name);
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    fn target(requires: &[&str], after: &[&str]) -> Unit {
        Unit {
            description: "test".into(),
            requires: requires.iter().map(|s| (*s).into()).collect(),
            after: after.iter().map(|s| (*s).into()).collect(),
            service: None,
            conflicts: vec![],
        }
    }
    #[test]
    fn missing_references_and_mixed_cycles_are_rejected() {
        let mut units = BTreeMap::from([("a.target".into(), target(&["b.target"], &[]))]);
        assert!(validate(&units).is_err());
        units.insert("b.target".into(), target(&[], &["a.target"]));
        assert!(validate(&units).is_err());
        units.insert("b.target".into(), target(&[], &[]));
        assert!(validate(&units).is_ok());
    }
    #[test]
    fn unknown_fields_are_errors() {
        assert!(toml::from_str::<Unit>("description='test'\nrestart='always'").is_err());
    }
    #[test]
    fn shipped_units_are_valid() -> io::Result<()> {
        let units = load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/units"))?;
        assert!(units.contains_key("graphical.target"));
        Ok(())
    }
}
