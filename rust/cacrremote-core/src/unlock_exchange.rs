//! Viewer-side unlock handshake protocol, from `apps/desktop/src/gui/runtime/unlock_exchange.*`.
//!
//! The HPKE seal/open step lives with the platform credential store; this
//! module holds the exact account validation and signed-transcript bytes both
//! sides must agree on.

pub const WINDOWS_TYPE: &str = "device_trust_windows_unlock";
pub const LINUX_TYPE: &str = "device_trust_linux_unlock";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnlockOffer {
    pub nonce: String,
    pub host_key: String,
    pub recipient: String,
    pub account: String,
}

impl UnlockOffer {
    pub fn is_linux(&self) -> bool {
        self.account.starts_with("linux:")
    }

    pub fn message_type(&self) -> &'static str {
        if self.is_linux() {
            LINUX_TYPE
        } else {
            WINDOWS_TYPE
        }
    }

    /// Windows accounts are `S-1-…`; Linux accounts are `linux:<uid>:<name>`
    /// with no control characters.
    pub fn valid_account(&self) -> bool {
        let account = self.account.as_bytes();
        if account.len() > 184 {
            return false;
        }
        if !self.is_linux() {
            return self.account.starts_with("S-1-");
        }
        let Some(separator) = self.account[6..].find(':').map(|index| index + 6) else {
            return false;
        };
        if separator == 6
            || separator + 1 == account.len()
            || self.account[6..separator]
                .bytes()
                .any(|byte| !byte.is_ascii_digit())
        {
            return false;
        }
        !account.iter().any(|byte| *byte < 32 || *byte == 127)
    }

    /// Compact JSON array sealed as HPKE `info`.
    pub fn transcript(&self, route: &str) -> String {
        serde_json::to_string(&[
            if self.is_linux() {
                "cacrremote.linux-unlock.v1"
            } else {
                "cacrremote.windows-unlock.v2"
            },
            self.nonce.as_str(),
            self.host_key.as_str(),
            self.recipient.as_str(),
            self.account.as_str(),
            route,
        ])
        .expect("string array serializes")
    }

    /// Credential-vault entry name, scoped to device, host key and account.
    pub fn vault_target(&self, device: &str) -> String {
        let scope = serde_json::to_string(&[device, self.host_key.as_str(), self.account.as_str()])
            .expect("string array serializes");
        let digest = sha2::Sha256::digest(scope.as_bytes());
        let mut target = String::with_capacity(33 + 64);
        target.push_str(if self.is_linux() {
            "CaCrRemote/LinuxUnlock/viewer/"
        } else {
            "CaCrRemote/WindowsUnlock/viewer/"
        });
        for byte in digest {
            use std::fmt::Write;
            let _ = write!(target, "{byte:02x}");
        }
        target
    }
}

use sha2::Digest;

#[cfg(test)]
mod tests {
    use super::*;

    fn windows_account(account: &str) -> UnlockOffer {
        UnlockOffer {
            account: account.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn windows_accounts_require_the_sid_prefix() {
        assert!(windows_account("S-1-5-21-1").valid_account());
        assert!(!windows_account("s-1-5-21-1").valid_account());
        assert!(!windows_account("Administrator").valid_account());
        assert!(!windows_account("").valid_account());
        // The limit is bytes, not characters.
        assert!(!windows_account(&format!("S-1-{}", "a".repeat(181))).valid_account());
        assert!(windows_account(&format!("S-1-{}", "a".repeat(180))).valid_account());
    }

    #[test]
    fn linux_accounts_require_uid_and_nonempty_name() {
        assert!(windows_account("linux:1000:alice").valid_account());
        assert!(windows_account("linux:0:root").valid_account());
        assert!(windows_account("linux:42:名字").valid_account());
        assert!(!windows_account("linux::alice").valid_account());
        assert!(!windows_account("linux:abc:alice").valid_account());
        assert!(!windows_account("linux:1000:").valid_account());
        assert!(!windows_account("linux:1000").valid_account());
        assert!(!windows_account("linux:1a:alice").valid_account());
        // A line break or a control byte never reaches the transcript.
        assert!(!windows_account("linux:1000:ali\nce").valid_account());
        assert!(!windows_account("linux:1000:ali\u{7f}ce").valid_account());
        assert!(!windows_account("linux:1000:ali\u{1}ce").valid_account());
    }

    #[test]
    fn message_type_and_transcript_match_the_wire_bytes() {
        let windows = UnlockOffer {
            nonce: "ab".into(),
            host_key: "key".into(),
            recipient: "recipient".into(),
            account: "S-1-5-21-1".into(),
        };
        assert_eq!(windows.message_type(), WINDOWS_TYPE);
        assert_eq!(
            windows.transcript("route"),
            r#"["cacrremote.windows-unlock.v2","ab","key","recipient","S-1-5-21-1","route"]"#
        );

        let linux = UnlockOffer {
            account: "linux:1000:alice".into(),
            ..windows.clone()
        };
        assert_eq!(linux.message_type(), LINUX_TYPE);
        assert_eq!(
            linux.transcript("route"),
            r#"["cacrremote.linux-unlock.v1","ab","key","recipient","linux:1000:alice","route"]"#
        );
    }

    #[test]
    fn vault_target_is_a_scoped_sha256_name() {
        let offer = UnlockOffer {
            host_key: "host".into(),
            account: "S-1-5-21-1".into(),
            ..Default::default()
        };
        let target = offer.vault_target("device");
        assert!(target.starts_with("CaCrRemote/WindowsUnlock/viewer/"));
        assert_eq!(target.len(), 32 + 64);
        assert!(target[32..].bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(
            target,
            UnlockOffer {
                account: "S-1-5-21-2".into(),
                ..offer.clone()
            }
            .vault_target("device")
        );

        let linux = UnlockOffer {
            account: "linux:1000:alice".into(),
            ..offer
        };
        assert!(linux
            .vault_target("device")
            .starts_with("CaCrRemote/LinuxUnlock/viewer/"));
    }

    #[test]
    fn vault_target_matches_the_reference_digest() {
        // sha256('["device","host","S-1-5-21-1"]'), verified with the C++ build.
        let offer = UnlockOffer {
            host_key: "host".into(),
            account: "S-1-5-21-1".into(),
            ..Default::default()
        };
        assert_eq!(
            offer.vault_target("device"),
            "CaCrRemote/WindowsUnlock/viewer/863216a947b77a9b00413b5ff4b29dae108eb4d061f4ceadaf7e7216c8909549"
        );
    }
}
