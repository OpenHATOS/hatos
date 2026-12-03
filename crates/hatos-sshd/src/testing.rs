use russh::{
    Channel, ChannelMsg, client,
    keys::{Algorithm, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate},
};
use std::{
    net::SocketAddr, os::unix::fs::PermissionsExt, path::PathBuf, sync::Arc, time::Duration,
};
use tokio::{net::TcpListener, task::JoinHandle};

pub type Error = Box<dyn std::error::Error>;
pub type Client = client::Handle<AcceptHost>;
pub struct AcceptHost;
impl client::Handler for AcceptHost {
    type Error = russh::Error;
    fn check_server_key(
        &mut self,
        _: &PublicKeyOrCertificate,
    ) -> impl Future<Output = Result<bool, Self::Error>> {
        std::future::ready(Ok(true))
    }
}
pub fn key() -> Result<PrivateKey, Error> {
    Ok(PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)?)
}
pub struct TestServer {
    pub addr: SocketAddr,
    pub shell_script: PathBuf,
    pub dir: tempfile::TempDir,
    task: JoinHandle<()>,
}
impl TestServer {
    pub async fn start(authorized: &[PublicKey]) -> Result<Self, Error> {
        let dir = tempfile::tempdir()?;
        let shell_script = dir.path().join("shell");
        std::fs::write(
            &shell_script,
            "#!/bin/sh\nwhile [ \"${1#--}\" != \"$1\" ]; do shift; done\nexec /bin/sh \"$@\"\n",
        )?;
        std::fs::set_permissions(&shell_script, std::fs::Permissions::from_mode(0o700))?;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let config = russh::server::Config {
            methods: [russh::MethodKind::PublicKey].as_slice().into(),
            max_auth_attempts: 5,
            keys: vec![key()?],
            inactivity_timeout: Some(Duration::from_secs(3600)),
            auth_rejection_time: Duration::ZERO,
            auth_rejection_time_initial: Some(Duration::ZERO),
            preferred: russh::Preferred {
                kex: vec![russh::kex::CURVE25519].into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let authorized = Arc::new(authorized.to_vec());
        let shell = shell_script.clone();
        let task = tokio::spawn(async move {
            let _ = crate::server::serve(listener, Arc::new(config), authorized, shell).await;
        });
        Ok(Self {
            addr,
            shell_script,
            dir,
            task,
        })
    }
    pub async fn connect(&self) -> Result<Client, Error> {
        Ok(client::connect(Arc::new(client::Config::default()), self.addr, AcceptHost).await?)
    }
    pub async fn authenticated(&self, key: &PrivateKey) -> Result<Client, Error> {
        let mut client = self.connect().await?;
        assert!(
            client
                .authenticate_publickey(
                    "hatos",
                    PrivateKeyWithHashAlg::new(Arc::new(key.clone()), None)
                )
                .await?
                .success()
        );
        Ok(client)
    }
}
impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
pub async fn output(mut channel: Channel<client::Msg>) -> (Vec<u8>, Vec<u8>, Option<u32>) {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut status = None;
    while let Some(message) = channel.wait().await {
        match message {
            ChannelMsg::Data { data } => stdout.extend_from_slice(&data),
            ChannelMsg::ExtendedData { data, ext: 1 } => stderr.extend_from_slice(&data),
            ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
            ChannelMsg::Close => break,
            _ => {}
        }
    }
    (stdout, stderr, status)
}
