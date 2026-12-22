//! User namespaces (ADR 0011, stage 1; issue #605).
//!
//! A task belongs to one user namespace. Namespace 0 is the initial one and has no record. A
//! namespace created by `unshare(CLONE_NEWUSER)` or `clone(CLONE_NEWUSER|SIGCHLD)` has a parent, an
//! owner (the effective uid of its creator) and at most one uid extent and one gid extent.
//!
//! **Safety rule.** The credentials of a task are never changed when it enters a namespace. The
//! kernel's global checks (`Credentials::is_privileged`) therefore read the same bits as before, so
//! a user namespace cannot give a task power over the global mount tree or devices. A
//! namespace-scoped check asks [`Table::holds_in`]: a task is privileged inside a namespace it is in
//! (not the initial one), and in no other.
//!
//! Limits, in this stage: one extent per map, and ids that the task reads (`getuid`) are not
//! translated through the map.

use crate::abi::errno;
extern crate alloc;

use alloc::vec::Vec;

/// `CLONE_NEWUSER`.
pub const CLONE_NEWUSER: u64 = 0x1000_0000;
/// `CLONE_NEWNS`: a new mount namespace.
pub const CLONE_NEWNS: u64 = 0x0002_0000;
/// The other `CLONE_NEW*` flags (cgroup, uts, ipc, pid, net), not implemented in this stage.
pub const CLONE_NEW_OTHER: u64 =
    0x0200_0000 | 0x0400_0000 | 0x0800_0000 | 0x2000_0000 | 0x4000_0000;
/// Every capability Linux defines (0 to 40): what a task holds inside a namespace it has just entered.
pub const ALL_CAPS: u64 = (1 << 41) - 1;
/// Most user namespaces alive at once.
pub const MAX_NAMESPACES: usize = 64;
/// Deepest nesting of user namespaces, as on Linux.
pub const MAX_DEPTH: usize = 32;
/// Most namespaces one effective uid owns at once, so that one user cannot fill the table.
pub const MAX_PER_OWNER: usize = 16;

/// One line of a `uid_map` or `gid_map`: `inner outer count`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub inner: u32,
    pub outer: u32,
    pub count: u32,
}

/// What the kernel keeps for one user namespace.
#[derive(Clone, Copy, Debug)]
pub struct UserNs {
    pub parent: u32,
    pub owner_euid: u32,
    pub uid_map: Option<Extent>,
    pub gid_map: Option<Extent>,
    /// `setgroups` was set to `deny`. A gid map written without `CAP_SETGID` needs it first.
    pub setgroups_denied: bool,
}

/// Every user namespace, by id. An id is its position plus one; 0 is the initial namespace.
#[derive(Default)]
pub struct Table {
    spaces: Vec<Option<UserNs>>,
}

impl Table {
    #[must_use]
    pub const fn new() -> Self {
        Self { spaces: Vec::new() }
    }

    /// The record of namespace `id`, or `None` for the initial namespace or an unknown id.
    #[must_use]
    pub fn get(&self, id: u32) -> Option<&UserNs> {
        let index = usize::try_from(id.checked_sub(1)?).ok()?;
        self.spaces.get(index)?.as_ref()
    }

    /// How many namespaces lie between `id` and the initial one, counting `id` itself.
    #[must_use]
    pub fn depth(&self, id: u32) -> usize {
        let mut depth = 0;
        let mut at = id;
        while let Some(space) = self.get(at) {
            depth += 1;
            at = space.parent;
            if depth > MAX_DEPTH + 1 {
                break;
            }
        }
        depth
    }

    /// Makes a namespace below `parent`, owned by `owner_euid`, and returns its id.
    ///
    /// # Errors
    /// `ENOSPC` when the table or the nesting is full.
    pub fn create(&mut self, parent: u32, owner_euid: u32) -> Result<u32, i64> {
        if self.depth(parent) >= MAX_DEPTH
            || self
                .spaces
                .iter()
                .flatten()
                .filter(|s| s.owner_euid == owner_euid)
                .count()
                >= MAX_PER_OWNER
        {
            return Err(-errno::ENOSPC);
        }
        let space = UserNs {
            parent,
            owner_euid,
            uid_map: None,
            gid_map: None,
            setgroups_denied: false,
        };
        let slot = if let Some(free) = self.spaces.iter().position(Option::is_none) {
            self.spaces[free] = Some(space);
            free
        } else if self.spaces.len() < MAX_NAMESPACES {
            self.spaces.push(Some(space));
            self.spaces.len() - 1
        } else {
            return Err(-errno::ENOSPC);
        };
        u32::try_from(slot + 1).map_err(|_| -errno::ENOSPC)
    }

    /// Frees every namespace that no live task is in and that is not the parent of one that is.
    /// The caller passes the namespace of every live task. Call it before [`Table::create`], so a
    /// namespace that every task has left is reclaimed without a hook at exit.
    pub fn retain_live(&mut self, live: &[u32]) {
        let mut keep = alloc::vec![false; self.spaces.len()];
        for &id in live {
            let mut at = id;
            while let Some(index) = at.checked_sub(1).and_then(|n| usize::try_from(n).ok()) {
                if index >= keep.len() || keep[index] {
                    break;
                }
                keep[index] = true;
                at = self.spaces[index].as_ref().map_or(0, |space| space.parent);
            }
        }
        for (space, keep) in self.spaces.iter_mut().zip(keep) {
            if !keep {
                *space = None;
            }
        }
    }

    /// Whether a task in namespace `task` holds a capability over a resource that namespace
    /// `owner` owns. Only the namespace that owns a resource gives power over it, and the initial
    /// namespace is judged by the credentials, never here.
    #[must_use]
    pub fn holds_in(&self, task: u32, owner: u32) -> bool {
        task != 0 && task == owner && self.get(task).is_some()
    }

    /// Whether `uid` is root inside namespace `id`, so that its program keeps the capabilities it
    /// holds there over an `exec`. An unmapped uid is nobody inside.
    #[must_use]
    pub fn is_root_in(&self, id: u32, uid: u32) -> bool {
        self.get(id)
            .and_then(|space| space.uid_map)
            .is_some_and(|map| map.inner == 0 && map.outer == uid)
    }

    /// The effective and permitted capabilities in namespace `id` after the real, effective and saved
    /// uids change from `before` to `after`, by the rule of `capabilities(7)`: a task that has no
    /// root uid left loses both sets, and the effective set follows the effective uid. Root is the uid
    /// that is mapped to 0 inside.
    #[must_use]
    pub fn caps_after_uid_change(
        &self,
        id: u32,
        [effective, permitted]: [u64; 2],
        before: [u32; 3],
        after: [u32; 3],
    ) -> [u64; 2] {
        let root = |uid: u32| self.is_root_in(id, uid);
        if before.into_iter().any(root) && !after.into_iter().any(root) {
            return [0, 0];
        }
        match (root(before[1]), root(after[1])) {
            (true, false) => [0, permitted],
            (false, true) => [permitted, permitted],
            _ => [effective, permitted],
        }
    }

    /// Records `setgroups deny` for `id`.
    ///
    /// # Errors
    /// `EPERM` after the gid map is written, `EINVAL` for a word that is not `allow` or `deny`.
    pub fn write_setgroups(&mut self, id: u32, text: &str) -> Result<(), i64> {
        let space = self.space_mut(id)?;
        match text.trim_end_matches('\n') {
            "deny" if space.gid_map.is_none() => {
                space.setgroups_denied = true;
                Ok(())
            }
            "allow" if space.gid_map.is_none() && !space.setgroups_denied => Ok(()),
            "allow" | "deny" => Err(-errno::EPERM),
            _ => Err(-errno::EINVAL),
        }
    }

    /// Writes the uid map of `id` (`gid` false) or the gid map (`gid` true).
    ///
    /// `writer_id` is the writer's euid (or egid for a gid map). `privileged` is whether the writer
    /// holds the capability for it in the parent namespace. Without it, the map is one extent of
    /// count 1 that maps the writer's own id, and a gid map needs `setgroups deny` first.
    ///
    /// # Errors
    /// `EPERM` when the map is written already or the rules above fail, `EINVAL` for text that is
    /// not exactly one `inner outer count` line (several lines are not supported yet).
    pub fn write_map(
        &mut self,
        id: u32,
        gid: bool,
        writer_id: u32,
        privileged: bool,
        text: &str,
    ) -> Result<(), i64> {
        let extent = parse_map(text)?;
        let space = self.space_mut(id)?;
        if if gid { space.gid_map } else { space.uid_map }.is_some() {
            return Err(-errno::EPERM);
        }
        if !privileged {
            if extent.count != 1 || extent.outer != writer_id {
                return Err(-errno::EPERM);
            }
            if gid && !space.setgroups_denied {
                return Err(-errno::EPERM);
            }
        }
        if gid {
            space.gid_map = Some(extent);
        } else {
            space.uid_map = Some(extent);
        }
        Ok(())
    }

    /// Whether namespace `id` has a uid map, so ids inside it mean something.
    #[must_use]
    pub fn has_uid_map(&self, id: u32) -> bool {
        self.get(id).is_some_and(|space| space.uid_map.is_some())
    }

    fn space_mut(&mut self, id: u32) -> Result<&mut UserNs, i64> {
        let index =
            usize::try_from(id.checked_sub(1).ok_or(-errno::EPERM)?).map_err(|_| -errno::EINVAL)?;
        self.spaces
            .get_mut(index)
            .and_then(Option::as_mut)
            .ok_or(-errno::ENOENT)
    }
}

/// Parses `inner outer count` and a newline. One line only.
///
/// # Errors
/// `EINVAL` for anything else, or a count of 0.
pub fn parse_map(text: &str) -> Result<Extent, i64> {
    let line = text.strip_suffix('\n').unwrap_or(text);
    if line.contains('\n') {
        return Err(-errno::EINVAL);
    }
    let mut fields = line.split_ascii_whitespace();
    let mut next = || -> Result<u32, i64> {
        fields
            .next()
            .ok_or(-errno::EINVAL)?
            .parse()
            .map_err(|_| -errno::EINVAL)
    };
    let (inner, outer, count) = (next()?, next()?, next()?);
    if fields.next().is_some()
        || count == 0
        || inner.checked_add(count).is_none()
        || outer.checked_add(count).is_none()
    {
        return Err(-errno::EINVAL);
    }
    Ok(Extent {
        inner,
        outer,
        count,
    })
}

#[cfg(test)]
mod tests {
    use super::{Extent, MAX_DEPTH, MAX_NAMESPACES, Table, parse_map};
    use crate::abi::errno;

    #[test]
    fn a_map_is_one_line_of_three_numbers() {
        assert_eq!(
            parse_map("0 1000 1\n"),
            Ok(Extent {
                inner: 0,
                outer: 1000,
                count: 1
            })
        );
        assert_eq!(
            parse_map("0 1000 1"),
            Ok(Extent {
                inner: 0,
                outer: 1000,
                count: 1
            })
        );
        for bad in [
            "",
            "0 1000\n",
            "0 1000 0\n",
            "0 1000 1 1\n",
            "a b c\n",
            "0 1 1\n2 3 1\n",
            "4294967295 0 2\n",
        ] {
            assert_eq!(parse_map(bad), Err(-errno::EINVAL), "{bad:?}");
        }
    }

    #[test]
    fn namespaces_nest_and_have_a_limit() {
        let mut table = Table::new();
        let first = table.create(0, 1000).unwrap();
        let second = table.create(first, 1000).unwrap();
        assert_eq!((first, second), (1, 2));
        assert_eq!(table.depth(second), 2);
        let mut top = second;
        // A different owner at each level, so the per-owner cap does not apply.
        for owner in 2..u32::try_from(MAX_DEPTH).unwrap() {
            top = table.create(top, 2000 + owner).unwrap();
        }
        assert_eq!(table.depth(top), MAX_DEPTH);
        assert_eq!(table.create(top, 9999), Err(-errno::ENOSPC));
        let mut wide = Table::new();
        for owner in 0..u32::try_from(MAX_NAMESPACES).unwrap() {
            wide.create(0, owner).unwrap();
        }
        assert_eq!(wide.create(0, 9999), Err(-errno::ENOSPC));
    }

    #[test]
    fn a_namespace_that_no_task_is_in_is_reclaimed_and_its_slot_reused() {
        let mut table = Table::new();
        let a = table.create(0, 1000).unwrap();
        let b = table.create(a, 1000).unwrap();
        let c = table.create(0, 1000).unwrap();
        table.retain_live(&[b]);
        assert!(
            table.get(a).is_some(),
            "the parent of a live namespace stays"
        );
        assert!(table.get(b).is_some());
        assert!(table.get(c).is_none(), "nobody is in c");
        assert_eq!(table.create(0, 1000), Ok(c), "the freed slot is reused");
        table.retain_live(&[]);
        assert!(table.get(a).is_none() && table.get(b).is_none());
    }

    #[test]
    fn only_the_mapped_root_is_root_inside() {
        let mut table = Table::new();
        let id = table.create(0, 1000).unwrap();
        assert!(!table.is_root_in(id, 1000), "no map yet");
        table.write_map(id, false, 1000, false, "0 1000 1").unwrap();
        assert!(table.is_root_in(id, 1000));
        assert!(!table.is_root_in(id, 1001) && !table.is_root_in(0, 0));
        let user = table.create(0, 1000).unwrap();
        table
            .write_map(user, false, 1000, false, "1000 1000 1")
            .unwrap();
        assert!(!table.is_root_in(user, 1000));
    }

    #[test]
    fn leaving_the_mapped_root_drops_the_capabilities_inside() {
        let mut table = Table::new();
        let id = table.create(0, 0).unwrap();
        let change = |table: &Table, caps, before, after| {
            table.caps_after_uid_change(id, caps, before, after)
        };
        // Without a map there is no root inside, so nothing changes, as on Linux.
        assert_eq!(change(&table, [3, 7], [0; 3], [1000; 3]), [3, 7]);
        table.write_map(id, false, 0, true, "0 0 1").unwrap();
        assert_eq!(change(&table, [3, 7], [0; 3], [1000; 3]), [0, 0]);
        assert_eq!(change(&table, [3, 7], [0; 3], [0, 1000, 0]), [0, 7]);
        assert_eq!(change(&table, [0, 7], [0, 1000, 0], [0; 3]), [7, 7]);
        assert_eq!(change(&table, [3, 7], [0; 3], [0; 3]), [3, 7]);
        assert_eq!(change(&table, [3, 7], [5; 3], [6; 3]), [3, 7]);
    }

    #[test]
    fn one_owner_cannot_fill_the_table() {
        let mut table = Table::new();
        for _ in 0..super::MAX_PER_OWNER {
            table.create(0, 1000).unwrap();
        }
        assert_eq!(table.create(0, 1000), Err(-errno::ENOSPC));
        assert!(table.create(0, 1001).is_ok(), "another owner still can");
    }

    #[test]
    fn only_the_owning_namespace_gives_power_and_never_the_initial_one() {
        let mut table = Table::new();
        let a = table.create(0, 1000).unwrap();
        let b = table.create(0, 1000).unwrap();
        assert!(table.holds_in(a, a));
        assert!(!table.holds_in(a, b), "another namespace's resource");
        assert!(!table.holds_in(a, 0), "the initial namespace is global");
        assert!(
            !table.holds_in(0, 0),
            "the initial namespace is judged by credentials"
        );
        assert!(!table.holds_in(7, 7), "an unknown namespace");
    }

    #[test]
    fn an_unprivileged_writer_maps_only_its_own_id_once() {
        let mut table = Table::new();
        let id = table.create(0, 1000).unwrap();
        assert_eq!(
            table.write_map(id, false, 1000, false, "0 1001 1\n"),
            Err(-errno::EPERM)
        );
        assert_eq!(
            table.write_map(id, false, 1000, false, "0 1000 2\n"),
            Err(-errno::EPERM)
        );
        assert_eq!(
            table.write_map(id, false, 1000, false, "0 1000 1\n"),
            Ok(())
        );
        assert!(table.has_uid_map(id));
        assert_eq!(
            table.write_map(id, false, 1000, false, "0 1000 1\n"),
            Err(-errno::EPERM),
            "written once"
        );
    }

    #[test]
    fn a_gid_map_needs_setgroups_deny_first_and_deny_is_final() {
        let mut table = Table::new();
        let id = table.create(0, 1000).unwrap();
        assert_eq!(
            table.write_map(id, true, 1000, false, "0 1000 1\n"),
            Err(-errno::EPERM)
        );
        assert_eq!(table.write_setgroups(id, "maybe\n"), Err(-errno::EINVAL));
        assert_eq!(table.write_setgroups(id, "deny\n"), Ok(()));
        assert_eq!(table.write_map(id, true, 1000, false, "0 1000 1\n"), Ok(()));
        assert_eq!(
            table.write_setgroups(id, "allow\n"),
            Err(-errno::EPERM),
            "after the gid map"
        );
    }

    #[test]
    fn a_privileged_writer_may_map_any_extent() {
        let mut table = Table::new();
        let id = table.create(0, 0).unwrap();
        assert_eq!(table.write_map(id, false, 0, true, "0 5000 100\n"), Ok(()));
        assert_eq!(
            table.write_map(0, false, 0, true, "0 0 1\n"),
            Err(-errno::EPERM),
            "the initial namespace has no map"
        );
    }
}
