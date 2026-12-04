//! Owns the async runtime and all active mounts. The UI talks to it with plain
//! method calls and receives progress as `MountEvent`s over a channel, so the
//! UI thread never blocks on the network and nothing polls.

use crate::config::ServerProfile;
use crate::remote::{ConnectParams, Remote};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Debug, Clone, PartialEq)]
pub enum MountStatus {
    Idle,
    Connecting,
    Mounted { drive: char },
    Unmounting,
    Error(String),
}

#[derive(Debug)]
pub enum MountEvent {
    Status {
        id: u64,
        status: MountStatus,
    },
    /// First connection to a server: remember its host key (trust on first use).
    TrustHostKey {
        id: u64,
        fingerprint: String,
    },
}

struct Active {
    remote: Arc<Remote>,
    /// Kept only for its Drop, which removes the drive.
    #[cfg(windows)]
    #[allow(dead_code)]
    host: winfsp::host::FileSystemHost<crate::fs::SftpFs>,
    /// UNC share name in network-drive mode (must be unique per mount).
    #[cfg(windows)]
    share: Option<String>,
}

pub struct MountManager {
    rt: tokio::runtime::Runtime,
    mounts: Mutex<HashMap<u64, Active>>,
    events: mpsc::UnboundedSender<MountEvent>,
    cache_ttl: Duration,
    /// Why mounting is impossible on this machine (e.g. WinFsp missing).
    pub unavailable: Option<String>,
}

impl MountManager {
    pub fn new(cache_ttl: Duration) -> (Arc<Self>, mpsc::UnboundedReceiver<MountEvent>) {
        // Two workers are plenty for SSH crypto + protocol handling of several
        // mounts, and keep the idle footprint tiny.
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(8)
            .thread_name("sftp-io")
            .enable_all()
            .build()
            .expect("tokio runtime");
        let (tx, rx) = mpsc::unbounded_channel();
        let unavailable = platform_check();
        (
            Arc::new(MountManager {
                rt,
                mounts: Mutex::new(HashMap::new()),
                events: tx,
                cache_ttl,
                unavailable,
            }),
            rx,
        )
    }

    fn emit(&self, id: u64, status: MountStatus) {
        let _ = self.events.send(MountEvent::Status { id, status });
    }

    pub fn is_active(&self, id: u64) -> bool {
        self.mounts.lock().contains_key(&id)
    }

    pub fn mount(self: &Arc<Self>, profile: ServerProfile, secret: Option<String>) {
        let id = profile.id;
        if self.is_active(id) {
            return;
        }
        self.emit(id, MountStatus::Connecting);
        let this = self.clone();
        self.rt.spawn(async move {
            let params = ConnectParams {
                host: profile.host.trim().to_string(),
                port: profile.port,
                username: profile.username.trim().to_string(),
                auth: profile.auth,
                key_path: profile.key_path.trim().to_string(),
                secret,
                remote_path: profile.remote_path.clone(),
                expected_fingerprint: profile.host_fingerprint.clone(),
            };
            let remote = match Remote::connect(params).await {
                Ok(r) => r,
                Err(e) => {
                    log::error!("connect {} failed: {e}", profile.host);
                    this.emit(id, MountStatus::Error(e.to_string()));
                    return;
                }
            };
            if profile.host_fingerprint.is_none()
                && let Some(fp) = remote.fingerprint()
            {
                let _ = this.events.send(MountEvent::TrustHostKey {
                    id,
                    fingerprint: fp,
                });
            }
            // Creating/starting the WinFsp host blocks briefly; keep it off the
            // async workers.
            let this2 = this.clone();
            let remote2 = remote.clone();
            let res = tokio::task::spawn_blocking(move || this2.start_host(&profile, remote2))
                .await
                .unwrap_or_else(|e| Err(format!("mount task failed: {e}")));
            match res {
                Ok(drive) => this.emit(id, MountStatus::Mounted { drive }),
                Err(e) => {
                    log::error!("mount failed: {e}");
                    remote.close().await;
                    this.emit(id, MountStatus::Error(e));
                }
            }
        });
    }

    #[cfg(windows)]
    fn start_host(&self, profile: &ServerProfile, remote: Arc<Remote>) -> Result<char, String> {
        use winfsp::host::{FileSystemHost, FileSystemParams, FineGuard, VolumeParams};

        let drive = match profile.drive_letter {
            Some(d) => {
                let d = d.to_ascii_uppercase();
                if !free_drive_letters().contains(&d) {
                    return Err(format!("drive {d}: is already in use"));
                }
                d
            }
            None => *free_drive_letters()
                .last()
                .ok_or("no free drive letter available")?,
        };

        let mut vp = VolumeParams::new();
        vp.sector_size(4096)
            .sectors_per_allocation_unit(1)
            .max_component_length(255)
            .volume_creation_time(0)
            .volume_serial_number((profile.id as u32).wrapping_mul(2_654_435_761))
            // Unix servers are case sensitive; preserve exactly what they say.
            .case_sensitive_search(true)
            .case_preserved_names(true)
            .unicode_on_disk(true)
            .persistent_acls(false)
            .read_only_volume(profile.read_only)
            // Let the Windows cache manager hold file data and metadata briefly:
            // repeated reads/stat calls are then served from RAM by the kernel.
            .file_info_timeout(2_000)
            .dir_info_timeout(2_000)
            .volume_info_timeout(30_000)
            .security_timeout(60_000)
            // Flush + drop cached data when the last handle closes, so the next
            // open sees changes made on the server.
            .flush_and_purge_on_cleanup(true)
            .post_cleanup_when_modified_only(true)
            .irp_timeout(120_000)
            .filesystem_name("SFTP");
        let share = profile.network_drive.then(|| {
            let base = share_name(&profile.display_name(), profile.id);
            let taken = self
                .mounts
                .lock()
                .values()
                .any(|a| a.share.as_deref() == Some(base.as_str()));
            if taken {
                format!("{base}-{}", profile.id)
            } else {
                base
            }
        });
        if let Some(share) = &share {
            vp.prefix(format!("\\diskmountsftp\\{share}"));
        }

        let label: String = profile.display_name().chars().take(32).collect();
        let fs = crate::fs::SftpFs::new(
            remote.clone(),
            self.rt.handle().clone(),
            self.cache_ttl,
            profile.read_only,
            label,
        );
        // FineGuard: operations run concurrently (SftpFs is Sync).
        let mut host: FileSystemHost<crate::fs::SftpFs, FineGuard> =
            FileSystemHost::new_with_options(FileSystemParams::default_params(vp), fs)
                .map_err(|e| format!("WinFsp could not create the file system: {e}"))?;
        host.mount(format!("{drive}:"))
            .map_err(|e| format!("could not mount {drive}: ({e})"))?;
        // A small fixed thread pool: enough parallelism for Explorer, without
        // one thread per CPU core per mount.
        // On error, dropping `host` removes the mount point again.
        if let Err(e) = host.start_with_threads(4) {
            return Err(format!("could not start the file system: {e}"));
        }
        log::info!("mounted {} on {drive}:", profile.display_name());
        self.mounts.lock().insert(
            profile.id,
            Active {
                remote,
                host,
                share,
            },
        );
        Ok(drive)
    }

    #[cfg(not(windows))]
    fn start_host(&self, profile: &ServerProfile, remote: Arc<Remote>) -> Result<char, String> {
        // Development builds on other platforms can still test the connection.
        let _ = remote;
        Err(format!(
            "Connected to {} successfully, but mounting drives is only available on Windows.",
            profile.host
        ))
    }

    pub fn unmount(self: &Arc<Self>, id: u64) {
        let Some(active) = self.mounts.lock().remove(&id) else {
            return;
        };
        self.emit(id, MountStatus::Unmounting);
        let this = self.clone();
        self.rt.spawn(async move {
            let remote = active.remote.clone();
            // Stopping the dispatcher waits for in-flight operations: blocking pool.
            let _ = tokio::task::spawn_blocking(move || Self::stop_host(active)).await;
            let _ = tokio::time::timeout(Duration::from_secs(3), remote.close()).await;
            this.emit(id, MountStatus::Idle);
        });
    }

    /// Synchronously unmount everything (used at exit, from a non-runtime thread).
    pub fn unmount_all(&self) {
        let all: Vec<Active> = self.mounts.lock().drain().map(|(_, a)| a).collect();
        for a in all {
            let remote = a.remote.clone();
            Self::stop_host(a);
            self.rt.block_on(async {
                let _ = tokio::time::timeout(Duration::from_secs(2), remote.close()).await;
            });
        }
    }

    /// Dropping the WinFsp host removes the drive letter, stops the dispatcher
    /// (waiting for in-flight operations) and frees the file system.
    fn stop_host(active: Active) {
        drop(active);
    }
}

/// Returns why drives can't be mounted on this machine, or `None` if they can.
#[cfg(windows)]
pub fn platform_check() -> Option<String> {
    // WinFsp installs its DLL in "<InstallDir>\bin", which is not on the DLL
    // search path. Load it from there first; afterwards the delay-loaded
    // imports and `winfsp_init` resolve to the already-loaded module.
    let preloaded = winfsp_dll::load_from_install_dir();
    match winfsp::winfsp_init() {
        Ok(_) => None,
        Err(_) => {
            log::error!("WinFsp not found ({preloaded})");
            Some(format!(
                "WinFsp could not be loaded ({preloaded}). Run the DiskMount SFTP setup \
                 again (it includes WinFsp), or install WinFsp from https://winfsp.dev/rel/, \
                 then restart the app to mount drives."
            ))
        }
    }
}

#[cfg(windows)]
mod winfsp_dll {
    use windows::Win32::System::LibraryLoader::LoadLibraryW;
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::{HSTRING, PCWSTR, w};

    const DLL: &str = if cfg!(target_arch = "aarch64") {
        "winfsp-a64.dll"
    } else if cfg!(target_arch = "x86") {
        "winfsp-x86.dll"
    } else {
        "winfsp-x64.dll"
    };

    fn install_dir(subkey: PCWSTR) -> Option<String> {
        let mut buf = [0u16; 1024];
        let mut size = (buf.len() * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                subkey,
                w!("InstallDir"),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        if status.is_err() {
            return None;
        }
        let len = (size as usize / 2).saturating_sub(1); // drop the terminating NUL
        let dir = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
        (!dir.trim().is_empty()).then_some(dir)
    }

    /// Candidate folders holding the WinFsp DLL, most authoritative first.
    fn candidates() -> Vec<String> {
        let mut dirs: Vec<String> = [w!("SOFTWARE\\WOW6432Node\\WinFsp"), w!("SOFTWARE\\WinFsp")]
            .into_iter()
            .filter_map(install_dir)
            .collect();
        for var in ["ProgramFiles(x86)", "ProgramFiles"] {
            if let Ok(pf) = std::env::var(var) {
                dirs.push(format!("{pf}\\WinFsp"));
            }
        }
        dirs.into_iter()
            .map(|d| format!("{}\\bin\\{DLL}", d.trim_end_matches(['\\', '/'])))
            .collect()
    }

    /// Returns a short description of what happened, for logs and the UI.
    pub fn load_from_install_dir() -> String {
        let candidates = candidates();
        for path in &candidates {
            if !std::path::Path::new(path).exists() {
                continue;
            }
            match unsafe { LoadLibraryW(&HSTRING::from(path.as_str())) } {
                Ok(_) => {
                    log::info!("loaded WinFsp from {path}");
                    return format!("loaded {path}");
                }
                Err(e) => {
                    log::error!("found {path} but could not load it: {e}");
                    return format!("found {path} but could not load it: {}", e.message());
                }
            }
        }
        format!("{DLL} not found in {}", candidates.join(", "))
    }
}

#[cfg(not(windows))]
pub fn platform_check() -> Option<String> {
    None
}

/// Free drive letters, in alphabetical order (D..Z).
#[cfg(windows)]
pub fn free_drive_letters() -> Vec<char> {
    let used = unsafe { windows::Win32::Storage::FileSystem::GetLogicalDrives() };
    (b'D'..=b'Z')
        .filter(|c| used & (1 << (c - b'A')) == 0)
        .map(|c| c as char)
        .collect()
}

#[cfg(not(windows))]
pub fn free_drive_letters() -> Vec<char> {
    (b'D'..=b'Z').map(|c| c as char).collect()
}

/// A UNC-safe share name for the network-drive prefix.
#[cfg_attr(not(windows), allow(dead_code))]
fn share_name(name: &str, id: u64) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if s.trim_matches('_').is_empty() {
        format!("server{id}")
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn share_names() {
        assert_eq!(super::share_name("My Server!", 3), "My_Server_");
        assert_eq!(super::share_name("???", 7), "server7");
    }
}
