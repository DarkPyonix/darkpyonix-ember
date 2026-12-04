//! The OS keychain (feature `keychain`, SPEC `FR-D3`): macOS Keychain, Windows Credential
//! Manager, Linux Secret Service, through the `keyring` crate. Android and iOS have no backend
//! here: [`Keychain::available`] is `false` and every call answers [`NO_KEYCHAIN`].

/// The error every call gives where this build has no OS keychain (Android, iOS).
pub const NO_KEYCHAIN: &str = "no OS keychain on this platform";

/// The entries of one service name in the OS keychain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keychain {
    service: String,
}

impl Keychain {
    pub fn new(service: impl Into<String>) -> Self {
        Keychain {
            service: service.into(),
        }
    }

    /// The service name the entries are stored under.
    pub fn service(&self) -> &str {
        &self.service
    }

    /// Whether the OS keychain answers on this host, probed without writing any entry.
    pub fn available(&self) -> bool {
        self.probe().is_ok()
    }

    /// [`Keychain::available`] with the keychain's words when it does not answer.
    pub fn probe(&self) -> Result<(), String> {
        backend::probe(&self.service)
    }

    /// The secret stored for `account`, `None` when there is none.
    pub fn get(&self, account: &str) -> Result<Option<String>, String> {
        backend::get(&self.service, account)
    }

    /// Store `value` for `account`, replacing what was there.
    pub fn set(&self, account: &str, value: &str) -> Result<(), String> {
        backend::set(&self.service, account, value)
    }

    /// Remove the secret for `account`; removing a missing one is not an error.
    pub fn delete(&self, account: &str) -> Result<(), String> {
        backend::delete(&self.service, account)
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod backend {
    /// The account name the availability probe reads (never written).
    const PROBE: &str = "editor-secret-probe";

    pub fn probe(service: &str) -> Result<(), String> {
        match keyring::Entry::new(service, PROBE).and_then(|e| e.get_password()) {
            Ok(_) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn get(service: &str, account: &str) -> Result<Option<String>, String> {
        let entry = keyring::Entry::new(service, account).map_err(|e| e.to_string())?;
        match entry.get_password() {
            Ok(value) => Ok(Some(value)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn set(service: &str, account: &str, value: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(service, account).map_err(|e| e.to_string())?;
        entry.set_password(value).map_err(|e| e.to_string())
    }

    pub fn delete(service: &str, account: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(service, account).map_err(|e| e.to_string())?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
mod backend {
    use super::NO_KEYCHAIN;

    pub fn probe(_service: &str) -> Result<(), String> {
        Err(NO_KEYCHAIN.into())
    }

    pub fn get(_service: &str, _account: &str) -> Result<Option<String>, String> {
        Err(NO_KEYCHAIN.into())
    }

    pub fn set(_service: &str, _account: &str, _value: &str) -> Result<(), String> {
        Err(NO_KEYCHAIN.into())
    }

    pub fn delete(_service: &str, _account: &str) -> Result<(), String> {
        Err(NO_KEYCHAIN.into())
    }
}

// Tests never touch the host keychain (a locked one would prompt); the desktop backend is the
// `keyring` crate's calls as they are.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_d3_a_keychain_keeps_its_service_name() {
        let k = Keychain::new("dev.darkpyonix.ember.test");
        assert_eq!(k.service(), "dev.darkpyonix.ember.test");
    }

    #[test]
    fn fr_d3_mobile_has_no_keychain_and_says_so() {
        if !crate::os::current().is_mobile() {
            return;
        }
        let k = Keychain::new("dev.darkpyonix.ember.test");
        assert!(!k.available());
        assert_eq!(k.probe(), Err(NO_KEYCHAIN.to_string()));
        assert_eq!(k.get("a"), Err(NO_KEYCHAIN.to_string()));
        assert_eq!(k.set("a", "b"), Err(NO_KEYCHAIN.to_string()));
        assert_eq!(k.delete("a"), Err(NO_KEYCHAIN.to_string()));
    }
}
