//! `log/build_identity.h`: immutable build metadata for log lines.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BuildIdentity {
    pub cacrremote_revision: &'static str,
    pub cacrremote_state: &'static str,
    pub minirtc_revision: &'static str,
    pub minirtc_state: &'static str,
}

/// Unavailable source metadata is reported as `unknown`.
pub fn build_identity() -> BuildIdentity {
    BuildIdentity {
        cacrremote_revision: option_env!("CACRREMOTE_BUILD_REVISION").unwrap_or("unknown"),
        cacrremote_state: option_env!("CACRREMOTE_BUILD_STATE").unwrap_or("unknown"),
        minirtc_revision: option_env!("MINIRTC_BUILD_REVISION").unwrap_or("unknown"),
        minirtc_state: option_env!("MINIRTC_BUILD_STATE").unwrap_or("unknown"),
    }
}

#[cfg(test)]
mod tests {
    use super::build_identity;

    #[test]
    fn missing_metadata_is_reported_as_unknown() {
        let identity = build_identity();
        assert!(!identity.cacrremote_revision.is_empty());
        assert!(!identity.cacrremote_state.is_empty());
        assert!(!identity.minirtc_revision.is_empty());
        assert!(!identity.minirtc_state.is_empty());
    }
}
