//! The friends' test version of Habi Code (cargo feature `tester`).
//!
//! The connection is fixed at build time: the Habi Code gateway address, a
//! test key (it expires and has a spending cap on the gateway) and the
//! default model. The config file, the environment and the desktop app's
//! Settings cannot change the address or the key. Choosing another Habi
//! model is still allowed.
//!
//! Built with (see installer/build.ps1 -Tester):
//!   HABI_TESTER_BASE_URL, HABI_TESTER_KEY, HABI_TESTER_MODEL, HABI_TESTER_UNTIL

/// The fixed connection of a test build.
pub struct Locked {
    pub base_url: &'static str,
    pub key: &'static str,
    pub model: &'static str,
    /// Last day the test key works, shown to the user (e.g. "2026-11-22").
    pub until: &'static str,
}

/// `Some` only in a test build that was given a key.
pub fn locked() -> Option<Locked> {
    if !cfg!(feature = "tester") {
        return None;
    }
    let key = option_env!("HABI_TESTER_KEY").unwrap_or("").trim();
    if key.is_empty() {
        return None;
    }
    Some(Locked {
        base_url: option_env!("HABI_TESTER_BASE_URL").unwrap_or("https://p01--caddy--pjd5xh74ttqd.code.run/v1"),
        key,
        model: option_env!("HABI_TESTER_MODEL").unwrap_or("minimax-m2.7"),
        until: option_env!("HABI_TESTER_UNTIL").unwrap_or(""),
    })
}

/// What the app says when someone tries to change the connection.
pub fn locked_note() -> String {
    match locked() {
        Some(l) if !l.until.is_empty() => format!(
            "This is the HABI CODE test version: it is connected to HABI CODE and the address and key cannot be changed. The test runs until {}.",
            l.until
        ),
        _ => "This is the HABI CODE test version: it is connected to HABI CODE and the address and key cannot be changed.".to_string(),
    }
}

/// Apply the fixed connection to a loaded config (last step of `Config::load`).
pub fn apply(cfg: &mut crate::config::Config) {
    let Some(l) = locked() else { return };
    cfg.provider.base_url = l.base_url.to_string();
    cfg.provider.api_key = l.key.to_string();
    cfg.provider.api_key_origin = Some(crate::config::key_origin(l.base_url));
    cfg.provider.key_withheld_for = None;
    if cfg.provider.model.trim().is_empty() || cfg.provider.model.contains('/') {
        cfg.provider.model = l.model.to_string();
    }
    cfg.provider.api = crate::config::ProviderApi::OpenAi;
    // No other provider gets the test traffic, and the decision model goes
    // through the Habi decision service with this same key.
    cfg.provider.fallback.clear();
    cfg.decision.api_key.clear();
    cfg.decision.base_url = crate::config::DecisionCfg::default().base_url;
    if cfg.decision.habi_url.trim().is_empty() {
        cfg.decision.habi_url = crate::config::DecisionCfg::default().habi_url;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_normal_build_is_not_locked() {
        if !cfg!(feature = "tester") {
            assert!(super::locked().is_none());
            let mut c = crate::config::Config::default();
            c.provider.base_url = "https://example.invalid/v1".into();
            super::apply(&mut c);
            assert_eq!(c.provider.base_url, "https://example.invalid/v1");
        }
    }
}
