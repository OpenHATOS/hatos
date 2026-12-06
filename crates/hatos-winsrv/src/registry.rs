use std::collections::BTreeMap;

use crate::protocol::{RegHive, RegValue};

/// Win32 registry error codes.
pub const ERROR_FILE_NOT_FOUND: u32 = 2;
pub const ERROR_NO_MORE_ITEMS: u32 = 259;

/// Hierarchical in-memory Windows Registry store.
#[derive(Debug, Clone)]
pub struct RegistryStore {
    roots: BTreeMap<String, RegNode>,
}

#[derive(Debug, Clone, Default)]
struct RegNode {
    subkeys: BTreeMap<String, RegNode>,
    values: BTreeMap<String, RegValue>,
}

impl Default for RegistryStore {
    fn default() -> Self {
        Self::new()
    }
}

impl RegistryStore {
    /// Create a registry store pre-populated with standard `HKLM`/`HKCU`/`HKCR`/`HKU` hives
    /// and basic Windows environment keys.
    #[must_use]
    pub fn new() -> Self {
        let mut roots = BTreeMap::new();
        for hive in [
            RegHive::ClassesRoot,
            RegHive::CurrentUser,
            RegHive::LocalMachine,
            RegHive::Users,
        ] {
            roots.insert(hive.name().to_string(), RegNode::default());
        }
        let mut store = Self { roots };
        let _ = store.set_value(
            "HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion",
            "ProductName",
            RegValue::Sz("HATOS Windows Compatibility Layer".to_string()),
        );
        let _ = store.set_value(
            "HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion",
            "CurrentBuild",
            RegValue::Sz("19045".to_string()),
        );
        let _ = store.set_value(
            "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment",
            "OS",
            RegValue::Sz("Windows_NT".to_string()),
        );
        store
    }

    /// Open or create a registry key path (e.g. `HKLM\SOFTWARE\Test`).
    ///
    /// # Errors
    /// Returns Win32 `ERROR_FILE_NOT_FOUND` if `create` is `false` and the key does not exist.
    pub fn open_key(&mut self, full_path: &str, create: bool) -> Result<String, u32> {
        let normalized = normalize_path(full_path);
        let mut parts = normalized.split('\\');
        let root_name = parts.next().ok_or(ERROR_FILE_NOT_FOUND)?;
        let mut node = self.roots.get_mut(root_name).ok_or(ERROR_FILE_NOT_FOUND)?;

        let mut canonical = root_name.to_string();
        for seg in parts {
            if seg.is_empty() {
                continue;
            }
            if create {
                node = node.subkeys.entry(seg.to_string()).or_default();
            } else {
                node = find_subkey_mut(&mut node.subkeys, seg).ok_or(ERROR_FILE_NOT_FOUND)?;
            }
            canonical.push('\\');
            canonical.push_str(seg);
        }
        Ok(canonical)
    }

    /// Query a value under `full_path`.
    ///
    /// # Errors
    /// Returns `ERROR_FILE_NOT_FOUND` if the key or value does not exist.
    pub fn query_value(&self, full_path: &str, name: &str) -> Result<RegValue, u32> {
        let node = self.find_node(full_path).ok_or(ERROR_FILE_NOT_FOUND)?;
        find_value(&node.values, name)
            .cloned()
            .ok_or(ERROR_FILE_NOT_FOUND)
    }

    /// Set a value under `full_path`, creating intermediate keys if needed.
    ///
    /// # Errors
    /// Returns `ERROR_FILE_NOT_FOUND` if the root hive is unknown.
    pub fn set_value(&mut self, full_path: &str, name: &str, val: RegValue) -> Result<(), u32> {
        let canonical = self.open_key(full_path, true)?;
        let node = self.find_node_mut(&canonical).ok_or(ERROR_FILE_NOT_FOUND)?;
        // Replace existing case-insensitively if present.
        if let Some(existing_key) = node
            .values
            .keys()
            .find(|k| k.eq_ignore_ascii_case(name))
            .cloned()
        {
            node.values.insert(existing_key, val);
        } else {
            node.values.insert(name.to_string(), val);
        }
        Ok(())
    }

    /// Delete a value under `full_path`.
    ///
    /// # Errors
    /// Returns `ERROR_FILE_NOT_FOUND` if the key or value does not exist.
    pub fn delete_value(&mut self, full_path: &str, name: &str) -> Result<(), u32> {
        let node = self.find_node_mut(full_path).ok_or(ERROR_FILE_NOT_FOUND)?;
        let key = node
            .values
            .keys()
            .find(|k| k.eq_ignore_ascii_case(name))
            .cloned()
            .ok_or(ERROR_FILE_NOT_FOUND)?;
        node.values.remove(&key);
        Ok(())
    }

    /// Enumerate subkey name at `index`.
    ///
    /// # Errors
    /// Returns `ERROR_FILE_NOT_FOUND` if the key is missing or `ERROR_NO_MORE_ITEMS` if `index` is past the end.
    pub fn enum_key(&self, full_path: &str, index: u32) -> Result<String, u32> {
        let node = self.find_node(full_path).ok_or(ERROR_FILE_NOT_FOUND)?;
        node.subkeys
            .keys()
            .nth(usize::try_from(index).unwrap_or(usize::MAX))
            .cloned()
            .ok_or(ERROR_NO_MORE_ITEMS)
    }

    /// Enumerate value name at `index`.
    ///
    /// # Errors
    /// Returns `ERROR_FILE_NOT_FOUND` if the key is missing or `ERROR_NO_MORE_ITEMS` if `index` is past the end.
    pub fn enum_value(&self, full_path: &str, index: u32) -> Result<String, u32> {
        let node = self.find_node(full_path).ok_or(ERROR_FILE_NOT_FOUND)?;
        node.values
            .keys()
            .nth(usize::try_from(index).unwrap_or(usize::MAX))
            .cloned()
            .ok_or(ERROR_NO_MORE_ITEMS)
    }

    fn find_node(&self, full_path: &str) -> Option<&RegNode> {
        let normalized = normalize_path(full_path);
        let mut parts = normalized.split('\\');
        let root_name = parts.next()?;
        let mut node = self.roots.get(root_name)?;
        for seg in parts {
            if seg.is_empty() {
                continue;
            }
            node = find_subkey(&node.subkeys, seg)?;
        }
        Some(node)
    }

    fn find_node_mut(&mut self, full_path: &str) -> Option<&mut RegNode> {
        let normalized = normalize_path(full_path);
        let mut parts = normalized.split('\\');
        let root_name = parts.next()?;
        let mut node = self.roots.get_mut(root_name)?;
        for seg in parts {
            if seg.is_empty() {
                continue;
            }
            node = find_subkey_mut(&mut node.subkeys, seg)?;
        }
        Some(node)
    }
}

fn normalize_path(path: &str) -> String {
    path.replace('/', "\\").trim_matches('\\').to_string()
}

fn find_subkey<'a>(map: &'a BTreeMap<String, RegNode>, name: &str) -> Option<&'a RegNode> {
    if let Some(v) = map.get(name) {
        return Some(v);
    }
    map.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v)
}

fn find_subkey_mut<'a>(
    map: &'a mut BTreeMap<String, RegNode>,
    name: &str,
) -> Option<&'a mut RegNode> {
    if map.contains_key(name) {
        return map.get_mut(name);
    }
    let found = map.keys().find(|k| k.eq_ignore_ascii_case(name)).cloned()?;
    map.get_mut(&found)
}

fn find_value<'a>(map: &'a BTreeMap<String, RegValue>, name: &str) -> Option<&'a RegValue> {
    if let Some(v) = map.get(name) {
        return Some(v);
    }
    map.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v)
}
