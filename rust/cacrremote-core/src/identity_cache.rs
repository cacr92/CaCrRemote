//! `common/credential_cache.h` + `gui/features/settings/settings_manager.*`:
//! the fixed-layout identity cache.
//!
//! v3 adds the self-hosted identity and a pending credential-change record to
//! the v2 layout; v1 and v2 are still written for older installations. Files
//! are written atomically with mode 0600.
//!
//! shortcut: the Linux encrypted-cache generation and the Windows shared
//! identity publish are platform units; reads here expect the plain layout the
//! macOS and Windows builds write.

use std::path::Path;

use crate::private_file;

const MAGIC: u32 = 0x3344_4358;
const VERSION: u32 = 3;

pub const CACHE_V1_FILE: &str = "secure_cache.enc";
pub const CACHE_V2_FILE: &str = "secure_cache_v2.enc";
pub const CACHE_V3_FILE: &str = "secure_cache_v3.enc";

const V1_SIZE: usize = 72;
const V2_SIZE: usize = 88;
const V3_SIZE: usize = 448;
const V3_CHECKSUM: usize = 444;

// CacheV2 offsets (v1 shares the prefix).
const V2_LOGIN: usize = 0;
const V2_LOGIN_LEN: usize = 17;
const V2_LANGUAGE: usize = 20;
const V2_QUALITY: usize = 24;
const V2_FRAME_RATE: usize = 28;
const V2_FORMAT: usize = 32;
const V2_HARDWARE: usize = 36;
const V2_TURN: usize = 37;
const V2_SRTP: usize = 38;
const V2_KEY: usize = 39;
const V2_IV: usize = 55;
const V2_SELF_HOSTED: usize = 71;
const V2_SELF_HOSTED_LEN: usize = 17;

// CacheV3 tail after the embedded CacheV2 at 8..96.
const V3_BASE: usize = 8;
const V3_PENDING_IDENTITY: usize = 96;
const V3_PENDING_IDENTITY_LEN: usize = 17;
const V3_PENDING_HOST: usize = 113;
const V3_PENDING_HOST_LEN: usize = 256;
const V3_PENDING_PORT: usize = 372;
const V3_PENDING_SELF_HOSTED: usize = 376;
const V3_PENDING_REQUEST: usize = 377;
const V3_PENDING_REQUEST_LEN: usize = 64;

/// Resumable credential change; the server accepted it but the local identity
/// has not been switched yet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PendingPasswordChange {
    pub identity: String,
    pub server_host: String,
    pub server_port: i32,
    pub self_hosted: bool,
    pub request_id: String,
}

/// Login identity plus the pending change and legacy layout slots.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdentityCache {
    /// `client_id@credential` for the public signaling service.
    pub login_identity: String,
    pub self_hosted_id: String,
    pub key: [u8; 16],
    pub iv: [u8; 16],
    pub language: i32,
    pub video_encode_format: i32,
    /// Reserved legacy slots, preserved so a rewrite keeps older readers valid.
    pub legacy_quality: i32,
    pub legacy_frame_rate: i32,
    pub legacy_hardware: bool,
    pub enable_turn: bool,
    pub enable_srtp: bool,
    pub pending: PendingPasswordChange,
}

impl IdentityCache {
    /// v3, then v2; a v2-only cache is upgraded in place. Unreadable or invalid
    /// files yield an empty cache, matching the desktop's ignore-and-continue.
    pub fn load(directory: &Path) -> Self {
        if let Some(bytes) = read_prefix(&directory.join(CACHE_V3_FILE), V3_SIZE) {
            if let Some(cache) = decode_v3(&bytes) {
                return cache;
            }
        }
        let Some(bytes) = read_prefix(&directory.join(CACHE_V2_FILE), V2_SIZE) else {
            return Self::default();
        };
        let mut cache = decode_v2(&bytes);
        cache.pending = PendingPasswordChange::default();
        // A readable v2 identity is migrated forward so the next launch reads v3.
        let _ = cache.save(directory);
        cache
    }

    /// Writes all three generations; only v3 failure changes the result.
    pub fn save(&self, directory: &Path) -> bool {
        if private_file::ensure_directory(directory, true).is_err() {
            return false;
        }
        let v3 = private_file::write_bytes(&directory.join(CACHE_V3_FILE), &encode_v3(self));
        let _ = private_file::write_bytes(&directory.join(CACHE_V2_FILE), &encode_v2(self));
        let _ = private_file::write_bytes(&directory.join(CACHE_V1_FILE), &encode_v1(self));
        v3.is_ok()
    }

    pub fn active_identity(&self, self_hosted: bool) -> &str {
        if self_hosted {
            &self.self_hosted_id
        } else {
            &self.login_identity
        }
    }

    /// Accepts only the service-assigned shape: nine digits, `@`, six bytes.
    pub fn apply_host_identity(&mut self, identity: &str, self_hosted: bool) -> bool {
        let bytes = identity.as_bytes();
        if bytes.len() != 16 || bytes[9] != b'@' || !bytes[..9].iter().all(u8::is_ascii_digit) {
            return false;
        }
        self.activate(identity, self_hosted);
        true
    }

    /// Stores a credential the server accepted. An unresolved, different
    /// change is never overwritten.
    pub fn stage_pending_change(
        &mut self,
        directory: &Path,
        identity: &str,
        self_hosted: bool,
        server_host: &str,
        server_port: i32,
        request_id: &str,
    ) -> bool {
        if identity.is_empty()
            || identity.len() >= V3_PENDING_IDENTITY_LEN
            || server_host.is_empty()
            || server_host.len() >= V3_PENDING_HOST_LEN
            || server_port <= 0
            || request_id.is_empty()
            || request_id.len() >= V3_PENDING_REQUEST_LEN
        {
            return false;
        }
        let pending = &self.pending;
        if !pending.identity.is_empty()
            && (pending.self_hosted != self_hosted
                || pending.server_port != server_port
                || pending.server_host != server_host
                || pending.request_id != request_id)
        {
            return false;
        }
        let previous = self.clone();
        self.pending = PendingPasswordChange {
            identity: identity.to_string(),
            server_host: server_host.to_string(),
            server_port,
            self_hosted,
            request_id: request_id.to_string(),
        };
        if !self.save(directory) {
            *self = previous;
            return false;
        }
        true
    }

    /// The pending identity when it targets this server exactly.
    pub fn pending_identity(
        &self,
        self_hosted: bool,
        server_host: &str,
        server_port: i32,
    ) -> Option<(&str, &str)> {
        let pending = &self.pending;
        (!pending.identity.is_empty()
            && pending.self_hosted == self_hosted
            && pending.server_port == server_port
            && pending.server_host == server_host)
            .then_some((pending.identity.as_str(), pending.request_id.as_str()))
    }

    /// Activates the pending identity and clears the record; the old record is
    /// kept in memory when persistence fails.
    pub fn promote_pending_change(&mut self, directory: &Path) -> bool {
        if self.pending.identity.is_empty() {
            return true;
        }
        let previous = self.clone();
        let PendingPasswordChange {
            identity,
            self_hosted,
            ..
        } = self.pending.clone();
        self.activate(&identity, self_hosted);
        self.pending = PendingPasswordChange::default();
        if !self.save(directory) {
            *self = previous;
            return false;
        }
        true
    }

    pub fn clear_pending_change(&mut self, directory: &Path) -> bool {
        if self.pending.identity.is_empty() {
            return true;
        }
        let previous = self.clone();
        self.pending = PendingPasswordChange::default();
        if !self.save(directory) {
            *self = previous;
            return false;
        }
        true
    }

    fn activate(&mut self, identity: &str, self_hosted: bool) {
        if self_hosted {
            self.self_hosted_id = identity.to_string();
        } else {
            self.login_identity = identity.to_string();
        }
    }
}

/// The desktop reads exactly the record size and ignores trailing bytes.
fn read_prefix(path: &Path, size: usize) -> Option<Vec<u8>> {
    let mut bytes = std::fs::read(path).ok()?;
    if bytes.len() < size {
        return None;
    }
    bytes.truncate(size);
    Some(bytes)
}

/// FNV-1a over the struct up to the checksum field.
fn checksum(bytes: &[u8]) -> u32 {
    bytes.iter().fold(2166136261u32, |hash, byte| {
        (hash ^ u32::from(*byte)).wrapping_mul(16777619)
    })
}

fn put_string(buffer: &mut [u8], offset: usize, width: usize, value: &str) {
    let value = value.as_bytes();
    let length = value.len().min(width - 1);
    buffer[offset..offset + length].copy_from_slice(&value[..length]);
}

fn get_string(buffer: &[u8], offset: usize, width: usize) -> String {
    let field = &buffer[offset..offset + width];
    let end = field.iter().position(|byte| *byte == 0).unwrap_or(width);
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn put_u32(buffer: &mut [u8], offset: usize, value: u32) {
    buffer[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn get_u32(buffer: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(buffer[offset..offset + 4].try_into().expect("four bytes"))
}

fn get_i32(buffer: &[u8], offset: usize) -> i32 {
    get_u32(buffer, offset) as i32
}

fn encode_base(cache: &IdentityCache) -> [u8; V2_SIZE] {
    let mut buffer = [0u8; V2_SIZE];
    put_string(&mut buffer, V2_LOGIN, V2_LOGIN_LEN, &cache.login_identity);
    put_u32(&mut buffer, V2_LANGUAGE, cache.language as u32);
    put_u32(&mut buffer, V2_QUALITY, cache.legacy_quality as u32);
    put_u32(&mut buffer, V2_FRAME_RATE, cache.legacy_frame_rate as u32);
    put_u32(&mut buffer, V2_FORMAT, cache.video_encode_format as u32);
    buffer[V2_HARDWARE] = u8::from(cache.legacy_hardware);
    buffer[V2_TURN] = u8::from(cache.enable_turn);
    buffer[V2_SRTP] = u8::from(cache.enable_srtp);
    buffer[V2_KEY..V2_KEY + 16].copy_from_slice(&cache.key);
    buffer[V2_IV..V2_IV + 16].copy_from_slice(&cache.iv);
    put_string(
        &mut buffer,
        V2_SELF_HOSTED,
        V2_SELF_HOSTED_LEN,
        &cache.self_hosted_id,
    );
    buffer
}

fn decode_base(buffer: &[u8]) -> IdentityCache {
    let mut key = [0u8; 16];
    key.copy_from_slice(&buffer[V2_KEY..V2_KEY + 16]);
    let mut iv = [0u8; 16];
    iv.copy_from_slice(&buffer[V2_IV..V2_IV + 16]);
    IdentityCache {
        login_identity: get_string(buffer, V2_LOGIN, V2_LOGIN_LEN),
        self_hosted_id: get_string(buffer, V2_SELF_HOSTED, V2_SELF_HOSTED_LEN),
        key,
        iv,
        language: get_i32(buffer, V2_LANGUAGE),
        video_encode_format: get_i32(buffer, V2_FORMAT),
        legacy_quality: get_i32(buffer, V2_QUALITY),
        legacy_frame_rate: get_i32(buffer, V2_FRAME_RATE),
        legacy_hardware: buffer[V2_HARDWARE] != 0,
        enable_turn: buffer[V2_TURN] != 0,
        enable_srtp: buffer[V2_SRTP] != 0,
        pending: PendingPasswordChange::default(),
    }
}

fn encode_v1(cache: &IdentityCache) -> [u8; V1_SIZE] {
    let base = encode_base(cache);
    let mut buffer = [0u8; V1_SIZE];
    buffer.copy_from_slice(&base[..V1_SIZE]);
    buffer
}

fn encode_v2(cache: &IdentityCache) -> [u8; V2_SIZE] {
    encode_base(cache)
}

fn decode_v2(buffer: &[u8]) -> IdentityCache {
    decode_base(buffer)
}

fn encode_v3(cache: &IdentityCache) -> [u8; V3_SIZE] {
    let mut buffer = [0u8; V3_SIZE];
    put_u32(&mut buffer, 0, MAGIC);
    put_u32(&mut buffer, 4, VERSION);
    buffer[V3_BASE..V3_BASE + V2_SIZE].copy_from_slice(&encode_base(cache));
    put_string(
        &mut buffer,
        V3_PENDING_IDENTITY,
        V3_PENDING_IDENTITY_LEN,
        &cache.pending.identity,
    );
    put_string(
        &mut buffer,
        V3_PENDING_HOST,
        V3_PENDING_HOST_LEN,
        &cache.pending.server_host,
    );
    put_u32(
        &mut buffer,
        V3_PENDING_PORT,
        cache.pending.server_port as u32,
    );
    buffer[V3_PENDING_SELF_HOSTED] = u8::from(cache.pending.self_hosted);
    put_string(
        &mut buffer,
        V3_PENDING_REQUEST,
        V3_PENDING_REQUEST_LEN,
        &cache.pending.request_id,
    );
    let digest = checksum(&buffer[..V3_CHECKSUM]);
    put_u32(&mut buffer, V3_CHECKSUM, digest);
    buffer
}

fn decode_v3(buffer: &[u8]) -> Option<IdentityCache> {
    if get_u32(buffer, 0) != MAGIC
        || get_u32(buffer, 4) != VERSION
        || get_u32(buffer, V3_CHECKSUM) != checksum(&buffer[..V3_CHECKSUM])
    {
        return None;
    }
    let mut cache = decode_base(&buffer[V3_BASE..V3_BASE + V2_SIZE]);
    cache.pending = PendingPasswordChange {
        identity: get_string(buffer, V3_PENDING_IDENTITY, V3_PENDING_IDENTITY_LEN),
        server_host: get_string(buffer, V3_PENDING_HOST, V3_PENDING_HOST_LEN),
        server_port: get_i32(buffer, V3_PENDING_PORT),
        self_hosted: buffer[V3_PENDING_SELF_HOSTED] != 0,
        request_id: get_string(buffer, V3_PENDING_REQUEST, V3_PENDING_REQUEST_LEN),
    };
    Some(cache)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn directory() -> std::path::PathBuf {
        static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "cacrremote-identity-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn cache() -> IdentityCache {
        IdentityCache {
            login_identity: "123456789@abcdef".into(),
            self_hosted_id: "987654321@ghijkl".into(),
            key: [7; 16],
            iv: [9; 16],
            language: 2,
            video_encode_format: 1,
            legacy_quality: 3,
            legacy_frame_rate: 60,
            legacy_hardware: true,
            enable_turn: true,
            enable_srtp: false,
            pending: PendingPasswordChange::default(),
        }
    }

    #[test]
    fn the_layout_matches_the_c_descriptor() {
        assert_eq!(V1_SIZE, 72);
        assert_eq!(V2_SIZE, 88);
        assert_eq!(V3_SIZE, 448);
        assert_eq!(V3_CHECKSUM, 444);
        assert_eq!(encode_v1(&IdentityCache::default()).len(), V1_SIZE);
        assert_eq!(encode_v2(&IdentityCache::default()).len(), V2_SIZE);
        assert_eq!(encode_v3(&IdentityCache::default()).len(), V3_SIZE);
        let bytes = encode_v3(&cache());
        assert_eq!(get_u32(&bytes, 0), MAGIC);
        assert_eq!(get_u32(&bytes, 4), VERSION);
        assert_eq!(
            get_string(&bytes, V3_BASE + V2_LOGIN, V2_LOGIN_LEN),
            cache().login_identity
        );
        assert_eq!(
            get_u32(&bytes, V3_CHECKSUM),
            checksum(&bytes[..V3_CHECKSUM])
        );
    }

    #[test]
    fn a_saved_cache_round_trips_and_is_private() {
        let directory = directory();
        let cache = cache();
        assert!(cache.save(&directory));
        assert_eq!(IdentityCache::load(&directory), cache);
        assert_eq!(
            std::fs::read(directory.join(CACHE_V3_FILE)).unwrap().len(),
            V3_SIZE
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(directory.join(CACHE_V3_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_corrupt_checksum_or_truncated_file_is_ignored() {
        let directory = directory();
        cache().save(&directory);
        let path = directory.join(CACHE_V3_FILE);
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[V3_BASE + V2_LOGIN] ^= 0xFF;
        std::fs::write(&path, &bytes).unwrap();
        // A valid v2 sibling still supplies the identity, as in the desktop.
        assert_eq!(
            IdentityCache::load(&directory).login_identity,
            cache().login_identity
        );

        let _ = std::fs::remove_file(directory.join(CACHE_V2_FILE));
        std::fs::write(&path, &bytes[..V3_SIZE - 1]).unwrap();
        assert_eq!(IdentityCache::load(&directory), IdentityCache::default());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_v2_cache_is_upgraded_to_v3() {
        let directory = directory();
        std::fs::write(directory.join(CACHE_V2_FILE), encode_v2(&cache())).unwrap();
        let loaded = IdentityCache::load(&directory);
        assert_eq!(loaded.login_identity, "123456789@abcdef");
        assert_eq!(loaded.self_hosted_id, "987654321@ghijkl");
        assert_eq!(
            std::fs::metadata(directory.join(CACHE_V3_FILE))
                .unwrap()
                .len() as usize,
            V3_SIZE
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn only_service_shaped_identities_are_accepted() {
        let mut cache = IdentityCache::default();
        assert!(cache.apply_host_identity("123456789@abcdef", false));
        assert_eq!(cache.active_identity(false), "123456789@abcdef");
        assert!(cache.apply_host_identity("987654321@ghijkl", true));
        assert_eq!(cache.active_identity(true), "987654321@ghijkl");

        assert!(!cache.apply_host_identity("12345678a@abcdef", false));
        assert!(!cache.apply_host_identity("123456789abcdef", false));
        assert!(!cache.apply_host_identity("123456789@abcde", false));
    }

    #[test]
    fn a_pending_change_is_staged_once_and_promoted() {
        let directory = directory();
        let mut cache = cache();
        assert!(cache.stage_pending_change(
            &directory,
            "111111111@aaaaaa",
            false,
            "signal.example.com",
            443,
            "request-1"
        ));
        // A different unresolved change is refused, the same one is idempotent.
        assert!(!cache.stage_pending_change(
            &directory,
            "222222222@bbbbbb",
            false,
            "signal.example.com",
            443,
            "request-2"
        ));
        assert!(cache.stage_pending_change(
            &directory,
            "111111111@aaaaaa",
            false,
            "signal.example.com",
            443,
            "request-1"
        ));
        assert_eq!(
            cache.pending_identity(false, "signal.example.com", 443),
            Some(("111111111@aaaaaa", "request-1"))
        );
        assert_eq!(
            cache.pending_identity(false, "other.example.com", 443),
            None
        );

        assert!(cache.promote_pending_change(&directory));
        assert_eq!(cache.active_identity(false), "111111111@aaaaaa");
        assert!(cache.pending.identity.is_empty());
        assert_eq!(IdentityCache::load(&directory), cache);

        assert!(cache.clear_pending_change(&directory));
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn invalid_pending_fields_are_rejected() {
        let directory = directory();
        let mut cache = cache();
        assert!(!cache.stage_pending_change(&directory, "", false, "host", 443, "r"));
        assert!(!cache.stage_pending_change(&directory, "id", false, "", 443, "r"));
        assert!(!cache.stage_pending_change(&directory, "id", false, "host", 0, "r"));
        assert!(!cache.stage_pending_change(&directory, "id", false, "host", 443, ""));
        assert!(!cache.stage_pending_change(
            &directory,
            &"x".repeat(V3_PENDING_IDENTITY_LEN),
            false,
            "host",
            443,
            "r"
        ));
        let _ = std::fs::remove_dir_all(&directory);
    }
}
