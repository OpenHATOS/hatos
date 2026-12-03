mod keys;
mod process;
mod pty;
mod server;
#[cfg(test)]
mod testing;
fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args().nth(1).as_deref() == Some("--keygen") {
        let path = std::env::args()
            .nth(2)
            .ok_or("usage: hatos-sshd --keygen DIRECTORY")?;
        keys::generate(std::path::Path::new(&path))?;
        return Ok(());
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(server::run())
}
