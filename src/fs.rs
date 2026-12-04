//! WinFsp file system that serves a remote SFTP directory as a Windows drive.
//!
//! Design notes for low CPU/RAM use:
//! * Opening a file does not open it on the server. Explorer opens files just
//!   to read their attributes, so the SFTP handle is created lazily on the first
//!   read or write.
//! * Metadata (including "file does not exist") is cached briefly (`MetaCache`),
//!   and the Windows cache manager is allowed to cache file data
//!   (`file_info_timeout`), so repeated reads never reach the network.
//! * WinFsp runs a small, fixed pool of dispatcher threads; network I/O is driven
//!   by a 2-thread tokio runtime shared by all mounts.

use crate::cache::{Lookup, MetaCache, parent_of};
use crate::remote::{Meta, Remote, RemoteError, RemoteFile, VolumeStats};
use parking_lot::Mutex;
use russh_sftp::protocol::OpenFlags;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{
    HLOCAL, LocalFree, NTSTATUS, STATUS_ACCESS_DENIED, STATUS_DIRECTORY_NOT_EMPTY,
    STATUS_END_OF_FILE, STATUS_FILE_IS_A_DIRECTORY, STATUS_NOT_A_DIRECTORY, STATUS_NOT_SUPPORTED,
    STATUS_OBJECT_NAME_COLLISION, STATUS_OBJECT_NAME_INVALID, STATUS_OBJECT_NAME_NOT_FOUND,
    STATUS_UNEXPECTED_NETWORK_ERROR, STATUS_UNSUCCESSFUL,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::PSECURITY_DESCRIPTOR;
use windows::core::w;
use winfsp::filesystem::{
    DirBuffer, DirInfo, DirMarker, FileInfo, FileSecurity, FileSystemContext, OpenFileInfo,
    VolumeInfo, WideNameInfo,
};
use winfsp::{FspError, U16CStr};

const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
const FILE_WRITE_DATA: u32 = 0x0002;
const FILE_APPEND_DATA: u32 = 0x0004;

const FILE_ATTRIBUTE_READONLY: u32 = 0x01;
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x02;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;

const CLEANUP_DELETE: u32 = 0x01;

const EPOCH_DIFF_SECS: u64 = 11_644_473_600;

type FsResult<T> = winfsp::Result<T>;

fn status(s: NTSTATUS) -> FspError {
    FspError::NTSTATUS(s.0)
}

fn map_err(e: RemoteError) -> FspError {
    let s = match e {
        RemoteError::NotFound => STATUS_OBJECT_NAME_NOT_FOUND,
        RemoteError::PermissionDenied
        | RemoteError::AuthFailed
        | RemoteError::HostKeyMismatch { .. } => STATUS_ACCESS_DENIED,
        RemoteError::AlreadyExists => STATUS_OBJECT_NAME_COLLISION,
        RemoteError::NotEmpty => STATUS_DIRECTORY_NOT_EMPTY,
        RemoteError::Unsupported => STATUS_NOT_SUPPORTED,
        RemoteError::Connection(ref m) => {
            log::warn!("network error: {m}");
            STATUS_UNEXPECTED_NETWORK_ERROR
        }
        RemoteError::Failure(ref m) => {
            log::warn!("server failure: {m}");
            STATUS_UNSUCCESSFUL
        }
    };
    status(s)
}

fn unix_to_filetime(secs: u32) -> u64 {
    (secs as u64 + EPOCH_DIFF_SECS) * 10_000_000
}

fn filetime_to_unix(ft: u64) -> Option<u32> {
    if ft == 0 {
        return None;
    }
    (ft / 10_000_000)
        .checked_sub(EPOCH_DIFF_SECS)
        .and_then(|s| u32::try_from(s).ok())
}

fn now_unix() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0)
}

/// "\dir\file" -> "dir/file"; "\" -> "".
fn to_rel(name: &U16CStr) -> FsResult<String> {
    let s = String::from_utf16(name.as_slice()).map_err(|_| status(STATUS_OBJECT_NAME_INVALID))?;
    Ok(s.trim_matches('\\').replace('\\', "/"))
}

fn path_hash(rel: &str) -> u64 {
    // FNV-1a: stable, cheap, good enough for a file index number.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in rel.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Per-open-handle state.
pub struct Node {
    rel: Mutex<String>,
    is_dir: bool,
    meta: Mutex<Meta>,
    file: Mutex<Option<RemoteFile>>,
    want_write: bool,
    dirty: AtomicBool,
    dir_buffer: DirBuffer,
}

impl Node {
    fn new(rel: String, meta: Meta, want_write: bool) -> Self {
        Node {
            rel: Mutex::new(rel),
            is_dir: meta.is_dir,
            meta: Mutex::new(meta),
            file: Mutex::new(None),
            want_write,
            dirty: AtomicBool::new(false),
            dir_buffer: DirBuffer::new(),
        }
    }

    fn rel(&self) -> String {
        self.rel.lock().clone()
    }
}

pub struct SftpFs {
    remote: Arc<Remote>,
    rt: tokio::runtime::Handle,
    cache: MetaCache,
    read_only: bool,
    label: String,
    security_descriptor: Vec<u8>,
    volume: Mutex<Option<(Instant, Option<VolumeStats>)>>,
}

impl SftpFs {
    pub fn new(
        remote: Arc<Remote>,
        rt: tokio::runtime::Handle,
        cache_ttl: Duration,
        read_only: bool,
        label: String,
    ) -> Self {
        SftpFs {
            remote,
            rt,
            cache: MetaCache::new(cache_ttl),
            read_only,
            label,
            security_descriptor: default_security_descriptor(),
            volume: Mutex::new(None),
        }
    }

    fn block_on<F: Future>(&self, f: F) -> F::Output {
        self.rt.block_on(f)
    }

    fn meta(&self, rel: &str) -> FsResult<Meta> {
        match self.cache.lookup(rel) {
            Lookup::Hit(m) => return Ok(m),
            Lookup::Missing => return Err(status(STATUS_OBJECT_NAME_NOT_FOUND)),
            Lookup::Unknown => {}
        }
        match self.block_on(self.remote.stat(rel)) {
            Ok(m) => {
                self.cache.put(rel, Some(m));
                Ok(m)
            }
            Err(RemoteError::NotFound) => {
                self.cache.put(rel, None);
                Err(status(STATUS_OBJECT_NAME_NOT_FOUND))
            }
            Err(e) => Err(map_err(e)),
        }
    }

    fn attributes(&self, rel: &str, m: &Meta) -> u32 {
        let mut a = 0;
        if m.is_dir {
            a |= FILE_ATTRIBUTE_DIRECTORY;
        } else if self.read_only || m.perms & 0o222 == 0 {
            a |= FILE_ATTRIBUTE_READONLY;
        }
        let name = parent_of(rel).1;
        if name.starts_with('.') && name.len() > 1 {
            a |= FILE_ATTRIBUTE_HIDDEN;
        }
        if a == 0 { FILE_ATTRIBUTE_NORMAL } else { a }
    }

    fn fill(&self, rel: &str, m: &Meta, fi: &mut FileInfo) {
        fi.file_attributes = self.attributes(rel, m);
        fi.reparse_tag = 0;
        fi.file_size = if m.is_dir { 0 } else { m.size };
        fi.allocation_size = fi.file_size.div_ceil(4096) * 4096;
        fi.creation_time = unix_to_filetime(m.mtime);
        fi.last_access_time = unix_to_filetime(m.atime);
        fi.last_write_time = unix_to_filetime(m.mtime);
        fi.change_time = unix_to_filetime(m.mtime);
        fi.index_number = path_hash(rel);
        fi.hard_links = 0;
        fi.ea_size = 0;
    }

    fn fill_node(&self, node: &Node, fi: &mut FileInfo) {
        let rel = node.rel();
        let m = *node.meta.lock();
        self.fill(&rel, &m, fi);
    }

    /// Get (lazily opening) a remote handle usable for reading or writing.
    fn handle(&self, node: &Node, write: bool) -> FsResult<RemoteFile> {
        let generation = self.remote.generation();
        if let Some(f) = node.file.lock().as_ref()
            && f.generation == generation
            && (!write || f.writable)
        {
            return Ok(f.clone());
        }
        let rel = node.rel();
        let rw = OpenFlags::READ | OpenFlags::WRITE;
        let f = if write {
            self.block_on(self.remote.open(&rel, rw))
        } else if node.want_write {
            // Opened for writing: open read-write up front to avoid a reopen,
            // but fall back to read-only if the server refuses.
            match self.block_on(self.remote.open(&rel, rw)) {
                Err(RemoteError::PermissionDenied) => {
                    self.block_on(self.remote.open(&rel, OpenFlags::READ))
                }
                r => r,
            }
        } else {
            self.block_on(self.remote.open(&rel, OpenFlags::READ))
        }
        .map_err(map_err)?;
        if let Some(old) = node.file.lock().replace(f.clone()) {
            self.close_later(old);
        }
        Ok(f)
    }

    fn close_later(&self, f: RemoteFile) {
        let remote = self.remote.clone();
        self.rt.spawn(async move { remote.close_file(&f).await });
    }

    fn check_writable(&self) -> FsResult<()> {
        if self.read_only {
            Err(status(STATUS_ACCESS_DENIED))
        } else {
            Ok(())
        }
    }
}

impl FileSystemContext for SftpFs {
    type FileContext = Node;

    fn get_security_by_name(
        &self,
        file_name: &U16CStr,
        security_descriptor: Option<&mut [c_void]>,
        _resolve_reparse_points: impl FnOnce(&U16CStr) -> Option<FileSecurity>,
    ) -> FsResult<FileSecurity> {
        let rel = to_rel(file_name)?;
        let m = self.meta(&rel)?;
        let sd = &self.security_descriptor;
        if let Some(buf) = security_descriptor
            && buf.len() >= sd.len()
        {
            // SAFETY: both regions are at least sd.len() bytes and do not overlap.
            unsafe {
                std::ptr::copy_nonoverlapping(sd.as_ptr(), buf.as_mut_ptr().cast::<u8>(), sd.len())
            };
        }
        Ok(FileSecurity {
            reparse: false,
            sz_security_descriptor: sd.len() as u64,
            attributes: self.attributes(&rel, &m),
        })
    }

    fn open(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        granted_access: u32,
        file_info: &mut OpenFileInfo,
    ) -> FsResult<Node> {
        let rel = to_rel(file_name)?;
        let m = self.meta(&rel)?;
        if m.is_dir && create_options & FILE_NON_DIRECTORY_FILE != 0 {
            return Err(status(STATUS_FILE_IS_A_DIRECTORY));
        }
        if !m.is_dir && create_options & FILE_DIRECTORY_FILE != 0 {
            return Err(status(STATUS_NOT_A_DIRECTORY));
        }
        let want_write =
            !self.read_only && granted_access & (FILE_WRITE_DATA | FILE_APPEND_DATA) != 0;
        self.fill(&rel, &m, file_info.as_mut());
        Ok(Node::new(rel, m, want_write))
    }

    fn close(&self, node: Node) {
        if let Some(f) = node.file.lock().take() {
            self.close_later(f);
        }
    }

    fn create(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        _granted_access: u32,
        _file_attributes: u32,
        _security_descriptor: Option<&[c_void]>,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        _extra_buffer_is_reparse_point: bool,
        file_info: &mut OpenFileInfo,
    ) -> FsResult<Node> {
        self.check_writable()?;
        let rel = to_rel(file_name)?;
        if rel.is_empty() {
            return Err(status(STATUS_OBJECT_NAME_COLLISION));
        }
        let now = now_unix();
        let is_dir = create_options & FILE_DIRECTORY_FILE != 0;
        let meta = Meta {
            is_dir,
            size: 0,
            mtime: now,
            atime: now,
            perms: if is_dir { 0o755 } else { 0o644 },
        };
        self.cache.invalidate(&rel);
        let node = if is_dir {
            self.block_on(self.remote.mkdir(&rel)).map_err(map_err)?;
            Node::new(rel.clone(), meta, false)
        } else {
            let flags = OpenFlags::READ | OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE;
            let f = match self.block_on(self.remote.open(&rel, flags)) {
                Err(RemoteError::Failure(m)) => {
                    // OpenSSH reports O_EXCL collisions as a generic failure.
                    if self.block_on(self.remote.stat(&rel)).is_ok() {
                        return Err(status(STATUS_OBJECT_NAME_COLLISION));
                    }
                    return Err(map_err(RemoteError::Failure(m)));
                }
                r => r.map_err(map_err)?,
            };
            let node = Node::new(rel.clone(), meta, true);
            *node.file.lock() = Some(f);
            node
        };
        self.cache.put(&rel, Some(meta));
        self.fill(&rel, &meta, file_info.as_mut());
        Ok(node)
    }

    fn cleanup(&self, node: &Node, _file_name: Option<&U16CStr>, flags: u32) {
        let rel = node.rel();
        if flags & CLEANUP_DELETE != 0 {
            if let Some(f) = node.file.lock().take() {
                self.close_later(f);
            }
            let r = if node.is_dir {
                self.block_on(self.remote.remove_dir(&rel))
            } else {
                self.block_on(self.remote.remove_file(&rel))
            };
            if let Err(e) = r {
                log::warn!("delete {rel} failed: {e}");
            }
            self.cache.invalidate_tree(&rel);
        } else if node.dirty.swap(false, Ordering::Relaxed) {
            self.cache.invalidate(&rel);
        }
    }

    fn flush(&self, node: Option<&Node>, file_info: &mut FileInfo) -> FsResult<()> {
        let Some(node) = node else { return Ok(()) };
        let f = node.file.lock().clone();
        if let Some(f) = f
            && f.writable
        {
            self.block_on(self.remote.fsync(&f)).map_err(map_err)?;
        }
        self.fill_node(node, file_info);
        Ok(())
    }

    fn get_file_info(&self, node: &Node, file_info: &mut FileInfo) -> FsResult<()> {
        self.fill_node(node, file_info);
        Ok(())
    }

    fn get_security(
        &self,
        _node: &Node,
        security_descriptor: Option<&mut [c_void]>,
    ) -> FsResult<u64> {
        let sd = &self.security_descriptor;
        if let Some(buf) = security_descriptor
            && buf.len() >= sd.len()
        {
            // SAFETY: see get_security_by_name.
            unsafe {
                std::ptr::copy_nonoverlapping(sd.as_ptr(), buf.as_mut_ptr().cast::<u8>(), sd.len())
            };
        }
        Ok(sd.len() as u64)
    }

    fn overwrite(
        &self,
        node: &Node,
        _file_attributes: u32,
        _replace_file_attributes: bool,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        file_info: &mut FileInfo,
    ) -> FsResult<()> {
        self.check_writable()?;
        let rel = node.rel();
        let f = self.handle(node, true)?;
        self.block_on(self.remote.truncate(&rel, Some(&f), 0))
            .map_err(map_err)?;
        {
            let mut m = node.meta.lock();
            m.size = 0;
            m.mtime = now_unix();
        }
        node.dirty.store(true, Ordering::Relaxed);
        self.cache.invalidate(&rel);
        self.fill_node(node, file_info);
        Ok(())
    }

    fn read_directory(
        &self,
        node: &Node,
        _pattern: Option<&U16CStr>,
        marker: DirMarker,
        buffer: &mut [u8],
    ) -> FsResult<u32> {
        // `acquire` succeeds only when the buffer must be (re)filled: on the
        // first call of an enumeration (no marker) or when it is empty.
        if let Ok(lock) = node.dir_buffer.acquire(marker.is_none(), None) {
            let rel = node.rel();
            let list = match self.cache.listing(&rel) {
                Some(l) => l,
                None => {
                    let l = Arc::new(self.block_on(self.remote.list_dir(&rel)).map_err(map_err)?);
                    self.cache.put_listing(&rel, l.clone());
                    l
                }
            };
            let mut di: DirInfo = DirInfo::new();
            if !rel.is_empty() {
                let me = *node.meta.lock();
                for dot in [".", ".."] {
                    di.reset();
                    di.set_name(dot)?;
                    self.fill(&rel, &me, di.file_info_mut());
                    lock.write(&mut di)?;
                }
            }
            let prefix = if rel.is_empty() {
                String::new()
            } else {
                format!("{rel}/")
            };
            for e in list.iter() {
                di.reset();
                if di.set_name(e.name.as_str()).is_err() {
                    continue; // name longer than 255 UTF-16 units
                }
                self.fill(&format!("{prefix}{}", e.name), &e.meta, di.file_info_mut());
                lock.write(&mut di)?;
            }
        }
        Ok(node.dir_buffer.read(marker, buffer))
    }

    fn rename(
        &self,
        node: &Node,
        _file_name: &U16CStr,
        new_file_name: &U16CStr,
        replace_if_exists: bool,
    ) -> FsResult<()> {
        self.check_writable()?;
        let from = node.rel();
        let to = to_rel(new_file_name)?;
        self.block_on(self.remote.rename(&from, &to, replace_if_exists))
            .map_err(|e| match e {
                RemoteError::AlreadyExists => status(STATUS_OBJECT_NAME_COLLISION),
                e => map_err(e),
            })?;
        self.cache.invalidate_tree(&from);
        self.cache.invalidate_tree(&to);
        *node.rel.lock() = to;
        Ok(())
    }

    fn set_basic_info(
        &self,
        node: &Node,
        _file_attributes: u32,
        _creation_time: u64,
        last_access_time: u64,
        last_write_time: u64,
        _last_change_time: u64,
        file_info: &mut FileInfo,
    ) -> FsResult<()> {
        let atime = filetime_to_unix(last_access_time);
        let mtime = filetime_to_unix(last_write_time);
        if !self.read_only && (atime.is_some() || mtime.is_some()) {
            let rel = node.rel();
            match self.block_on(self.remote.set_times(&rel, atime, mtime)) {
                Ok(()) => {
                    let mut m = node.meta.lock();
                    if let Some(a) = atime {
                        m.atime = a;
                    }
                    if let Some(t) = mtime {
                        m.mtime = t;
                    }
                    self.cache.invalidate(&rel);
                }
                // Timestamps are best effort (e.g. not the file owner).
                Err(e) => log::debug!("set times on {rel}: {e}"),
            }
        }
        self.fill_node(node, file_info);
        Ok(())
    }

    fn set_delete(&self, node: &Node, _file_name: &U16CStr, delete_file: bool) -> FsResult<()> {
        if !delete_file {
            return Ok(());
        }
        self.check_writable()?;
        if node.is_dir {
            let rel = node.rel();
            let list = self.block_on(self.remote.list_dir(&rel)).map_err(map_err)?;
            if !list.is_empty() {
                return Err(status(STATUS_DIRECTORY_NOT_EMPTY));
            }
        }
        Ok(())
    }

    fn set_file_size(
        &self,
        node: &Node,
        new_size: u64,
        set_allocation_size: bool,
        file_info: &mut FileInfo,
    ) -> FsResult<()> {
        let current = node.meta.lock().size;
        // Allocation size only matters if it would cut the file short.
        if !set_allocation_size || new_size < current {
            self.check_writable()?;
            let rel = node.rel();
            let f = self.handle(node, true)?;
            self.block_on(self.remote.truncate(&rel, Some(&f), new_size))
                .map_err(map_err)?;
            node.meta.lock().size = new_size;
            node.dirty.store(true, Ordering::Relaxed);
            self.cache.invalidate(&rel);
        }
        self.fill_node(node, file_info);
        Ok(())
    }

    fn read(&self, node: &Node, buffer: &mut [u8], offset: u64) -> FsResult<u32> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let f = self.handle(node, false)?;
        let n = match self.block_on(self.remote.read_at(&f, offset, buffer)) {
            // The connection was re-established: reopen the file and retry once.
            Err(RemoteError::Connection(_)) => {
                let f = self.handle(node, false)?;
                self.block_on(self.remote.read_at(&f, offset, buffer))
            }
            r => r,
        }
        .map_err(map_err)?;
        if n == 0 {
            return Err(status(STATUS_END_OF_FILE));
        }
        Ok(n as u32)
    }

    fn write(
        &self,
        node: &Node,
        buffer: &[u8],
        offset: u64,
        write_to_eof: bool,
        constrained_io: bool,
        file_info: &mut FileInfo,
    ) -> FsResult<u32> {
        self.check_writable()?;
        let size = node.meta.lock().size;
        let offset = if write_to_eof { size } else { offset };
        let mut data = buffer;
        if constrained_io {
            // Paging I/O must not extend the file.
            if offset >= size {
                self.fill_node(node, file_info);
                return Ok(0);
            }
            data = &data[..data.len().min((size - offset) as usize)];
        }
        let f = self.handle(node, true)?;
        match self.block_on(self.remote.write_at(&f, offset, data)) {
            Err(RemoteError::Connection(_)) => {
                let f = self.handle(node, true)?;
                self.block_on(self.remote.write_at(&f, offset, data))
            }
            r => r,
        }
        .map_err(map_err)?;
        {
            let mut m = node.meta.lock();
            m.size = m.size.max(offset + data.len() as u64);
            m.mtime = now_unix();
        }
        node.dirty.store(true, Ordering::Relaxed);
        self.fill_node(node, file_info);
        Ok(data.len() as u32)
    }

    fn get_volume_info(&self, out: &mut VolumeInfo) -> FsResult<()> {
        let stats = {
            let cached = *self.volume.lock();
            match cached {
                Some((t, s)) if t.elapsed() < Duration::from_secs(30) => s,
                _ => {
                    let s = self.block_on(self.remote.volume_stats());
                    *self.volume.lock() = Some((Instant::now(), s));
                    s
                }
            }
        };
        let s = stats.unwrap_or(VolumeStats {
            total: 1 << 40,
            free: 1 << 40,
        });
        out.total_size = s.total;
        out.free_size = s.free;
        out.set_volume_label(&self.label);
        Ok(())
    }

    fn set_volume_label(&self, _volume_label: &U16CStr, out: &mut VolumeInfo) -> FsResult<()> {
        self.get_volume_info(out)
    }
}

/// Owner: Administrators; full access for SYSTEM, Administrators and Everyone.
/// Real permissions are enforced by the SFTP server.
fn default_security_descriptor() -> Vec<u8> {
    let mut psd = PSECURITY_DESCRIPTOR::default();
    let mut len = 0u32;
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;WD)"),
            SDDL_REVISION_1,
            &mut psd,
            Some(&mut len),
        )
        .is_err()
        {
            return Vec::new();
        }
        let bytes = std::slice::from_raw_parts(psd.0 as *const u8, len as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(psd.0)));
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_roundtrip() {
        assert_eq!(
            filetime_to_unix(unix_to_filetime(1_700_000_000)),
            Some(1_700_000_000)
        );
        assert_eq!(filetime_to_unix(0), None);
    }
}
