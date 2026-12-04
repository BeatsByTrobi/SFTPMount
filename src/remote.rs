//! SFTP connection layer.
//!
//! One SSH connection per server carries a single SFTP channel. Requests are
//! multiplexed by request id, so any number of file-system threads can have
//! requests in flight at once without opening extra connections.
//! Large reads/writes are split into chunks that are sent concurrently
//! (pipelined), which hides network latency without spending extra CPU.

use crate::config::AuthKind;
use parking_lot::{Mutex, RwLock};
use russh::client;
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh_sftp::client::RawSftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::extensions;
use russh_sftp::protocol::{FileAttributes, OpenFlags, SftpHandle, StatusCode};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

#[derive(Debug, Clone, thiserror::Error)]
pub enum RemoteError {
    #[error("no such file or directory")]
    NotFound,
    #[error("permission denied")]
    PermissionDenied,
    #[error("already exists")]
    AlreadyExists,
    #[error("directory not empty")]
    NotEmpty,
    #[error("operation not supported by the server")]
    Unsupported,
    #[error("{0}")]
    Failure(String),
    #[error("connection problem: {0}")]
    Connection(String),
    #[error("authentication failed")]
    AuthFailed,
    #[error(
        "HOST KEY MISMATCH! The server presented {actual} but {expected} was trusted. \
         Someone may be intercepting the connection. Clear the stored fingerprint only if \
         you know the server key changed."
    )]
    HostKeyMismatch { expected: String, actual: String },
}

pub type Result<T> = std::result::Result<T, RemoteError>;

impl From<SftpError> for RemoteError {
    fn from(e: SftpError) -> Self {
        match e {
            SftpError::Status(s) => match s.status_code {
                StatusCode::NoSuchFile => RemoteError::NotFound,
                StatusCode::PermissionDenied => RemoteError::PermissionDenied,
                StatusCode::OpUnsupported => RemoteError::Unsupported,
                StatusCode::NoConnection | StatusCode::ConnectionLost => {
                    RemoteError::Connection(s.error_message)
                }
                _ => RemoteError::Failure(if s.error_message.is_empty() {
                    s.status_code.to_string()
                } else {
                    s.error_message
                }),
            },
            SftpError::Timeout => RemoteError::Connection("request timed out".into()),
            SftpError::IO(m) | SftpError::UnexpectedBehavior(m) => RemoteError::Connection(m),
            SftpError::Limited(m) => RemoteError::Failure(m),
            SftpError::UnexpectedPacket => RemoteError::Failure("unexpected packet".into()),
        }
    }
}

impl From<russh::Error> for RemoteError {
    fn from(e: russh::Error) -> Self {
        RemoteError::Connection(e.to_string())
    }
}

fn is_eof(e: &SftpError) -> bool {
    matches!(e, SftpError::Status(s) if s.status_code == StatusCode::Eof)
}

/// Everything needed to (re)connect.
#[derive(Clone)]
pub struct ConnectParams {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: AuthKind,
    pub key_path: String,
    /// Password, or key passphrase.
    pub secret: Option<String>,
    pub remote_path: String,
    pub expected_fingerprint: Option<String>,
}

/// File metadata in a compact, copyable form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meta {
    pub is_dir: bool,
    pub size: u64,
    pub mtime: u32,
    pub atime: u32,
    pub perms: u32,
}

impl Meta {
    pub fn from_attrs(a: &FileAttributes) -> Self {
        Meta {
            is_dir: a.file_type().is_dir(),
            size: a.size.unwrap_or(0),
            mtime: a.mtime.unwrap_or(0),
            atime: a.atime.or(a.mtime).unwrap_or(0),
            perms: a.permissions.unwrap_or(0o644),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DirEntry {
    pub name: String,
    pub meta: Meta,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Caps {
    pub posix_rename: bool,
    pub fsync: bool,
    pub statvfs: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct VolumeStats {
    pub total: u64,
    pub free: u64,
}

struct Client {
    expected: Option<String>,
    seen: Arc<Mutex<Option<String>>>,
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        let fp = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => {
                key.fingerprint(HashAlg::Sha256).to_string()
            }
            PublicKeyOrCertificate::Certificate(cert) => {
                cert.public_key().fingerprint(HashAlg::Sha256).to_string()
            }
        };
        *self.seen.lock() = Some(fp.clone());
        Ok(self.expected.as_deref().is_none_or(|e| e == fp))
    }
}

/// A live SSH+SFTP connection.
pub struct Session {
    pub sftp: RawSftpSession,
    ssh: client::Handle<Client>,
    pub root: String,
    pub caps: Caps,
    pub read_chunk: u32,
    pub write_chunk: u32,
    pub generation: u64,
    dead: AtomicBool,
}

impl Session {
    pub fn is_alive(&self) -> bool {
        !self.dead.load(Ordering::Relaxed) && !self.ssh.is_closed()
    }

    fn mark_dead(&self) {
        self.dead.store(true, Ordering::Relaxed);
    }

    /// Turn a path relative to the mount root ("" or "a/b") into a remote path.
    pub fn abs(&self, rel: &str) -> String {
        if rel.is_empty() {
            self.root.clone()
        } else if self.root.ends_with('/') {
            format!("{}{}", self.root, rel)
        } else {
            format!("{}/{}", self.root, rel)
        }
    }
}

/// Reconnecting handle to a server.
pub struct Remote {
    params: ConnectParams,
    current: RwLock<Option<Arc<Session>>>,
    reconnect: tokio::sync::Mutex<()>,
    generation: AtomicU64,
    fingerprint: Mutex<Option<String>>,
}

impl Remote {
    /// Connect once (fail fast with a clear error), then keep the handle around
    /// for transparent reconnection.
    pub async fn connect(params: ConnectParams) -> Result<Arc<Remote>> {
        let remote = Arc::new(Remote {
            params,
            current: RwLock::new(None),
            reconnect: tokio::sync::Mutex::new(()),
            generation: AtomicU64::new(0),
            fingerprint: Mutex::new(None),
        });
        remote.session().await?;
        Ok(remote)
    }

    /// The SHA256 fingerprint the server presented.
    pub fn fingerprint(&self) -> Option<String> {
        self.fingerprint.lock().clone()
    }

    /// Returns a live session, reconnecting if the previous one died.
    pub async fn session(&self) -> Result<Arc<Session>> {
        if let Some(s) = self.current.read().as_ref()
            && s.is_alive()
        {
            return Ok(s.clone());
        }
        let _guard = self.reconnect.lock().await;
        // Someone else may have reconnected while we waited.
        if let Some(s) = self.current.read().as_ref()
            && s.is_alive()
        {
            return Ok(s.clone());
        }
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        if generation > 1 {
            log::info!("reconnecting to {}", self.params.host);
        }
        let session = Arc::new(self.open_session(generation).await?);
        *self.current.write() = Some(session.clone());
        Ok(session)
    }

    /// Run `f` against a live session; on a connection error reconnect and retry once.
    pub async fn run<T, F, Fut>(&self, f: F) -> Result<T>
    where
        F: Fn(Arc<Session>) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let s = self.session().await?;
        match f(s.clone()).await {
            Err(RemoteError::Connection(m)) => {
                log::warn!("connection error ({m}); retrying on a fresh connection");
                s.mark_dead();
                let s = self.session().await?;
                let r = f(s.clone()).await;
                if matches!(r, Err(RemoteError::Connection(_))) {
                    s.mark_dead();
                }
                r
            }
            r => r,
        }
    }

    pub async fn close(&self) {
        let s = self.current.write().take();
        if let Some(s) = s {
            let _ = s.sftp.close_session();
            let _ = s
                .ssh
                .disconnect(russh::Disconnect::ByApplication, "bye", "en")
                .await;
        }
    }

    async fn open_session(&self, generation: u64) -> Result<Session> {
        let p = &self.params;
        let config = Arc::new(client::Config {
            // Keepalives detect dead links quickly; they cost a few bytes every 20s.
            keepalive_interval: Some(Duration::from_secs(20)),
            keepalive_max: 3,
            inactivity_timeout: None,
            nodelay: true,
            ..Default::default()
        });
        let seen = Arc::new(Mutex::new(None));
        let handler = Client {
            expected: p.expected_fingerprint.clone(),
            seen: seen.clone(),
        };
        let addr = (p.host.as_str(), p.port);
        let connect = client::connect(config, addr, handler);
        let mut ssh = match tokio::time::timeout(Duration::from_secs(20), connect).await {
            Err(_) => return Err(RemoteError::Connection("connection timed out".into())),
            Ok(Ok(h)) => h,
            Ok(Err(e)) => {
                let actual = seen.lock().clone();
                if let (Some(expected), Some(actual)) = (&p.expected_fingerprint, actual)
                    && expected != &actual
                {
                    return Err(RemoteError::HostKeyMismatch {
                        expected: expected.clone(),
                        actual,
                    });
                }
                return Err(RemoteError::Connection(e.to_string()));
            }
        };
        *self.fingerprint.lock() = seen.lock().clone();

        if !authenticate(&mut ssh, p).await? {
            return Err(RemoteError::AuthFailed);
        }

        let channel = ssh.channel_open_session().await?;
        channel.request_subsystem(true, "sftp").await?;
        let cfg = russh_sftp::client::Config {
            max_packet_len: 512 * 1024,
            request_timeout_secs: 30,
            ..Default::default()
        };
        let mut sftp = RawSftpSession::new_with_config(channel.into_stream(), cfg);
        let version = sftp.init().await?;
        let has = |name: &str, ver: &str| version.extensions.get(name).is_some_and(|v| v == ver);
        let caps = Caps {
            posix_rename: has(extensions::POSIX_RENAME, "1"),
            fsync: has(extensions::FSYNC, "1"),
            statvfs: has(extensions::STATVFS, "2"),
        };
        // Conservative defaults that every server accepts, raised when the
        // server advertises its real limits.
        let mut read_chunk: u32 = 64 * 1024;
        let mut write_chunk: u32 = 32 * 1024;
        if has(extensions::LIMITS, "1")
            && let Ok(l) = sftp.limits().await
        {
            let limits = russh_sftp::client::rawsession::Limits::from(l);
            if let Some(r) = limits.read_len.filter(|&r| r > 0) {
                read_chunk = r.min(256 * 1024) as u32;
            }
            if let Some(w) = limits.write_len.filter(|&w| w > 0) {
                write_chunk = w.min(256 * 1024) as u32;
            }
            sftp.set_limits(limits);
        }

        let start = if p.remote_path.trim().is_empty() {
            ".".to_string()
        } else {
            p.remote_path.trim().to_string()
        };
        let root = sftp
            .realpath(start.as_str())
            .await
            .map_err(RemoteError::from)?
            .files
            .into_iter()
            .next()
            .map(|f| f.filename)
            .ok_or_else(|| RemoteError::Failure("server did not resolve the remote path".into()))?;
        let meta = sftp.stat(root.as_str()).await.map_err(RemoteError::from)?;
        if !meta.attrs.file_type().is_dir() {
            return Err(RemoteError::Failure(format!("{root} is not a directory")));
        }
        log::info!(
            "connected to {}:{} root={root} caps={caps:?} read_chunk={read_chunk} write_chunk={write_chunk}",
            p.host,
            p.port
        );

        Ok(Session {
            sftp,
            ssh,
            root,
            caps,
            read_chunk,
            write_chunk,
            generation,
            dead: AtomicBool::new(false),
        })
    }
}

async fn authenticate(ssh: &mut client::Handle<Client>, p: &ConnectParams) -> Result<bool> {
    match p.auth {
        AuthKind::Password => {
            let password = p.secret.clone().unwrap_or_default();
            if ssh
                .authenticate_password(&p.username, &password)
                .await?
                .success()
            {
                return Ok(true);
            }
            // Many servers only enable keyboard-interactive; answer every prompt
            // with the password.
            let mut resp = ssh
                .authenticate_keyboard_interactive_start(&p.username, None::<String>)
                .await?;
            for _ in 0..4 {
                match resp {
                    client::KeyboardInteractiveAuthResponse::Success => return Ok(true),
                    client::KeyboardInteractiveAuthResponse::Failure { .. } => return Ok(false),
                    client::KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                        let answers = prompts.iter().map(|_| password.clone()).collect();
                        resp = ssh
                            .authenticate_keyboard_interactive_respond(answers)
                            .await?;
                    }
                }
            }
            Ok(false)
        }
        AuthKind::KeyFile => {
            let key = russh::keys::load_secret_key(&p.key_path, p.secret.as_deref())
                .map_err(|e| RemoteError::Failure(format!("cannot load private key: {e}")))?;
            let hash = ssh.best_supported_rsa_hash().await?.flatten();
            let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
            Ok(ssh
                .authenticate_publickey(&p.username, key)
                .await?
                .success())
        }
    }
}

/// An open remote file handle, tagged with the connection it belongs to.
#[derive(Clone)]
pub struct RemoteFile {
    pub handle: SftpHandle,
    pub generation: u64,
    pub writable: bool,
}

impl Remote {
    pub async fn stat(&self, rel: &str) -> Result<Meta> {
        self.run(|s| async move {
            let path = s.abs(rel);
            let a = s.sftp.stat(path.as_str()).await?;
            Ok(Meta::from_attrs(&a.attrs))
        })
        .await
    }

    pub async fn list_dir(&self, rel: &str) -> Result<Vec<DirEntry>> {
        self.run(|s| async move {
            let dir = s.abs(rel);
            let handle = s.sftp.opendir(dir.as_str()).await?.handle;
            let mut out = Vec::new();
            let mut symlinks = Vec::new();
            let res: Result<()> = async {
                loop {
                    match s.sftp.readdir(&handle).await {
                        Ok(name) => {
                            for f in name.files {
                                let n = f.filename;
                                if n == "." || n == ".." {
                                    continue;
                                }
                                if f.attrs.file_type().is_symlink() {
                                    symlinks.push(out.len());
                                }
                                out.push(DirEntry {
                                    name: n,
                                    meta: Meta::from_attrs(&f.attrs),
                                });
                            }
                        }
                        Err(e) if is_eof(&e) => break Ok(()),
                        Err(e) => break Err(e.into()),
                    }
                }
            }
            .await;
            let _ = s.sftp.close(&handle).await;
            res?;
            // Resolve symlinks so they appear as the file/folder they point to.
            if !symlinks.is_empty() {
                let stats = futures::future::join_all(symlinks.iter().map(|&i| {
                    let p = join_remote(&dir, &out[i].name);
                    let s = s.clone();
                    async move { s.sftp.stat(p.as_str()).await }
                }))
                .await;
                for (&i, st) in symlinks.iter().zip(stats) {
                    if let Ok(a) = st {
                        out[i].meta = Meta::from_attrs(&a.attrs);
                    }
                }
            }
            Ok(out)
        })
        .await
    }

    pub async fn open(&self, rel: &str, flags: OpenFlags) -> Result<RemoteFile> {
        let writable = flags.contains(OpenFlags::WRITE);
        self.run(|s| async move {
            let path = s.abs(rel);
            let h = s
                .sftp
                .open(path.as_str(), flags, FileAttributes::empty())
                .await?;
            Ok(RemoteFile {
                handle: h.handle,
                generation: s.generation,
                writable,
            })
        })
        .await
    }

    /// Close a handle. Errors are irrelevant (the handle is gone either way).
    pub async fn close_file(&self, f: &RemoteFile) {
        // Clone out of the lock first: the guard must not live across the await.
        let current = self.current.read().clone();
        if let Some(s) = current
            && s.generation == f.generation
        {
            let _ = s.sftp.close(&f.handle).await;
        }
    }

    /// The current connection generation, used to detect stale handles.
    pub fn generation(&self) -> u64 {
        self.current
            .read()
            .as_ref()
            .filter(|s| s.is_alive())
            .map_or(0, |s| s.generation)
    }

    /// Positional read of up to `buf.len()` bytes. Returns bytes read (0 = EOF).
    pub async fn read_at(&self, f: &RemoteFile, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let s = self.session().await?;
        if s.generation != f.generation {
            return Err(RemoteError::Connection("stale handle".into()));
        }
        let chunk = s.read_chunk as usize;
        let len = buf.len();
        // Issue all chunk requests at once; the server streams them back.
        let reqs = (0..len.div_ceil(chunk)).map(|i| {
            let start = i * chunk;
            let n = chunk.min(len - start);
            let s = &s;
            async move {
                s.sftp
                    .read(&f.handle, offset + start as u64, n as u32)
                    .await
            }
        });
        let results = futures::future::join_all(reqs).await;
        let mut filled = 0usize;
        for (i, r) in results.into_iter().enumerate() {
            let start = i * chunk;
            let want = chunk.min(len - start);
            if filled != start {
                break; // an earlier chunk hit EOF
            }
            match r {
                Ok(d) => {
                    let n = d.data.len().min(want);
                    buf[start..start + n].copy_from_slice(&d.data[..n]);
                    filled += n;
                    // Short read (server cap or EOF): fetch the rest serially.
                    while filled < start + want {
                        match s
                            .sftp
                            .read(
                                &f.handle,
                                offset + filled as u64,
                                (start + want - filled) as u32,
                            )
                            .await
                        {
                            Ok(d) if !d.data.is_empty() => {
                                let n = d.data.len().min(start + want - filled);
                                buf[filled..filled + n].copy_from_slice(&d.data[..n]);
                                filled += n;
                            }
                            Ok(_) => return Ok(filled),
                            Err(e) if is_eof(&e) => return Ok(filled),
                            Err(e) => return Err(self.fail(&s, e.into())),
                        }
                    }
                }
                Err(e) if is_eof(&e) => break,
                Err(e) => return Err(self.fail(&s, e.into())),
            }
        }
        Ok(filled)
    }

    /// Positional write of all of `data`, pipelined in chunks.
    pub async fn write_at(&self, f: &RemoteFile, offset: u64, data: &[u8]) -> Result<()> {
        let s = self.session().await?;
        if s.generation != f.generation {
            return Err(RemoteError::Connection("stale handle".into()));
        }
        let chunk = s.write_chunk as usize;
        let reqs = data.chunks(chunk).enumerate().map(|(i, c)| {
            let s = &s;
            async move {
                s.sftp
                    .write(&f.handle, offset + (i * chunk) as u64, c.to_vec())
                    .await
            }
        });
        for r in futures::future::join_all(reqs).await {
            r.map_err(|e| self.fail(&s, e.into()))?;
        }
        Ok(())
    }

    pub async fn fsync(&self, f: &RemoteFile) -> Result<()> {
        let s = self.session().await?;
        if !s.caps.fsync || s.generation != f.generation {
            return Ok(());
        }
        s.sftp
            .fsync(&f.handle)
            .await
            .map(|_| ())
            .map_err(Into::into)
    }

    pub async fn truncate(&self, rel: &str, f: Option<&RemoteFile>, size: u64) -> Result<()> {
        let attrs = FileAttributes {
            size: Some(size),
            ..FileAttributes::empty()
        };
        if let Some(f) = f {
            let s = self.session().await?;
            if s.generation == f.generation {
                return s
                    .sftp
                    .fsetstat(&f.handle, attrs)
                    .await
                    .map(|_| ())
                    .map_err(|e| self.fail(&s, e.into()));
            }
        }
        self.run(|s| {
            let attrs = attrs.clone();
            async move {
                s.sftp.setstat(s.abs(rel).as_str(), attrs).await?;
                Ok(())
            }
        })
        .await
    }

    pub async fn set_times(&self, rel: &str, atime: Option<u32>, mtime: Option<u32>) -> Result<()> {
        if atime.is_none() && mtime.is_none() {
            return Ok(());
        }
        // SFTPv3 sets atime and mtime together, so fill in the missing one.
        let (atime, mtime) = match (atime, mtime) {
            (Some(a), Some(m)) => (a, m),
            _ => {
                let cur = self.stat(rel).await?;
                (atime.unwrap_or(cur.atime), mtime.unwrap_or(cur.mtime))
            }
        };
        let attrs = FileAttributes {
            atime: Some(atime),
            mtime: Some(mtime),
            ..FileAttributes::empty()
        };
        self.run(|s| {
            let attrs = attrs.clone();
            async move {
                s.sftp.setstat(s.abs(rel).as_str(), attrs).await?;
                Ok(())
            }
        })
        .await
    }

    pub async fn mkdir(&self, rel: &str) -> Result<()> {
        self.run(|s| async move {
            match s
                .sftp
                .mkdir(s.abs(rel).as_str(), FileAttributes::empty())
                .await
            {
                Ok(_) => Ok(()),
                // OpenSSH reports "exists" as a generic failure.
                Err(e) => match RemoteError::from(e) {
                    RemoteError::Failure(m) => {
                        if s.sftp.stat(s.abs(rel).as_str()).await.is_ok() {
                            Err(RemoteError::AlreadyExists)
                        } else {
                            Err(RemoteError::Failure(m))
                        }
                    }
                    e => Err(e),
                },
            }
        })
        .await
    }

    pub async fn remove_file(&self, rel: &str) -> Result<()> {
        self.run(|s| async move {
            s.sftp.remove(s.abs(rel).as_str()).await?;
            Ok(())
        })
        .await
    }

    pub async fn remove_dir(&self, rel: &str) -> Result<()> {
        self.run(|s| async move {
            match s.sftp.rmdir(s.abs(rel).as_str()).await {
                Ok(_) => Ok(()),
                Err(e) => match RemoteError::from(e) {
                    RemoteError::Failure(_) => Err(RemoteError::NotEmpty),
                    e => Err(e),
                },
            }
        })
        .await
    }

    pub async fn rename(&self, from: &str, to: &str, replace: bool) -> Result<()> {
        self.run(|s| async move {
            let (a, b) = (s.abs(from), s.abs(to));
            if replace {
                if s.caps.posix_rename {
                    s.sftp.posix_rename(a.as_str(), b.as_str()).await?;
                    return Ok(());
                }
                // Plain SFTP rename refuses to overwrite: remove the target first.
                if let Ok(st) = s.sftp.stat(b.as_str()).await {
                    if st.attrs.file_type().is_dir() {
                        let _ = s.sftp.rmdir(b.as_str()).await;
                    } else {
                        let _ = s.sftp.remove(b.as_str()).await;
                    }
                }
            } else if s.sftp.stat(b.as_str()).await.is_ok() {
                return Err(RemoteError::AlreadyExists);
            }
            s.sftp.rename(a.as_str(), b.as_str()).await?;
            Ok(())
        })
        .await
    }

    pub async fn volume_stats(&self) -> Option<VolumeStats> {
        let s = self.session().await.ok()?;
        if !s.caps.statvfs {
            return None;
        }
        let v = s.sftp.statvfs(s.root.as_str()).await.ok()?;
        let frag = if v.fragment_size > 0 {
            v.fragment_size
        } else {
            v.block_size
        };
        Some(VolumeStats {
            total: v.blocks.saturating_mul(frag),
            free: v.blocks_avail.saturating_mul(frag),
        })
    }

    fn fail(&self, s: &Session, e: RemoteError) -> RemoteError {
        if matches!(e, RemoteError::Connection(_)) {
            s.mark_dead();
        }
        e
    }
}

pub fn join_remote(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

#[cfg(test)]
#[path = "remote_tests.rs"]
mod tests;
