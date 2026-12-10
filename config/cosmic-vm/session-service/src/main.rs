use std::{fs, os::fd::OwnedFd};
use tokio::io::AsyncReadExt;
use zbus::fdo::{DBusProxy, Error, Result};
use zbus::message::Header;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedFd as BusFd, OwnedObjectPath};

const BUS_NAME: &str = "org.freedesktop.login1";
const MANAGER: &str = "/org/freedesktop/login1";
const SESSION: &str = "/org/freedesktop/login1/session/hatos";
const DESKTOP_UID: u32 = 1001;
const REGISTRY: &str = "/run/hatos-cosmic";
const AUTO: &str = "/org/freedesktop/login1/session/auto";

fn session_of(pid: i32) -> Option<i32> {
    // SAFETY: getsid takes a numeric process ID with no pointer arguments.
    let session = unsafe { libc::getsid(pid) };
    (session > 0).then_some(session)
}

#[derive(Clone, Copy)]
struct Session;

impl Session {
    fn active_session(self) -> Option<i32> {
        // The VM runs one graphical greetd session. Fail closed if two
        // live registrations overlap or if the registry cannot be read.
        let mut sessions = fs::read_dir(REGISTRY)
            .ok()?
            .filter_map(std::result::Result::ok)
            .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
            .filter(|&session| session > 1 && session_of(session) == Some(session));
        let session = sessions.next()?;
        sessions.next().is_none().then_some(session)
    }

    async fn check_caller(self, conn: &zbus::Connection, header: Header<'_>) -> Result<i32> {
        let sender = header
            .sender()
            .ok_or_else(|| Error::AccessDenied("missing sender".into()))?;
        let bus = DBusProxy::new(conn).await?;
        let uid = bus.get_connection_unix_user(sender.clone().into()).await?;
        let pid = bus
            .get_connection_unix_process_id(sender.clone().into())
            .await?;
        let session = self
            .active_session()
            .ok_or_else(|| Error::AccessDenied("no registered desktop session".into()))?;
        if uid == DESKTOP_UID && i32::try_from(pid).ok().and_then(session_of) == Some(session) {
            Ok(session)
        } else {
            Err(Error::AccessDenied(
                "caller is outside the registered session".into(),
            ))
        }
    }
}

struct Manager(Session);

#[zbus::interface(name = "org.freedesktop.login1.Manager")]
impl Manager {
    #[zbus(name = "GetSessionByPID")]
    async fn session_by_pid(
        &self,
        pid: u32,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<OwnedObjectPath> {
        let session = self.0.check_caller(conn, header).await?;
        if pid == 0 || i32::try_from(pid).ok().and_then(session_of) == Some(session) {
            OwnedObjectPath::try_from(SESSION).map_err(|err| Error::Failed(err.to_string()))
        } else {
            Err(Error::InvalidArgs(
                "process is outside the registered session".into(),
            ))
        }
    }

    async fn get_user(
        &self,
        uid: u32,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<OwnedObjectPath> {
        self.0.check_caller(conn, header).await?;
        if uid != DESKTOP_UID {
            return Err(Error::AccessDenied(
                "user is outside the registered session".into(),
            ));
        }
        OwnedObjectPath::try_from(format!("/org/freedesktop/login1/user/{uid}"))
            .map_err(|err| Error::Failed(err.to_string()))
    }

    async fn lock_session(
        &self,
        id: &str,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<()> {
        self.0.check_caller(conn, header).await?;
        if !matches!(id, "" | "auto" | "hatos") {
            return Err(Error::InvalidArgs("unknown session".into()));
        }
        Session::emit_lock(conn).await
    }

    async fn inhibit(
        &self,
        what: &str,
        _who: &str,
        _why: &str,
        mode: &str,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<BusFd> {
        self.0.check_caller(conn, header).await?;
        if (what, mode) != ("sleep", "delay") {
            return Err(Error::NotSupported(
                "only sleep delay leases are supported".into(),
            ));
        }
        let (local, lease) =
            tokio::net::UnixStream::pair().map_err(|err| Error::Failed(err.to_string()))?;
        let lease = lease
            .into_std()
            .map_err(|err| Error::Failed(err.to_string()))?;
        tokio::spawn(async move {
            let mut local = local;
            let mut buffer = [0; 32];
            while local.read(&mut buffer).await.is_ok_and(|size| size > 0) {}
        });
        Ok(OwnedFd::from(lease).into())
    }
}

struct User(Session);

#[zbus::interface(name = "org.freedesktop.login1.User")]
impl User {
    #[zbus(property)]
    fn sessions(&self) -> Vec<(&str, zbus::zvariant::ObjectPath<'static>)> {
        self.0
            .active_session()
            .into_iter()
            .map(|_| {
                (
                    "hatos",
                    zbus::zvariant::ObjectPath::from_static_str_unchecked(SESSION),
                )
            })
            .collect()
    }
}

impl Session {
    async fn emit_lock(conn: &zbus::Connection) -> Result<()> {
        let emitter = SignalEmitter::new(conn, SESSION)?;
        Self::lock_requested(&emitter).await?;
        Ok(())
    }
}

#[zbus::interface(name = "org.freedesktop.login1.Session")]
impl Session {
    async fn lock(
        &self,
        #[zbus(connection)] conn: &zbus::Connection,
        #[zbus(header)] header: Header<'_>,
    ) -> Result<()> {
        self.check_caller(conn, header).await?;
        Self::emit_lock(conn).await
    }

    #[zbus(property)]
    fn class(&self) -> &str {
        "user"
    }

    #[zbus(property, name = "Type")]
    fn session_type(&self) -> &str {
        "wayland"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        "hatos"
    }

    #[zbus(signal, name = "Lock")]
    async fn lock_requested(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let session = Session;
    let conn = zbus::connection::Builder::system()?
        .name(BUS_NAME)?
        .serve_at(MANAGER, Manager(session))?
        .serve_at(SESSION, session)?
        .serve_at(AUTO, session)?
        .serve_at(
            format!("/org/freedesktop/login1/user/{}", DESKTOP_UID),
            User(session),
        )?
        .build()
        .await?;
    println!("HATOS COSMIC session service ready");
    std::future::pending::<()>().await;
    drop(conn);
    Ok(())
}
