//! Connection passwords kept in the OS credential store.
//!
//! macOS uses a generic Keychain item, Windows a Credential Manager entry.
//! Other targets report the store as unavailable and the app connects with a
//! typed password only. The account name is a digest of the profile's cache
//! directory and the record id, so the keychain does not list device ids.

use std::path::Path;

/// Keychain service / Credential Manager target prefix.
const SERVICE: &str = "CaCrRemote Connection";
const TARGET_PREFIX: &str = "CaCrRemote/Connection/";
/// Bounds from the C++ store plus room for a LAN binding.
const MAX_SECRET_BYTES: usize = 1024;

/// A credential in memory; the buffer is overwritten when it drops.
pub struct Secret(String);

impl Secret {
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        // SAFETY: the string is owned here and no references outlive `drop`;
        // volatile writes stop the compiler from eliding the wipe.
        unsafe {
            for byte in self.0.as_bytes_mut() {
                std::ptr::write_volatile(byte, 0);
            }
        }
    }
}

/// A stable, opaque account name for one record in one profile.
pub fn target(scope: &Path, id: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    digest.update(scope.to_string_lossy().as_bytes());
    digest.update(b"/");
    digest.update(id.as_bytes());
    let mut name = String::from(TARGET_PREFIX);
    for byte in digest.finalize() {
        use std::fmt::Write;
        let _ = write!(name, "{byte:02x}");
    }
    name
}

/// True when the platform can store credentials.
pub fn available() -> bool {
    platform::available()
}

/// The stored value for `target`, bounded like the native store.
pub fn load(target: &str) -> Option<Secret> {
    let bytes = platform::load(target)?;
    if bytes.is_empty() || bytes.len() > MAX_SECRET_BYTES {
        return None;
    }
    String::from_utf8(bytes).ok().map(Secret::new)
}

pub fn save(target: &str, secret: &Secret) -> bool {
    let bytes = secret.expose().as_bytes();
    !bytes.is_empty() && bytes.len() <= MAX_SECRET_BYTES && platform::save(target, bytes)
}

/// Deletes an entry; an already absent entry counts as removed.
pub fn remove(target: &str) -> bool {
    platform::remove(target)
}

#[cfg(target_os = "macos")]
mod platform {
    use security_framework::passwords::{
        delete_generic_password, get_generic_password, set_generic_password,
    };
    use security_framework_sys::base::errSecItemNotFound;

    use super::SERVICE;

    pub fn available() -> bool {
        true
    }

    pub fn load(target: &str) -> Option<Vec<u8>> {
        get_generic_password(SERVICE, target).ok()
    }

    pub fn save(target: &str, value: &[u8]) -> bool {
        set_generic_password(SERVICE, target, value).is_ok()
    }

    pub fn remove(target: &str) -> bool {
        match delete_generic_password(SERVICE, target) {
            Ok(()) => true,
            Err(error) => error.code() == errSecItemNotFound,
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;

    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
    use windows_sys::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };

    use super::SERVICE;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn available() -> bool {
        true
    }

    pub fn load(target: &str) -> Option<Vec<u8>> {
        let name = wide(&format!("{SERVICE}/{target}"));
        let mut item: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `name` is NUL-terminated and `item` is ours on success.
        if unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut item) } == 0 {
            return None;
        }
        let credential = unsafe { &*item };
        let size = credential.CredentialBlobSize as usize;
        let value = if size > 0 && !credential.CredentialBlob.is_null() {
            // SAFETY: the blob is `size` bytes and owned by the credential.
            Some(unsafe { std::slice::from_raw_parts(credential.CredentialBlob, size).to_vec() })
        } else {
            None
        };
        // SAFETY: `item` came from CredReadW.
        unsafe { CredFree(item.cast::<c_void>()) };
        value
    }

    pub fn save(target: &str, value: &[u8]) -> bool {
        let mut name = wide(&format!("{SERVICE}/{target}"));
        let mut blob = value.to_vec();
        // SAFETY: an all-zero CREDENTIALW is the documented empty value.
        let mut credential: CREDENTIALW = unsafe { std::mem::zeroed() };
        credential.Type = CRED_TYPE_GENERIC;
        credential.TargetName = name.as_mut_ptr();
        credential.Persist = CRED_PERSIST_LOCAL_MACHINE;
        credential.CredentialBlobSize = blob.len() as u32;
        credential.CredentialBlob = blob.as_mut_ptr();
        // SAFETY: every pointer in `credential` stays valid for the call.
        unsafe { CredWriteW(&credential, 0) != 0 }
    }

    pub fn remove(target: &str) -> bool {
        let name = wide(&format!("{SERVICE}/{target}"));
        // SAFETY: `name` is NUL-terminated.
        unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) != 0 }
        || unsafe { GetLastError() } == ERROR_NOT_FOUND
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    pub fn available() -> bool {
        false
    }

    pub fn load(_target: &str) -> Option<Vec<u8>> {
        None
    }

    pub fn save(_target: &str, _value: &[u8]) -> bool {
        false
    }

    pub fn remove(_target: &str) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_are_stable_per_profile_and_hide_the_id() {
        let scope = Path::new("/tmp/profile-a");
        let name = target(scope, "123456789");
        assert_eq!(name, target(scope, "123456789"));
        assert!(name.starts_with(TARGET_PREFIX));
        assert!(!name.contains("123456789"));
        assert_ne!(name, target(scope, "987654321"));
        assert_ne!(name, target(Path::new("/tmp/profile-b"), "123456789"));
    }

    #[test]
    fn empty_or_oversized_secrets_never_reach_the_store() {
        assert!(!save("unused-target", &Secret::new("")));
        assert!(!save(
            "unused-target",
            &Secret::new("x".repeat(MAX_SECRET_BYTES + 1))
        ));
    }

    /// The real store needs an unlocked user session; a headless runner may
    /// refuse the write, which is not a product failure.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_keychain_round_trips_a_connection_secret() {
        let name = format!(
            "CaCrRemote/Connection/test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or_default()
        );
        if !save(&name, &Secret::new("Abc123")) {
            eprintln!("keychain unavailable; skipping round trip");
            return;
        }
        assert_eq!(
            load(&name).map(|secret| secret.expose().to_string()),
            Some("Abc123".into())
        );
        assert!(remove(&name));
        assert!(load(&name).is_none());
        // An already absent item still counts as removed.
        assert!(remove(&name));
    }
}
