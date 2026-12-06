use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::protocol::{RegHive, RegValue, Request, Response, WaitStatus, WinHandle};
use crate::registry::RegistryStore;

const ERROR_INVALID_HANDLE: u32 = 6;
const ERROR_NOT_OWNER: u32 = 288;
const ERROR_TOO_MANY_POSTS: u32 = 298;
const ERROR_INVALID_PARAMETER: u32 = 87;

/// Kernel object stored behind a `WinHandle`.
#[derive(Debug)]
enum KernelObject {
    Event {
        manual_reset: bool,
        signaled: bool,
    },
    Mutex {
        owner_tid: Option<u32>,
        recursion: u32,
        abandoned: bool,
    },
    Semaphore {
        count: i32,
        max_count: i32,
    },
    RegKey {
        path: String,
    },
}

#[derive(Debug)]
struct InnerState {
    next_handle: WinHandle,
    /// Maps `WinHandle` -> `Arc<ObjectSlot>` so `DuplicateHandle` shares the same underlying object.
    handles: HashMap<WinHandle, u64>,
    next_obj_id: u64,
    objects: HashMap<u64, ObjectEntry>,
    named_objects: HashMap<String, u64>,
    registry: RegistryStore,
}

#[derive(Debug)]
struct ObjectEntry {
    ref_count: usize,
    kind: KernelObject,
}

/// Thread-safe Win32 server state (usable both in-process and behind `UnixListener`).
#[derive(Debug, Clone)]
pub struct ServerState {
    inner: Arc<(Mutex<InnerState>, Condvar)>,
}

impl Default for ServerState {
    fn default() -> Self {
        Self::new()
    }
}

impl ServerState {
    /// Create a fresh [`ServerState`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new((
                Mutex::new(InnerState {
                    next_handle: 0x100,
                    handles: HashMap::new(),
                    next_obj_id: 1,
                    objects: HashMap::new(),
                    named_objects: HashMap::new(),
                    registry: RegistryStore::new(),
                }),
                Condvar::new(),
            )),
        }
    }

    /// Dispatch a single [`Request`] and return a [`Response`].
    #[must_use]
    pub fn handle_request(&self, req: Request) -> Response {
        match req {
            Request::Ping => Response::Pong,
            Request::CreateEvent {
                manual_reset,
                initial_state,
                name,
            } => self.create_event(manual_reset, initial_state, name),
            Request::SetEvent { handle } => self.set_event(handle, true),
            Request::ResetEvent { handle } => self.set_event(handle, false),
            Request::CreateMutex {
                initial_owner,
                tid,
                name,
            } => self.create_mutex(initial_owner, tid, name),
            Request::ReleaseMutex { handle, tid } => self.release_mutex(handle, tid),
            Request::CreateSemaphore {
                initial_count,
                max_count,
                name,
            } => self.create_semaphore(initial_count, max_count, name),
            Request::ReleaseSemaphore {
                handle,
                release_count,
            } => self.release_semaphore(handle, release_count),
            Request::WaitSingle {
                handle,
                tid,
                timeout_ms,
            } => self.wait_single(handle, tid, timeout_ms),
            Request::WaitMultiple {
                handles,
                wait_all,
                tid,
                timeout_ms,
            } => self.wait_multiple(&handles, wait_all, tid, timeout_ms),
            Request::DuplicateHandle { handle } => self.duplicate_handle(handle),
            Request::CloseHandle { handle } => self.close_handle(handle),
            Request::RegOpenKey {
                root,
                subkey,
                create,
            } => self.reg_open_key(root, &subkey, create),
            Request::RegQueryValue { key, name } => self.reg_query_value(key, &name),
            Request::RegSetValue { key, name, value } => self.reg_set_value(key, &name, value),
            Request::RegDeleteValue { key, name } => self.reg_delete_value(key, &name),
            Request::RegEnumKey { key, index } => self.reg_enum_key(key, index),
            Request::RegEnumValue { key, index } => self.reg_enum_value(key, index),
        }
    }

    fn alloc_object(
        state: &mut InnerState,
        kind: KernelObject,
        name: Option<String>,
    ) -> (WinHandle, bool) {
        if let Some(ref obj_name) = name
            && let Some(&existing_id) = state.named_objects.get(obj_name)
            && let Some(entry) = state.objects.get_mut(&existing_id)
        {
            entry.ref_count += 1;
            let h = state.next_handle;
            state.next_handle += 4;
            state.handles.insert(h, existing_id);
            return (h, true);
        }
        let obj_id = state.next_obj_id;
        state.next_obj_id += 1;
        state
            .objects
            .insert(obj_id, ObjectEntry { ref_count: 1, kind });
        if let Some(obj_name) = name {
            state.named_objects.insert(obj_name, obj_id);
        }
        let h = state.next_handle;
        state.next_handle += 4;
        state.handles.insert(h, obj_id);
        (h, false)
    }

    fn create_event(
        &self,
        manual_reset: bool,
        initial_state: bool,
        name: Option<String>,
    ) -> Response {
        let mut st = self.inner.0.lock().expect("winsrv lock poisoned");
        let (handle, already_existed) = Self::alloc_object(
            &mut st,
            KernelObject::Event {
                manual_reset,
                signaled: initial_state,
            },
            name,
        );
        Response::Handle {
            handle,
            already_existed,
        }
    }

    fn set_event(&self, handle: WinHandle, signaled: bool) -> Response {
        let mut st = self.inner.0.lock().expect("winsrv lock poisoned");
        let Some(&obj_id) = st.handles.get(&handle) else {
            return Response::Error(ERROR_INVALID_HANDLE);
        };
        let Some(entry) = st.objects.get_mut(&obj_id) else {
            return Response::Error(ERROR_INVALID_HANDLE);
        };
        match &mut entry.kind {
            KernelObject::Event { signaled: s, .. } => {
                *s = signaled;
                if signaled {
                    self.inner.1.notify_all();
                }
                Response::Bool(true)
            }
            _ => Response::Error(ERROR_INVALID_HANDLE),
        }
    }

    fn create_mutex(&self, initial_owner: bool, tid: u32, name: Option<String>) -> Response {
        let mut st = self.inner.0.lock().expect("winsrv lock poisoned");
        let kind = KernelObject::Mutex {
            owner_tid: if initial_owner { Some(tid) } else { None },
            recursion: u32::from(initial_owner),
            abandoned: false,
        };
        let (handle, already_existed) = Self::alloc_object(&mut st, kind, name);
        Response::Handle {
            handle,
            already_existed,
        }
    }

    fn release_mutex(&self, handle: WinHandle, tid: u32) -> Response {
        let mut st = self.inner.0.lock().expect("winsrv lock poisoned");
        let Some(&obj_id) = st.handles.get(&handle) else {
            return Response::Error(ERROR_INVALID_HANDLE);
        };
        let Some(entry) = st.objects.get_mut(&obj_id) else {
            return Response::Error(ERROR_INVALID_HANDLE);
        };
        match &mut entry.kind {
            KernelObject::Mutex {
                owner_tid,
                recursion,
                ..
            } => {
                if *owner_tid != Some(tid) {
                    return Response::Error(ERROR_NOT_OWNER);
                }
                *recursion = recursion.saturating_sub(1);
                if *recursion == 0 {
                    *owner_tid = None;
                    self.inner.1.notify_all();
                }
                Response::Bool(true)
            }
            _ => Response::Error(ERROR_INVALID_HANDLE),
        }
    }

    fn create_semaphore(
        &self,
        initial_count: i32,
        max_count: i32,
        name: Option<String>,
    ) -> Response {
        if max_count <= 0 || initial_count < 0 || initial_count > max_count {
            return Response::Error(ERROR_INVALID_PARAMETER);
        }
        let mut st = self.inner.0.lock().expect("winsrv lock poisoned");
        let (handle, already_existed) = Self::alloc_object(
            &mut st,
            KernelObject::Semaphore {
                count: initial_count,
                max_count,
            },
            name,
        );
        Response::Handle {
            handle,
            already_existed,
        }
    }

    fn release_semaphore(&self, handle: WinHandle, release_count: i32) -> Response {
        if release_count <= 0 {
            return Response::Error(ERROR_INVALID_PARAMETER);
        }
        let mut st = self.inner.0.lock().expect("winsrv lock poisoned");
        let Some(&obj_id) = st.handles.get(&handle) else {
            return Response::Error(ERROR_INVALID_HANDLE);
        };
        let Some(entry) = st.objects.get_mut(&obj_id) else {
            return Response::Error(ERROR_INVALID_HANDLE);
        };
        match &mut entry.kind {
            KernelObject::Semaphore { count, max_count } => {
                let prev = *count;
                let Some(next) = prev.checked_add(release_count) else {
                    return Response::Error(ERROR_TOO_MANY_POSTS);
                };
                if next > *max_count {
                    return Response::Error(ERROR_TOO_MANY_POSTS);
                }
                *count = next;
                self.inner.1.notify_all();
                Response::PrevCount(prev)
            }
            _ => Response::Error(ERROR_INVALID_HANDLE),
        }
    }

    fn wait_single(&self, handle: WinHandle, tid: u32, timeout_ms: u32) -> Response {
        self.wait_multiple(&[handle], false, tid, timeout_ms)
    }

    fn wait_multiple(
        &self,
        handles: &[WinHandle],
        wait_all: bool,
        tid: u32,
        timeout_ms: u32,
    ) -> Response {
        if handles.is_empty() || handles.len() > 64 {
            return Response::Wait(WaitStatus::Failed, 0);
        }
        let deadline = if timeout_ms == u32::MAX {
            None
        } else {
            Some(Instant::now() + Duration::from_millis(u64::from(timeout_ms)))
        };

        let mut st = self.inner.0.lock().expect("winsrv lock poisoned");
        loop {
            let mut obj_ids = Vec::with_capacity(handles.len());
            for &h in handles {
                let Some(&id) = st.handles.get(&h) else {
                    return Response::Wait(WaitStatus::Failed, 0);
                };
                obj_ids.push(id);
            }

            if wait_all {
                let all_ready = obj_ids.iter().all(|id| is_signaled(&st.objects, *id, tid));
                if all_ready {
                    let mut any_abandoned = false;
                    for id in obj_ids {
                        if acquire_object(&mut st.objects, id, tid) {
                            any_abandoned = true;
                        }
                    }
                    let status = if any_abandoned {
                        WaitStatus::Abandoned
                    } else {
                        WaitStatus::Signaled
                    };
                    return Response::Wait(status, 0);
                }
            } else {
                for (idx, id) in obj_ids.into_iter().enumerate() {
                    if is_signaled(&st.objects, id, tid) {
                        let abandoned = acquire_object(&mut st.objects, id, tid);
                        let status = if abandoned {
                            WaitStatus::Abandoned
                        } else {
                            WaitStatus::Signaled
                        };
                        return Response::Wait(status, u32::try_from(idx).unwrap_or(0));
                    }
                }
            }

            if let Some(dl) = deadline {
                let now = Instant::now();
                if now >= dl {
                    return Response::Wait(WaitStatus::Timeout, 0);
                }
                let (guard, _wait_res) = self
                    .inner
                    .1
                    .wait_timeout(st, dl.saturating_duration_since(now))
                    .expect("winsrv lock poisoned");
                st = guard;
            } else {
                st = self.inner.1.wait(st).expect("winsrv lock poisoned");
            }
        }
    }

    fn duplicate_handle(&self, handle: WinHandle) -> Response {
        let mut st = self.inner.0.lock().expect("winsrv lock poisoned");
        let Some(&obj_id) = st.handles.get(&handle) else {
            return Response::Error(ERROR_INVALID_HANDLE);
        };
        if let Some(entry) = st.objects.get_mut(&obj_id) {
            entry.ref_count += 1;
            let new_h = st.next_handle;
            st.next_handle += 4;
            st.handles.insert(new_h, obj_id);
            Response::Handle {
                handle: new_h,
                already_existed: false,
            }
        } else {
            Response::Error(ERROR_INVALID_HANDLE)
        }
    }

    fn close_handle(&self, handle: WinHandle) -> Response {
        let mut st = self.inner.0.lock().expect("winsrv lock poisoned");
        let Some(obj_id) = st.handles.remove(&handle) else {
            return Response::Error(ERROR_INVALID_HANDLE);
        };
        if let Some(entry) = st.objects.get_mut(&obj_id) {
            entry.ref_count = entry.ref_count.saturating_sub(1);
            if entry.ref_count == 0 {
                st.objects.remove(&obj_id);
                st.named_objects.retain(|_, v| *v != obj_id);
            }
        }
        Response::Bool(true)
    }

    fn resolve_reg_path(st: &InnerState, root: WinHandle, subkey: &str) -> Result<String, u32> {
        let base = if let Some(hive) = RegHive::from_hkey(root) {
            hive.name().to_string()
        } else if let Some(&obj_id) = st.handles.get(&root)
            && let Some(entry) = st.objects.get(&obj_id)
            && let KernelObject::RegKey { ref path } = entry.kind
        {
            path.clone()
        } else {
            return Err(ERROR_INVALID_HANDLE);
        };
        if subkey.is_empty() {
            Ok(base)
        } else {
            Ok(format!("{base}\\{subkey}"))
        }
    }

    fn reg_open_key(&self, root: WinHandle, subkey: &str, create: bool) -> Response {
        let mut st = self.inner.0.lock().expect("winsrv lock poisoned");
        let full = match Self::resolve_reg_path(&st, root, subkey) {
            Ok(p) => p,
            Err(e) => return Response::Error(e),
        };
        match st.registry.open_key(&full, create) {
            Ok(canonical) => {
                let (handle, _) =
                    Self::alloc_object(&mut st, KernelObject::RegKey { path: canonical }, None);
                Response::Handle {
                    handle,
                    already_existed: false,
                }
            }
            Err(e) => Response::Error(e),
        }
    }

    fn reg_query_value(&self, key: WinHandle, name: &str) -> Response {
        let st = self.inner.0.lock().expect("winsrv lock poisoned");
        let full = match Self::resolve_reg_path(&st, key, "") {
            Ok(p) => p,
            Err(e) => return Response::Error(e),
        };
        match st.registry.query_value(&full, name) {
            Ok(val) => Response::RegValue(val),
            Err(e) => Response::Error(e),
        }
    }

    fn reg_set_value(&self, key: WinHandle, name: &str, value: RegValue) -> Response {
        let mut st = self.inner.0.lock().expect("winsrv lock poisoned");
        let full = match Self::resolve_reg_path(&st, key, "") {
            Ok(p) => p,
            Err(e) => return Response::Error(e),
        };
        match st.registry.set_value(&full, name, value) {
            Ok(()) => Response::Bool(true),
            Err(e) => Response::Error(e),
        }
    }

    fn reg_delete_value(&self, key: WinHandle, name: &str) -> Response {
        let mut st = self.inner.0.lock().expect("winsrv lock poisoned");
        let full = match Self::resolve_reg_path(&st, key, "") {
            Ok(p) => p,
            Err(e) => return Response::Error(e),
        };
        match st.registry.delete_value(&full, name) {
            Ok(()) => Response::Bool(true),
            Err(e) => Response::Error(e),
        }
    }

    fn reg_enum_key(&self, key: WinHandle, index: u32) -> Response {
        let st = self.inner.0.lock().expect("winsrv lock poisoned");
        let full = match Self::resolve_reg_path(&st, key, "") {
            Ok(p) => p,
            Err(e) => return Response::Error(e),
        };
        match st.registry.enum_key(&full, index) {
            Ok(name) => Response::RegEnumName(name),
            Err(e) => Response::Error(e),
        }
    }

    fn reg_enum_value(&self, key: WinHandle, index: u32) -> Response {
        let st = self.inner.0.lock().expect("winsrv lock poisoned");
        let full = match Self::resolve_reg_path(&st, key, "") {
            Ok(p) => p,
            Err(e) => return Response::Error(e),
        };
        match st.registry.enum_value(&full, index) {
            Ok(name) => Response::RegEnumName(name),
            Err(e) => Response::Error(e),
        }
    }
}

fn is_signaled(objects: &HashMap<u64, ObjectEntry>, id: u64, tid: u32) -> bool {
    let Some(entry) = objects.get(&id) else {
        return false;
    };
    match &entry.kind {
        KernelObject::Event { signaled, .. } => *signaled,
        KernelObject::Mutex { owner_tid, .. } => owner_tid.is_none() || *owner_tid == Some(tid),
        KernelObject::Semaphore { count, .. } => *count > 0,
        KernelObject::RegKey { .. } => true,
    }
}

/// Consume/acquire a signaled object and return `true` if a mutex was abandoned.
fn acquire_object(objects: &mut HashMap<u64, ObjectEntry>, id: u64, tid: u32) -> bool {
    let Some(entry) = objects.get_mut(&id) else {
        return false;
    };
    match &mut entry.kind {
        KernelObject::Event {
            manual_reset,
            signaled,
        } => {
            if !*manual_reset {
                *signaled = false;
            }
            false
        }
        KernelObject::Mutex {
            owner_tid,
            recursion,
            abandoned,
        } => {
            let was_abandoned = *abandoned;
            *abandoned = false;
            if *owner_tid == Some(tid) {
                *recursion += 1;
            } else {
                *owner_tid = Some(tid);
                *recursion = 1;
            }
            was_abandoned
        }
        KernelObject::Semaphore { count, .. } => {
            *count = (*count - 1).max(0);
            false
        }
        KernelObject::RegKey { .. } => false,
    }
}
