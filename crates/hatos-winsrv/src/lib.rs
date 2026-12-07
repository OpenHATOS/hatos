#![forbid(unsafe_code)]
#![doc = "Userspace Win32 server daemon for handles, synchronization objects, and registry state."]

pub mod objects;
pub mod protocol;
pub mod registry;
pub mod server;

pub use objects::ServerState;
pub use protocol::{RegHive, RegValue, Request, Response, WaitStatus, WinHandle};
pub use registry::RegistryStore;
pub use server::{WinSrvClient, serve_listener, serve_unix};

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::thread;

    #[test]
    fn event_and_dup_close() {
        let state = ServerState::new();

        // Auto-reset event
        let Response::Handle { handle: ev, .. } = state.handle_request(Request::CreateEvent {
            manual_reset: false,
            initial_state: false,
            name: Some("Global\\MyEv".to_string()),
        }) else {
            panic!("expected Handle");
        };

        // Timeout when unsignaled
        assert_eq!(
            state.handle_request(Request::WaitSingle {
                handle: ev,
                tid: 1,
                timeout_ms: 5,
            }),
            Response::Wait(WaitStatus::Timeout, 0)
        );

        // Duplicate handle shares object
        let Response::Handle { handle: ev_dup, .. } =
            state.handle_request(Request::DuplicateHandle { handle: ev })
        else {
            panic!("expected dup handle");
        };
        assert_eq!(
            state.handle_request(Request::SetEvent { handle: ev_dup }),
            Response::Bool(true)
        );
        assert_eq!(
            state.handle_request(Request::WaitSingle {
                handle: ev,
                tid: 1,
                timeout_ms: 100,
            }),
            Response::Wait(WaitStatus::Signaled, 0)
        );
        // Auto-reset consumed it:
        assert_eq!(
            state.handle_request(Request::WaitSingle {
                handle: ev,
                tid: 1,
                timeout_ms: 0,
            }),
            Response::Wait(WaitStatus::Timeout, 0)
        );
    }

    #[test]
    fn mutex_and_semaphore() {
        let state = ServerState::new();
        // Mutex ownership + release
        let Response::Handle { handle: mtx, .. } = state.handle_request(Request::CreateMutex {
            initial_owner: true,
            tid: 10,
            name: None,
        }) else {
            panic!("expected mutex handle");
        };
        assert_eq!(
            state.handle_request(Request::WaitSingle {
                handle: mtx,
                tid: 20,
                timeout_ms: 5,
            }),
            Response::Wait(WaitStatus::Timeout, 0)
        );
        assert_eq!(
            state.handle_request(Request::ReleaseMutex {
                handle: mtx,
                tid: 10,
            }),
            Response::Bool(true)
        );
        assert_eq!(
            state.handle_request(Request::WaitSingle {
                handle: mtx,
                tid: 20,
                timeout_ms: 5,
            }),
            Response::Wait(WaitStatus::Signaled, 0)
        );

        // Semaphore count & bounds
        let Response::Handle { handle: sem, .. } = state.handle_request(Request::CreateSemaphore {
            initial_count: 1,
            max_count: 2,
            name: None,
        }) else {
            panic!("expected sem handle");
        };
        assert_eq!(
            state.handle_request(Request::WaitSingle {
                handle: sem,
                tid: 1,
                timeout_ms: 0,
            }),
            Response::Wait(WaitStatus::Signaled, 0)
        );
        assert_eq!(
            state.handle_request(Request::ReleaseSemaphore {
                handle: sem,
                release_count: 2,
            }),
            Response::PrevCount(0)
        );
        assert!(matches!(
            state.handle_request(Request::ReleaseSemaphore {
                handle: sem,
                release_count: 1,
            }),
            Response::Error(_)
        ));
    }

    #[test]
    fn registry_crud_and_unix_ipc_roundtrip() {
        let dir = std::env::temp_dir();
        let sock_path = dir.join(format!("hatos-winsrv-test-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock_path);

        let listener = UnixListener::bind(&sock_path).expect("bind unix socket");
        let state = ServerState::new();
        thread::spawn(move || {
            let _ = serve_listener(&listener, &state);
        });

        let client = WinSrvClient::connect(&sock_path).expect("connect to server");
        assert_eq!(client.call(Request::Ping).unwrap(), Response::Pong);

        let Response::Handle { handle: key, .. } = client
            .call(Request::RegOpenKey {
                root: RegHive::CurrentUser as u64,
                subkey: "Software\\HatosTest".to_string(),
                create: true,
            })
            .unwrap()
        else {
            panic!("expected reg key handle");
        };

        assert_eq!(
            client
                .call(Request::RegSetValue {
                    key,
                    name: "Answer".to_string(),
                    value: RegValue::Dword(42),
                })
                .unwrap(),
            Response::Bool(true)
        );
        assert_eq!(
            client
                .call(Request::RegQueryValue {
                    key,
                    name: "Answer".to_string(),
                })
                .unwrap(),
            Response::RegValue(RegValue::Dword(42))
        );
        assert_eq!(
            client
                .call(Request::RegEnumValue { key, index: 0 })
                .unwrap(),
            Response::RegEnumName("Answer".to_string())
        );

        let _ = std::fs::remove_file(&sock_path);
    }

    #[test]
    fn protocol_codec_roundtrip_all_variants() {
        use protocol::{decode_request, decode_response, encode_request, encode_response};

        let requests = vec![
            Request::Ping,
            Request::CreateEvent {
                manual_reset: true,
                initial_state: false,
                name: Some("Ev".into()),
            },
            Request::SetEvent { handle: 1 },
            Request::ResetEvent { handle: 2 },
            Request::CreateMutex {
                initial_owner: true,
                tid: 9,
                name: None,
            },
            Request::ReleaseMutex { handle: 3, tid: 9 },
            Request::CreateSemaphore {
                initial_count: 1,
                max_count: 5,
                name: Some("Sem".into()),
            },
            Request::ReleaseSemaphore {
                handle: 4,
                release_count: 2,
            },
            Request::WaitSingle {
                handle: 5,
                tid: 1,
                timeout_ms: 10,
            },
            Request::WaitMultiple {
                handles: vec![1, 2],
                wait_all: true,
                tid: 1,
                timeout_ms: 20,
            },
            Request::DuplicateHandle { handle: 6 },
            Request::CloseHandle { handle: 7 },
            Request::RegOpenKey {
                root: 0x8000_0002,
                subkey: "SOFTWARE".into(),
                create: true,
            },
            Request::RegQueryValue {
                key: 8,
                name: "V".into(),
            },
            Request::RegSetValue {
                key: 8,
                name: "V".into(),
                value: RegValue::MultiSz(vec!["a".into(), "b".into()]),
            },
            Request::RegSetValue {
                key: 8,
                name: "B".into(),
                value: RegValue::Binary(vec![1, 2, 3]),
            },
            Request::RegSetValue {
                key: 8,
                name: "E".into(),
                value: RegValue::ExpandSz("%OS%".into()),
            },
            Request::RegSetValue {
                key: 8,
                name: "Q".into(),
                value: RegValue::Qword(0xDEAD_BEEF),
            },
            Request::RegDeleteValue {
                key: 8,
                name: "V".into(),
            },
            Request::RegEnumKey { key: 8, index: 0 },
            Request::RegEnumValue { key: 8, index: 1 },
        ];
        for req in requests {
            let bytes = encode_request(&req);
            assert_eq!(decode_request(&bytes).unwrap(), req);
        }
        assert!(decode_request(&[]).is_err());
        assert!(decode_request(&[255]).is_err());

        let responses = vec![
            Response::Pong,
            Response::Handle {
                handle: 0x100,
                already_existed: true,
            },
            Response::Bool(true),
            Response::PrevCount(3),
            Response::Wait(WaitStatus::Abandoned, 1),
            Response::RegValue(RegValue::Sz("hi".into())),
            Response::RegEnumName("sub".into()),
            Response::Error(2),
        ];
        for resp in responses {
            let bytes = encode_response(&resp);
            assert_eq!(decode_response(&bytes).unwrap(), resp);
        }
        assert!(decode_response(&[255]).is_err());
    }

    #[test]
    fn wait_multiple_reset_event_and_reg_delete_enum() {
        let state = ServerState::new();
        let Response::Handle { handle: e1, .. } = state.handle_request(Request::CreateEvent {
            manual_reset: true,
            initial_state: true,
            name: None,
        }) else {
            panic!();
        };
        let Response::Handle { handle: e2, .. } = state.handle_request(Request::CreateEvent {
            manual_reset: true,
            initial_state: false,
            name: None,
        }) else {
            panic!();
        };

        // WaitAny succeeds immediately on e1 (index 0)
        assert_eq!(
            state.handle_request(Request::WaitMultiple {
                handles: vec![e1, e2],
                wait_all: false,
                tid: 1,
                timeout_ms: 0,
            }),
            Response::Wait(WaitStatus::Signaled, 0)
        );
        // WaitAll times out while e2 is unsignaled
        assert_eq!(
            state.handle_request(Request::WaitMultiple {
                handles: vec![e1, e2],
                wait_all: true,
                tid: 1,
                timeout_ms: 2,
            }),
            Response::Wait(WaitStatus::Timeout, 0)
        );
        // Signal e2 -> WaitAll succeeds
        assert_eq!(
            state.handle_request(Request::SetEvent { handle: e2 }),
            Response::Bool(true)
        );
        assert_eq!(
            state.handle_request(Request::WaitMultiple {
                handles: vec![e1, e2],
                wait_all: true,
                tid: 1,
                timeout_ms: 0,
            }),
            Response::Wait(WaitStatus::Signaled, 0)
        );
        assert_eq!(
            state.handle_request(Request::ResetEvent { handle: e1 }),
            Response::Bool(true)
        );
        assert_eq!(
            state.handle_request(Request::CloseHandle { handle: e1 }),
            Response::Bool(true)
        );
        assert_eq!(
            state.handle_request(Request::CloseHandle { handle: e2 }),
            Response::Bool(true)
        );
        assert!(matches!(
            state.handle_request(Request::CloseHandle { handle: e1 }),
            Response::Error(_)
        ));

        // Registry enum key + delete value
        let Response::Handle { handle: hk, .. } = state.handle_request(Request::RegOpenKey {
            root: RegHive::LocalMachine as u64,
            subkey: "SOFTWARE\\Microsoft".into(),
            create: false,
        }) else {
            panic!();
        };
        assert_eq!(
            state.handle_request(Request::RegEnumKey { key: hk, index: 0 }),
            Response::RegEnumName("Windows NT".into())
        );
        let Response::Handle { handle: wk, .. } = state.handle_request(Request::RegOpenKey {
            root: hk,
            subkey: "TempKey".into(),
            create: true,
        }) else {
            panic!();
        };
        let _ = state.handle_request(Request::RegSetValue {
            key: wk,
            name: "Tmp".into(),
            value: RegValue::Qword(99),
        });
        assert_eq!(
            state.handle_request(Request::RegDeleteValue {
                key: wk,
                name: "Tmp".into(),
            }),
            Response::Bool(true)
        );
    }
}
