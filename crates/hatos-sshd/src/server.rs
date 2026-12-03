//! Public-key-only SSH server. Forwarding and subsystems remain disabled.
use crate::{process, pty};
use russh::{
    Channel, ChannelId,
    keys::PublicKey,
    server::{self, Msg, PublicKeyOffer, Session, VerifiedPublicKey},
};
use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};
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
impl Connection {
    fn allowed(&self, user: &str, key: &PublicKey) -> bool {
        user == "hatos"
            && self
                .authorized
                .iter()
                .any(|allowed| allowed.key_data() == key.key_data())
    }
    fn start(
        &mut self,
        id: ChannelId,
        command: Option<String>,
        session: &mut Session,
    ) -> Result<(), russh::Error> {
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
    type Error = russh::Error;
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
        if !self.authenticated || self.channels.len() >= 8 {
            reply
                .reject(russh::ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return Ok(());
        }
        self.channels.insert(
            channel.id(),
            Context {
                channel: Some(channel),
                size: None,
                master: None,
                task: None,
            },
        );
        reply.accept().await;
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
        _: &[(russh::Pty, u32)],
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
) -> std::io::Result<Vec<russh::keys::PublicKey>> {
    let authorized = crate::keys::authorized(path)?;
    if authorized.is_empty() {
        return Err(std::io::Error::other("no authorized SSH keys"));
    }
    Ok(authorized)
}
pub async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let authorized = Arc::new(load_authorized_keys(std::path::Path::new(
        "/etc/ssh/authorized_keys",
    ))?);
    let host = russh::keys::load_secret_key("/etc/ssh/host_key", None)?;
    let config = server::Config {
        methods: [russh::MethodKind::PublicKey].as_slice().into(),
        max_auth_attempts: 5,
        keys: vec![host],
        inactivity_timeout: Some(Duration::from_secs(3600)),
        auth_rejection_time: Duration::from_millis(500),
        auth_rejection_time_initial: Some(Duration::ZERO),
        preferred: russh::Preferred {
            kex: vec![russh::kex::CURVE25519].into(),
            ..russh::Preferred::default()
        },
        ..server::Config::default()
    };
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
    use russh::server::Server as _;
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
        let trusted =
            russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519)?;
        let other =
            russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519)?;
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
}
