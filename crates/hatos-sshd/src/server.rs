//! Public-key-only SSH server. Forwarding and subsystems remain disabled.
use crate::{process, pty};
use hatos_russh::{
    Channel, ChannelId,
    keys::PublicKey,
    server::{self, Msg, PublicKeyOffer, Session, VerifiedPublicKey},
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
struct Context {
    channel: Option<Channel<Msg>>,
    size: Option<(pty::Size, String)>,
    master: Option<pty::Master>,
    task: Option<tokio::task::AbortHandle>,
}
impl Drop for Context {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}
#[derive(Clone)]
struct Server {
    authorized: Arc<Vec<PublicKey>>,
    shell: PathBuf,
}
impl server::Server for Server {
    type Handler = Connection;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Connection {
        Connection {
            authorized: self.authorized.clone(),
            shell: self.shell.clone(),
            authenticated: false,
            channels: HashMap::new(),
        }
    }
    fn handle_session_error(&mut self, error: <Connection as server::Handler>::Error) {
        eprintln!("SSH session: {error}");
    }
}
struct Connection {
    authorized: Arc<Vec<PublicKey>>,
    shell: PathBuf,
    authenticated: bool,
    channels: HashMap<ChannelId, Context>,
}
fn session_open_reply(
    authenticated: bool,
    channel_count: usize,
) -> Result<(), hatos_russh::ChannelOpenFailure> {
    if !authenticated || channel_count >= 8 {
        Err(hatos_russh::ChannelOpenFailure::AdministrativelyProhibited)
    } else {
        Ok(())
    }
}
impl Connection {
    fn allowed(&self, user: &str, key: &PublicKey) -> bool {
        user == "hatos"
            && self
                .authorized
                .iter()
                .any(|allowed| allowed.key_data() == key.key_data())
    }
    fn admit_session(
        &mut self,
        register: impl FnOnce(&mut Self),
    ) -> Result<(), hatos_russh::ChannelOpenFailure> {
        session_open_reply(self.authenticated, self.channels.len())?;
        register(self);
        Ok(())
    }
    fn start(
        &mut self,
        id: ChannelId,
        command: Option<String>,
        session: &mut Session,
    ) -> Result<(), hatos_russh::Error> {
        let Some(context) = self.channels.get_mut(&id) else {
            session.channel_failure(id)?;
            return Ok(());
        };
        let Some(channel) = context.channel.take() else {
            session.channel_failure(id)?;
            return Ok(());
        };
        let terminal = if let Some((size, term)) = &context.size {
            match pty::open(*size) {
                Ok((master, slave)) => {
                    context.master = Some(master.clone());
                    Some((master, slave, term.clone()))
                }
                Err(error) => {
                    eprintln!("SSH PTY: {error}");
                    session.channel_failure(id)?;
                    return Ok(());
                }
            }
        } else {
            None
        };
        session.channel_success(id)?;
        let handle = session.handle();
        let shell = self.shell.clone();
        let task = tokio::spawn(async move {
            if let Err(error) =
                process::run(channel, handle.clone(), command, terminal, &shell).await
            {
                let _ = handle
                    .extended_data(id, 1, format!("{error}\n").into_bytes())
                    .await;
                process::finish(&handle, id, 1).await;
            }
        });
        context.task = Some(task.abort_handle());
        Ok(())
    }
}
#[expect(
    clippy::unused_async_trait_impl,
    reason = "russh handler callbacks use async signatures even for synchronous decisions"
)]
impl server::Handler for Connection {
    type Error = hatos_russh::Error;
    async fn auth_publickey_offered(
        &mut self,
        user: &str,
        key: PublicKeyOffer<'_>,
    ) -> Result<server::Auth, Self::Error> {
        Ok(if self.allowed(user, key.public_key) {
            server::Auth::Accept
        } else {
            server::Auth::reject()
        })
    }
    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<server::Auth, Self::Error> {
        self.authenticated = self.allowed(user, key.public_key);
        Ok(if self.authenticated {
            server::Auth::Accept
        } else {
            server::Auth::reject()
        })
    }
    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        let result = self.admit_session(|connection| {
            connection.channels.insert(
                channel.id(),
                Context {
                    channel: Some(channel),
                    size: None,
                    master: None,
                    task: None,
                },
            );
        });
        match result {
            Ok(()) => reply.accept().await,
            Err(reason) => reply.reject(reason).await,
        }
        Ok(())
    }
    async fn channel_close(
        &mut self,
        channel: ChannelId,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.remove(&channel);
        Ok(())
    }
    async fn pty_request(
        &mut self,
        channel: ChannelId,
        term: &str,
        columns: u32,
        rows: u32,
        _: u32,
        _: u32,
        _: &[(hatos_russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(context) = self.channels.get_mut(&channel)
            && context.channel.is_some()
            && term.len() <= 128
            && !term.contains('\0')
        {
            context.size = Some((pty::Size::new(columns, rows), term.into()));
            session.channel_success(channel)?;
        } else {
            session.channel_failure(channel)?;
        }
        Ok(())
    }
    async fn window_change_request(
        &mut self,
        channel: ChannelId,
        columns: u32,
        rows: u32,
        _: u32,
        _: u32,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        if let Some(master) = self
            .channels
            .get(&channel)
            .and_then(|context| context.master.as_ref())
        {
            let _ = pty::resize(master, pty::Size::new(columns, rows));
        }
        Ok(())
    }
    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        _: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(channel)?;
        Ok(())
    }
    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.start(channel, None, session)
    }
    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if data.len() > 4096 {
            session.channel_failure(channel)?;
            return Ok(());
        }
        let Ok(command) = std::str::from_utf8(data) else {
            session.channel_failure(channel)?;
            return Ok(());
        };
        self.start(channel, Some(command.into()), session)
    }
}
pub(crate) fn load_authorized_keys(
    path: &std::path::Path,
) -> std::io::Result<Vec<hatos_russh::keys::PublicKey>> {
    let authorized = crate::keys::authorized(path)?;
    if authorized.is_empty() {
        return Err(std::io::Error::other("no authorized SSH keys"));
    }
    Ok(authorized)
}
pub(crate) fn server_config(host: hatos_russh::keys::PrivateKey) -> server::Config {
    server::Config {
        methods: [hatos_russh::MethodKind::PublicKey].as_slice().into(),
        max_auth_attempts: 5,
        keys: vec![host],
        inactivity_timeout: Some(Duration::from_secs(3600)),
        auth_rejection_time: Duration::from_millis(500),
        auth_rejection_time_initial: Some(Duration::ZERO),
        preferred: hatos_russh::Preferred {
            kex: vec![hatos_russh::kex::CURVE25519].into(),
            ..hatos_russh::Preferred::default()
        },
        ..server::Config::default()
    }
}
pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let credentials =
        crate::keys::credential_directory(Path::new("/etc/local/ssh"), Path::new("/etc/ssh"))?;
    eprintln!("SSH credentials: {}", credentials.display());
    let authorized = Arc::new(load_authorized_keys(&credentials.join("authorized_keys"))?);
    let host = hatos_russh::keys::load_secret_key(credentials.join("host_key"), None)?;
    let config = server_config(host);
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", 22)).await?;
    eprintln!("SSH READY: 0.0.0.0:22 user=hatos public-key-only");
    hatos_service::ready()?;
    serve(
        listener,
        Arc::new(config),
        authorized,
        PathBuf::from("/bin/brush"),
    )
    .await?;
    Ok(())
}

pub(crate) async fn serve(
    listener: tokio::net::TcpListener,
    config: Arc<server::Config>,
    authorized: Arc<Vec<PublicKey>>,
    shell: PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    use hatos_russh::server::Server as _;
    Server { authorized, shell }
        .run_on_socket(config, &listener)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_configured_user_and_key_are_authorized() -> Result<(), Box<dyn std::error::Error>> {
        let trusted = hatos_russh::keys::PrivateKey::random(
            &mut rand::rng(),
            hatos_russh::keys::Algorithm::Ed25519,
        )?;
        let other = hatos_russh::keys::PrivateKey::random(
            &mut rand::rng(),
            hatos_russh::keys::Algorithm::Ed25519,
        )?;
        let connection = Connection {
            authorized: Arc::new(vec![trusted.public_key().clone()]),
            shell: PathBuf::from("/bin/brush"),
            authenticated: false,
            channels: HashMap::new(),
        };
        assert!(connection.allowed("hatos", trusted.public_key()));
        assert!(!connection.allowed("root", trusted.public_key()));
        assert!(!connection.allowed("hatos", other.public_key()));
        assert!(!connection.authenticated);
        Ok(())
    }
    use crate::testing::{self, Error, TestServer};
    use std::time::Duration;
    mod positive {
        use super::*;
        #[tokio::test]
        async fn authorized_key_runs_exec_and_returns_output_and_status() -> Result<(), Error> {
            tokio::time::timeout(Duration::from_secs(3), async {
                let key = testing::key()?;
                let server = TestServer::start(&[key.public_key().clone()]).await?;
                let client = server.authenticated(&key).await?;
                let channel = client.channel_open_session().await?;
                channel.exec(true, "echo hi").await?;
                let (out, err, status) = testing::output(channel).await;
                assert_eq!(out, b"hi\n");
                assert_eq!(err, b"");
                assert_eq!(status, Some(0));
                let channel = client.channel_open_session().await?;
                channel.exec(true, "exit 7").await?;
                let (out, err, status) = testing::output(channel).await;
                assert_eq!(out, b"");
                assert_eq!(err, b"");
                assert_eq!(status, Some(7));
                let channel = client.channel_open_session().await?;
                channel.exec(true, "echo err 1>&2").await?;
                let (out, err, status) = testing::output(channel).await;
                assert_eq!(out, b"");
                assert_eq!(err, b"err\n");
                assert_eq!(status, Some(0));
                Ok::<(), Error>(())
            })
            .await??;
            Ok(())
        }
        #[tokio::test]
        async fn pty_shell_session() -> Result<(), Error> {
            tokio::time::timeout(Duration::from_secs(3), async {
                let key = testing::key()?;
                let server = TestServer::start(&[key.public_key().clone()]).await?;
                assert!(server.shell_script.is_file());
                let client = server.authenticated(&key).await?;
                let mut channel = client.channel_open_session().await?;
                channel
                    .request_pty(true, "xterm", 80, 24, 0, 0, &[])
                    .await?;
                assert!(matches!(
                    channel.wait().await,
                    Some(hatos_russh::ChannelMsg::Success)
                ));
                channel.request_shell(true).await?;
                assert!(matches!(
                    channel.wait().await,
                    Some(hatos_russh::ChannelMsg::Success)
                ));
                channel.window_change(100, 30, 0, 0).await?;
                channel.data(&b"echo pty-ok\nexit\n"[..]).await?;
                let (out, _, status) = testing::output(channel).await;
                let out = String::from_utf8(out)?;
                assert!(
                    out.lines().any(
                        |line| line.trim().ends_with("pty-ok") && !line.contains("echo pty-ok")
                    ),
                    "PTY output: {out:?}"
                );
                assert_eq!(status, Some(0));
                Ok::<(), Error>(())
            })
            .await??;
            Ok(())
        }
    }
    mod robustness {
        use super::*;
        #[tokio::test]
        async fn signal_death_reports_status_255() -> Result<(), Error> {
            tokio::time::timeout(Duration::from_secs(3), async {
                let key = testing::key()?;
                let server = TestServer::start(&[key.public_key().clone()]).await?;
                let client = server.authenticated(&key).await?;
                let channel = client.channel_open_session().await?;
                channel.exec(true, "kill -9 $$").await?;
                let (out, err, status) = testing::output(channel).await;
                assert_eq!(out, b"");
                assert_eq!(err, b"");
                assert_eq!(status, Some(255));
                Ok::<(), Error>(())
            })
            .await??;
            Ok(())
        }
        #[tokio::test]
        async fn ten_megabytes_of_output_complete_without_deadlock() -> Result<(), Error> {
            tokio::time::timeout(Duration::from_secs(30), async {
                let key = testing::key()?;
                let server = TestServer::start(&[key.public_key().clone()]).await?;
                let client = server.authenticated(&key).await?;
                let channel = client.channel_open_session().await?;
                channel.exec(true, "head -c 10000000 /dev/zero").await?;
                let (out, err, status) = testing::output(channel).await;
                assert_eq!(out.len(), 10_000_000);
                assert!(out.iter().all(|byte| *byte == 0));
                assert_eq!(err, b"");
                assert_eq!(status, Some(0));
                Ok::<(), Error>(())
            })
            .await??;
            Ok(())
        }
        #[tokio::test]
        async fn large_binary_non_pty_stdin_pipe_completes_without_stall() -> Result<(), Error> {
            tokio::time::timeout(Duration::from_secs(30), async {
                let key = testing::key()?;
                let server = TestServer::start(&[key.public_key().clone()]).await?;
                let client = server.authenticated(&key).await?;
                let channel = client.channel_open_session().await?;
                channel.exec(true, "cat").await?;
                let payload: Vec<u8> = (0..262_144usize)
                    .map(|idx| u8::try_from((idx * 37 + 13) & 0xff).unwrap_or(0))
                    .collect();
                let writer = channel.make_writer();
                let write_task = tokio::spawn(async move {
                    use tokio::io::AsyncWriteExt;
                    let mut w = writer;
                    w.write_all(&payload).await?;
                    w.shutdown().await?;
                    Ok::<(), std::io::Error>(())
                });
                let (out, err, status) = testing::output(channel).await;
                write_task.await??;
                assert_eq!(out.len(), 262_144);
                let expected: Vec<u8> = (0..262_144usize)
                    .map(|idx| u8::try_from((idx * 37 + 13) & 0xff).unwrap_or(0))
                    .collect();
                assert_eq!(out, expected);
                assert_eq!(err, b"");
                assert_eq!(status, Some(0));
                Ok::<(), Error>(())
            })
            .await??;
            Ok(())
        }
        #[tokio::test]
        async fn multi_megabyte_stdin_pipe_to_file_completes_without_stall() -> Result<(), Error> {
            tokio::time::timeout(Duration::from_secs(30), async {
                const SIZE: usize = 3 * 1024 * 1024 + 17;
                let key = testing::key()?;
                let server = TestServer::start(&[key.public_key().clone()]).await?;
                let client = server.authenticated(&key).await?;
                let target = server.dir.path().join("uploaded.bin");
                let quoted = target
                    .to_str()
                    .ok_or("non-UTF-8 target path")?
                    .replace('\'', "'\\''");
                let channel = client.channel_open_session().await?;
                channel.exec(true, format!("cat > '{quoted}'")).await?;
                let payload: Vec<u8> = (0..SIZE)
                    .map(|idx| {
                        u8::try_from((idx.wrapping_mul(31).wrapping_add(7)) & 0xff).unwrap_or(0)
                    })
                    .collect();
                let writer = channel.make_writer();
                let expected = payload.clone();
                let write_task = tokio::spawn(async move {
                    use tokio::io::AsyncWriteExt;
                    let mut w = writer;
                    w.write_all(&payload).await?;
                    w.shutdown().await?;
                    Ok::<(), std::io::Error>(())
                });
                let (out, err, status) = testing::output(channel).await;
                write_task.await??;
                assert_eq!(out, b"");
                assert_eq!(err, b"");
                assert_eq!(status, Some(0));
                assert_eq!(std::fs::read(&target)?, expected);
                Ok::<(), Error>(())
            })
            .await??;
            Ok(())
        }
        #[test]
        fn pre_auth_channel_open_reply_refuses_with_exact_reason() {
            // just smoke-ssh covers the handler's forwarding path for accepted sessions;
            // the rejection forwarding itself cannot be driven end to end here.
            let reason = session_open_reply(false, 0).expect_err("unauthenticated open must fail");
            assert_eq!(reason.code(), 1);
            assert_eq!(reason.description(), "Administratively prohibited");
            assert!(session_open_reply(true, 0).is_ok());
        }
        #[tokio::test]
        async fn unauthenticated_peer_cannot_open_channels() -> Result<(), Error> {
            let mut connection = Connection {
                authorized: Arc::new(Vec::new()),
                shell: PathBuf::from("/unused"),
                authenticated: false,
                channels: HashMap::new(),
            };
            let result = connection.admit_session(|_| panic!("unauthenticated channel registered"));
            assert!(matches!(
                result,
                Err(hatos_russh::ChannelOpenFailure::AdministrativelyProhibited)
            ));
            assert!(connection.channels.is_empty());
            Ok(())
        }
        #[tokio::test]
        async fn client_disconnect_kills_the_child() -> Result<(), Error> {
            tokio::time::timeout(Duration::from_secs(3), async {
                let key = testing::key()?;
                let server = TestServer::start(&[key.public_key().clone()]).await?;
                let client = server.authenticated(&key).await?;
                let channel = client.channel_open_session().await?;
                let pidfile = server.dir.path().join("pid");
                channel
                    .exec(
                        true,
                        format!(
                            // The leading `exec` makes the recorded PID the server's direct child under any
                            // POSIX shell; without it, a shell that forks leaves a grandchild this test cannot expect to die.
                            r#"exec sh -c 'echo $$ > "$1"; exec /bin/sleep 30' sh '{}'"#,
                            pidfile
                                .to_str()
                                .ok_or("non-UTF-8 PID path")?
                                .replace('\'', "'\\''")
                        ),
                    )
                    .await?;
                let pid = loop {
                    match std::fs::read_to_string(&pidfile) {
                        Ok(s) if !s.trim().is_empty() => break s.trim().parse::<u32>()?,
                        Ok(_) | Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
                    }
                };
                assert!(pid > 1);
                drop(channel);
                drop(client);
                tokio::time::timeout(Duration::from_secs(2), async {
                    loop {
                        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                            Ok(stat)
                                if stat
                                    .rsplit_once(") ")
                                    .and_then(|(_, rest)| rest.chars().next())
                                    == Some('Z') =>
                            {
                                break;
                            }
                            Ok(_) => tokio::time::sleep(Duration::from_millis(10)).await,
                            Err(e) => return Err(e),
                        }
                    }
                    Ok::<(), std::io::Error>(())
                })
                .await??;
                Ok::<(), Error>(())
            })
            .await??;
            Ok(())
        }
    }
    mod negative {
        use super::*;
        use hatos_russh::{ChannelMsg, client::AuthResult, keys::PrivateKeyWithHashAlg};
        use std::sync::Arc;
        async fn rejected(
            server: &TestServer,
            user: &str,
            key: &hatos_russh::keys::PrivateKey,
        ) -> Result<(), Error> {
            let mut client = server.connect().await?;
            assert!(matches!(
                client
                    .authenticate_publickey(
                        user,
                        PrivateKeyWithHashAlg::new(Arc::new(key.clone()), None)
                    )
                    .await?,
                AuthResult::Failure {
                    partial_success: false,
                    ..
                }
            ));
            Ok(())
        }
        #[tokio::test]
        async fn authentication_rejections() -> Result<(), Error> {
            tokio::time::timeout(Duration::from_secs(3), async {
                let key = testing::key()?;
                let other = testing::key()?;
                let server = TestServer::start(&[key.public_key().clone()]).await?;
                rejected(&server, "hatos", &other).await?;
                rejected(&server, "root", &key).await?;
                rejected(&server, "HATOS", &key).await?;
                rejected(&server, "hatos ", &key).await?;
                rejected(&server, "", &key).await?;
                let mut client = server.connect().await?;
                assert!(matches!(
                    client.authenticate_password("hatos", "password").await?,
                    AuthResult::Failure {
                        partial_success: false,
                        ..
                    }
                ));
                let mut client = server.connect().await?;
                assert!(matches!(
                    client.authenticate_none("hatos").await?,
                    AuthResult::Failure {
                        partial_success: false,
                        ..
                    }
                ));
                let mut client = server.connect().await?;
                assert!(matches!(
                    client.authenticate_none("hatos").await?,
                    AuthResult::Failure { .. }
                ));
                assert!(matches!(
                    client.authenticate_none("hatos").await?,
                    AuthResult::Failure { .. }
                ));
                assert!(matches!(
                    client.authenticate_none("hatos").await?,
                    AuthResult::Failure { .. }
                ));
                assert!(matches!(
                    client.authenticate_none("hatos").await?,
                    AuthResult::Failure { .. }
                ));
                let fifth = client.authenticate_none("hatos").await;
                let sixth = client.authenticate_none("hatos").await;
                assert!(matches!(
                    fifth,
                    Ok(AuthResult::Failure {
                        partial_success: false,
                        ..
                    })
                ));
                assert_eq!(
                    sixth?,
                    AuthResult::Failure {
                        remaining_methods: hatos_russh::MethodSet::empty(),
                        partial_success: false
                    }
                );
                assert!(client.is_closed());
                Ok::<(), Error>(())
            })
            .await??;
            Ok(())
        }
        #[tokio::test]
        async fn channel_and_request_limits() -> Result<(), Error> {
            tokio::time::timeout(Duration::from_secs(3), async {
                let key = testing::key()?;
                let server = TestServer::start(&[key.public_key().clone()]).await?;
                let client = server.authenticated(&key).await?;
                let c1 = client.channel_open_session().await?;
                let c2 = client.channel_open_session().await?;
                let c3 = client.channel_open_session().await?;
                let c4 = client.channel_open_session().await?;
                let c5 = client.channel_open_session().await?;
                let c6 = client.channel_open_session().await?;
                let c7 = client.channel_open_session().await?;
                let c8 = client.channel_open_session().await?;
                assert!(matches!(
                    client.channel_open_session().await,
                    Err(hatos_russh::Error::ChannelOpenFailure(
                        hatos_russh::ChannelOpenFailure::AdministrativelyProhibited
                    ))
                ));
                c1.exec(true, vec![b'x'; 4097]).await?;
                let mut c1 = c1;
                assert!(matches!(c1.wait().await, Some(ChannelMsg::Failure)));
                c2.exec(true, vec![0xff]).await?;
                let mut c2 = c2;
                assert!(matches!(c2.wait().await, Some(ChannelMsg::Failure)));
                c3.exec(true, "sleep 2").await?;
                let mut c3 = c3;
                assert!(matches!(c3.wait().await, Some(ChannelMsg::Success)));
                c3.exec(true, "echo second").await?;
                assert!(matches!(c3.wait().await, Some(ChannelMsg::Failure)));
                c4.request_pty(true, "bad\0term", 80, 24, 0, 0, &[]).await?;
                let mut c4 = c4;
                assert!(matches!(c4.wait().await, Some(ChannelMsg::Failure)));
                c5.request_pty(true, &"x".repeat(129), 80, 24, 0, 0, &[])
                    .await?;
                let mut c5 = c5;
                assert!(matches!(c5.wait().await, Some(ChannelMsg::Failure)));
                drop((c6, c7, c8));
                Ok::<(), Error>(())
            })
            .await??;
            Ok(())
        }
        #[tokio::test]
        async fn forwarding_and_subsystems_stay_disabled() -> Result<(), Error> {
            tokio::time::timeout(Duration::from_secs(3), async {
                let key = testing::key()?;
                let server = TestServer::start(&[key.public_key().clone()]).await?;
                let client = server.authenticated(&key).await?;
                assert!(matches!(
                    client
                        .channel_open_direct_tcpip("127.0.0.1", 0, "127.0.0.1", 0)
                        .await,
                    Err(hatos_russh::Error::ChannelOpenFailure(
                        hatos_russh::ChannelOpenFailure::AdministrativelyProhibited
                    ))
                ));
                assert!(matches!(
                    client.tcpip_forward("127.0.0.1", 0).await,
                    Err(hatos_russh::Error::RequestDenied)
                ));
                let mut channel = client.channel_open_session().await?;
                channel.request_subsystem(true, "sftp").await?;
                assert!(matches!(
                    tokio::time::timeout(Duration::from_secs(1), channel.wait()).await?,
                    Some(ChannelMsg::Failure)
                ));
                Ok::<(), Error>(())
            })
            .await??;
            Ok(())
        }
    }
}
