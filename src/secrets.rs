//! Password / passphrase storage in the Windows Credential Manager.
//! On other platforms (development builds only) secrets live in memory.

const PREFIX: &str = "DiskMountSFTP:server:";

#[cfg(windows)]
mod imp {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::Security::Credentials::{
        CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW,
        CredFree, CredReadW, CredWriteW,
    };
    use windows::core::{HSTRING, PWSTR};

    pub fn set(target: &str, secret: &str) -> Result<(), String> {
        let target_w = HSTRING::from(target);
        let mut blob: Vec<u8> = secret.as_bytes().to_vec();
        let cred = CREDENTIALW {
            Flags: CRED_FLAGS(0),
            Type: CRED_TYPE_GENERIC,
            TargetName: PWSTR(target_w.as_ptr() as *mut u16),
            Comment: PWSTR::null(),
            LastWritten: FILETIME::default(),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: std::ptr::null_mut(),
            TargetAlias: PWSTR::null(),
            UserName: PWSTR::null(),
        };
        let res = unsafe { CredWriteW(&cred, 0) };
        blob.iter_mut().for_each(|b| *b = 0);
        res.map_err(|e| e.message())
    }

    pub fn get(target: &str) -> Option<String> {
        let target_w = HSTRING::from(target);
        let mut out: *mut CREDENTIALW = std::ptr::null_mut();
        unsafe {
            CredReadW(&target_w, CRED_TYPE_GENERIC, None, &mut out).ok()?;
            let cred = &*out;
            let bytes =
                std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize);
            let s = String::from_utf8_lossy(bytes).into_owned();
            CredFree(out as *const _);
            Some(s)
        }
    }

    pub fn delete(target: &str) {
        let target_w = HSTRING::from(target);
        unsafe {
            let _ = CredDeleteW(&target_w, CRED_TYPE_GENERIC, None);
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use parking_lot::Mutex;
    use std::collections::HashMap;
    use std::sync::LazyLock;

    static STORE: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);

    pub fn set(target: &str, secret: &str) -> Result<(), String> {
        STORE.lock().insert(target.to_string(), secret.to_string());
        Ok(())
    }
    pub fn get(target: &str) -> Option<String> {
        STORE.lock().get(target).cloned()
    }
    pub fn delete(target: &str) {
        STORE.lock().remove(target);
    }
}

fn target(id: u64) -> String {
    format!("{PREFIX}{id}")
}

pub fn set_secret(id: u64, secret: &str) -> Result<(), String> {
    if secret.is_empty() {
        imp::delete(&target(id));
        Ok(())
    } else {
        imp::set(&target(id), secret)
    }
}

pub fn get_secret(id: u64) -> Option<String> {
    imp::get(&target(id))
}

pub fn delete_secret(id: u64) {
    imp::delete(&target(id))
}
