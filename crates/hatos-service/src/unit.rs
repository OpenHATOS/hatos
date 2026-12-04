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
    use proptest::prelude::*;

    fn target() -> Unit {
        Unit {
            description: "test".into(),
            requires: vec![],
            after: vec![],
            conflicts: vec![],
            service: None,
        }
    }
    fn service() -> Unit {
        toml::from_str("description='test'\n[service]\nexec=['/bin/test']").unwrap()
    }
    fn shipped() -> BTreeMap<String, Unit> {
        load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/units")).unwrap()
    }
    mod positive {
        use super::*;
        #[test]
        fn validation_accepts_maximum_unit_count_and_name_length() {
            let mut units = BTreeMap::new();
            for index in 0..127 {
                units.insert(format!("{index}.target"), target());
            }
            units.insert(format!("{}.target", "a".repeat(89)), target());
            assert_eq!(units.len(), 128);
            assert_eq!(units.keys().map(String::len).max(), Some(96));
            assert!(validate(&units).is_ok());
        }
        #[test]
        fn defaults_match_documented_values() {
            let s = service().service.unwrap();
            assert_eq!(
                (
                    s.kind,
                    s.restart,
                    s.restart_ms,
                    s.timeout_start_ms,
                    s.console
                ),
                (Kind::Simple, Restart::No, 1000, 30_000, false)
            );
        }
        #[test]
        fn kebab_case_enums_parse() {
            let u: Unit = toml::from_str("description='test'\n[service]\nexec=['/bin/test']\nkind='notify'\nrestart='on-failure'").unwrap();
            let s = u.service.unwrap();
            assert_eq!((s.kind, s.restart), (Kind::Notify, Restart::OnFailure));
        }
        #[test]
        fn load_ignores_non_unit_files() {
            let d = tempfile::tempdir().unwrap();
            fs::write(d.path().join("ok.target"), "description='ok'").unwrap();
            fs::write(d.path().join("README.txt"), "invalid").unwrap();
            fs::write(d.path().join("bad.service.bak"), "invalid").unwrap();
            let units = load(d.path()).unwrap();
            assert_eq!(
                units.keys().map(String::as_str).collect::<Vec<_>>(),
                ["ok.target"]
            );
        }
        #[test]
        fn shipped_units_have_expected_graph() {
            let u = shipped();
            assert!(
                u["graphical.target"]
                    .requires
                    .contains(&"compositor.service".into())
            );
            assert!(
                !u["graphical.target"]
                    .requires
                    .contains(&"console.service".into())
            );
            assert!(
                u["compositor.service"]
                    .conflicts
                    .contains(&"console.service".into())
            );
            assert!(
                u["console.service"]
                    .conflicts
                    .contains(&"compositor.service".into())
            );
            assert!(
                u["sshd.service"]
                    .requires
                    .contains(&"network.service".into())
            );
            assert!(u["sshd.service"].after.contains(&"network.service".into()));
            let required_by: Vec<_> = u
                .iter()
                .filter(|(_, unit)| unit.requires.iter().any(|name| name == "storage.service"))
                .map(|(name, _)| name.as_str())
                .collect();
            assert_eq!(required_by, ["multi-user.target"]);
            for name in ["sshd.service", "compositor.service", "console.service"] {
                assert!(u[name].after.iter().any(|unit| unit == "storage.service"));
            }
            let storage = u["storage.service"].service.as_ref().unwrap();
            assert_eq!(storage.exec, ["/bin/hatos-mount"]);
            assert_eq!(
                (storage.kind, storage.restart),
                (Kind::Oneshot, Restart::OnFailure)
            );
            let s = u["network.service"].service.as_ref().unwrap();
            assert_eq!((s.kind, s.restart), (Kind::Oneshot, Restart::OnFailure));
        }
        #[test]
        fn recovery_units_only_start_the_local_console() {
            let units =
                load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/units-initramfs"))
                    .unwrap();
            assert_eq!(
                units.keys().map(String::as_str).collect::<Vec<_>>(),
                ["console.service", "console.target"]
            );
            assert_eq!(units["console.target"].requires, ["console.service"]);
            assert!(units["console.service"].service.as_ref().unwrap().console);
        }
        #[test]
        fn every_shipped_exec_names_a_workspace_crate() {
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates");
            for (name, unit) in shipped() {
                if let Some(s) = unit.service {
                    let executable = Path::new(&s.exec[0]).file_name().unwrap();
                    assert!(root.join(executable).is_dir(), "{name}: {}", s.exec[0]);
                }
            }
        }
    }
    mod negative {
        use super::*;
        #[test]
        fn validation_rejections() {
            let mut cases: Vec<(BTreeMap<String, Unit>, &str)> =
                vec![(BTreeMap::new(), "expected 1..128 units")];
            cases.push((
                (0..129)
                    .map(|i| (format!("u{i}.target"), target()))
                    .collect(),
                "expected 1..128 units",
            ));
            for name in [
                "bad name.target".to_string(),
                "bad/name.target".to_string(),
                format!("{}.target", "a".repeat(90)),
            ] {
                cases.push((BTreeMap::from([(name, target())]), "invalid unit name"));
            }
            cases.push((
                BTreeMap::from([("a.service".into(), target())]),
                "service section does not match filename",
            ));
            cases.push((
                BTreeMap::from([("a.target".into(), service())]),
                "service section does not match filename",
            ));
            for exec in [vec!["relative".into()], vec![], vec!["/bin/a\0b".into()]] {
                let mut u = service();
                u.service.as_mut().unwrap().exec = exec;
                cases.push((
                    BTreeMap::from([("a.service".into(), u)]),
                    "invalid exec or timeout",
                ));
            }
            for timeout in [true, false] {
                let mut u = service();
                let s = u.service.as_mut().unwrap();
                if timeout {
                    s.timeout_start_ms = 0;
                } else {
                    s.restart_ms = 0;
                }
                cases.push((
                    BTreeMap::from([("a.service".into(), u)]),
                    "invalid exec or timeout",
                ));
            }
            let mut u = service();
            let s = u.service.as_mut().unwrap();
            s.kind = Kind::Oneshot;
            s.restart = Restart::Always;
            cases.push((
                BTreeMap::from([("a.service".into(), u)]),
                "oneshot cannot restart always",
            ));
            for edge in 0..3 {
                let mut u = target();
                match edge {
                    0 => &mut u.conflicts,
                    1 => &mut u.requires,
                    _ => &mut u.after,
                }
                .push("missing.target".into());
                cases.push((
                    BTreeMap::from([("a.target".into(), u)]),
                    "missing missing.target",
                ));
            }
            let mut u = target();
            u.requires.push("a.target".into());
            cases.push((BTreeMap::from([("a.target".into(), u)]), "dependency cycle"));
            let mut first = target();
            first.requires.push("b.target".into());
            let mut second = target();
            second.after.push("c.target".into());
            let mut third = target();
            third.requires.push("a.target".into());
            cases.push((
                BTreeMap::from([
                    ("a.target".into(), first),
                    ("b.target".into(), second),
                    ("c.target".into(), third),
                ]),
                "dependency cycle",
            ));
            for (units, expected) in cases {
                let error = validate(&units).unwrap_err().to_string();
                assert!(error.contains(expected), "expected {expected}: {error}");
            }
        }
        #[test]
        fn load_rejects_bad_toml_unknown_field_and_missing_directory() {
            let d = tempfile::tempdir().unwrap();
            let path = d.path().join("bad.service");
            fs::write(&path, "[").unwrap();
            assert!(
                load(d.path())
                    .unwrap_err()
                    .to_string()
                    .contains("bad.service")
            );
            fs::write(
                &path,
                "description='x'\nunknown=true\n[service]\nexec=['/bin/test']",
            )
            .unwrap();
            let error = load(d.path()).unwrap_err().to_string();
            assert!(
                error.contains("bad.service") && error.contains("unknown"),
                "{error}"
            );
            assert_eq!(
                load(&d.path().join("missing")).unwrap_err().kind(),
                io::ErrorKind::NotFound
            );
        }
        #[test]
        fn load_unreadable_directory_returns_permission_denied() {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o000)).unwrap();
            // Root and processes with DAC override can still read this directory.
            if fs::read_dir(dir.path()).is_ok() {
                fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
                return;
            }
            let result = load(dir.path());
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
    }
    mod robustness {
        use super::*;
        fn cycle(i: usize, graph: &[Vec<usize>], state: &mut [u8]) -> bool {
            if state[i] == 1 {
                return true;
            }
            if state[i] == 2 {
                return false;
            }
            state[i] = 1;
            if graph[i].iter().any(|&j| cycle(j, graph, state)) {
                return true;
            }
            state[i] = 2;
            false
        }
        proptest! {
            #![proptest_config(ProptestConfig { failure_persistence: None, ..ProptestConfig::default() })]
            #[test]
            fn arbitrary_toml_never_panics(input in prop_oneof![".*", "[a-z=\\[\\]\\n]{0,32}"]) {
                let result = toml::from_str::<Unit>(&input);
                prop_assert!(result.is_ok() || result.is_err());
            }
            #[test]
            fn generated_service_fields_round_trip(
                description in "[a-zA-Z0-9 ]{0,40}",
                suffix in "[a-z0-9]{1,20}",
                requires in proptest::collection::vec("[a-z]{1,8}\\.target", 0..4),
                after in proptest::collection::vec("[a-z]{1,8}\\.target", 0..4),
                conflicts in proptest::collection::vec("[a-z]{1,8}\\.service", 0..4),
                kind_index in 0usize..3,
                restart_index in 0usize..3,
                restart_ms in prop_oneof![1u64..=1_000_000, Just(1), Just(1000)],
                timeout_ms in prop_oneof![1u64..=1_000_000, Just(1), Just(30_000)],
                console in any::<bool>(),
            ) {
                let kinds = [("simple", Kind::Simple), ("oneshot", Kind::Oneshot), ("notify", Kind::Notify)];
                let restarts = [("no", Restart::No), ("on-failure", Restart::OnFailure), ("always", Restart::Always)];
                let restart_index = if kind_index == 1 && restart_index == 2 { 1 } else { restart_index };
                let exec = vec![format!("/bin/{suffix}"), suffix];
                let input = format!("description={description:?}\nrequires={requires:?}\nafter={after:?}\nconflicts={conflicts:?}\n[service]\nexec={exec:?}\nkind={:?}\nrestart={:?}\nrestart_ms={restart_ms}\ntimeout_start_ms={timeout_ms}\nconsole={console}\n", kinds[kind_index].0, restarts[restart_index].0);
                let unit: Unit = toml::from_str(&input).unwrap();
                prop_assert_eq!(unit.description, description);
                prop_assert_eq!(unit.requires, requires);
                prop_assert_eq!(unit.after, after);
                prop_assert_eq!(unit.conflicts, conflicts);
                let service = unit.service.unwrap();
                prop_assert_eq!(service.exec, exec);
                prop_assert_eq!(service.kind, kinds[kind_index].1);
                prop_assert_eq!(service.restart, restarts[restart_index].1);
                prop_assert_eq!(service.restart_ms, restart_ms);
                prop_assert_eq!(service.timeout_start_ms, timeout_ms);
                prop_assert_eq!(service.console, console);
            }
            #[test]
            fn unknown_top_level_field_is_rejected(description in "[a-zA-Z0-9 ]{0,40}") {
                let valid = format!("description={description:?}\n[service]\nexec=['/bin/test']\n");
                prop_assert!(toml::from_str::<Unit>(&valid).is_ok());
                let invalid = format!("unexpected_field=true\n{valid}");
                let error = toml::from_str::<Unit>(&invalid).unwrap_err().to_string();
                prop_assert!(error.contains("unexpected_field"), "{}", error);
            }
            #[test]
            fn random_graphs_validate_without_panic_and_cycles_are_always_rejected(n in prop_oneof![0usize..=8, Just(1), Just(8)], edges in proptest::collection::vec((0usize..8, 0usize..8, any::<bool>()), 0..=80)) {
                let n = n.max(1);
                let mut units: BTreeMap<String, Unit> = (0..n).map(|i| (format!("u{i}.target"), target())).collect();
                let mut graph = vec![vec![]; n];
                for (source, destination, after) in edges {
                    let source = source % n;
                    let destination = destination % n;
                    graph[source].push(destination);
                    let unit = units.get_mut(&format!("u{source}.target")).unwrap();
                    let dependencies = if after { &mut unit.after } else { &mut unit.requires };
                    dependencies.push(format!("u{destination}.target"));
                }
                let mut state = vec![0; n];
                let cyclic = (0..n).any(|i| cycle(i, &graph, &mut state));
                prop_assert_eq!(validate(&units).is_err(), cyclic);
            }
        }
    }
}
