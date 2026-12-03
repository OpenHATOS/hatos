use hatos_russh::{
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
    type Error = hatos_russh::Error;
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
        let script = shell_script.clone();
        tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            std::fs::write(
                &script,
                "#!/bin/sh\nwhile [ \"${1#--}\" != \"$1\" ]; do shift; done\nexec /bin/sh \"$@\"\n",
            )?;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))
        })
        .await??;
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = listener.local_addr()?;
        let mut config = crate::server::server_config(key()?);
        config.auth_rejection_time = Duration::ZERO;
        config.auth_rejection_time_initial = Some(Duration::ZERO);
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
