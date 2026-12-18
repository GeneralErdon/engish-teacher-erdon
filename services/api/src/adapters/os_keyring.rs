//! The OS keyring: the Secret Service (GNOME Keyring, `KWallet`) on Linux, the Credential
//! Manager on Windows. Elsewhere, and where no Secret Service answers (containers, CI, headless
//! servers), there is none.
//!
//! Entries are the ones the Python api's `keyring` package wrote, so a desktop keeps its master
//! key: on Linux an item with the attributes `service` and `username`; on Windows a credential
//! whose target name is the service alone.

use super::secret_key::Keyring;

/// The OS keyring, or `None` when there is none.
#[must_use]
pub fn usable_keyring() -> Option<Box<dyn Keyring>> {
    platform::keyring()
}

#[cfg(target_os = "linux")]
mod platform {
    use super::store::OsKeyring;
    use crate::adapters::secret_key::Keyring;

    pub(super) fn keyring() -> Option<Box<dyn Keyring>> {
        // Connecting opens a session with the Secret Service: an error means there is none.
        let store = zbus_secret_service_keyring_store::Store::new().ok()?;
        Some(Box::new(OsKeyring { store }))
    }
}

#[cfg(windows)]
mod platform {
    use super::store::OsKeyring;
    use crate::adapters::secret_key::Keyring;

    pub(super) fn keyring() -> Option<Box<dyn Keyring>> {
        let store = windows_native_keyring_store::Store::new().ok()?;
        Some(Box::new(OsKeyring { store }))
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod platform {
    use crate::adapters::secret_key::Keyring;

    pub(super) fn keyring() -> Option<Box<dyn Keyring>> {
        None
    }
}

#[cfg(any(target_os = "linux", windows))]
mod store {
    use std::sync::Arc;

    use keyring_core::api::CredentialStoreApi;
    use keyring_core::{Entry, Error};

    use crate::adapters::secret_key::{Keyring, KeyringError};

    pub(super) struct OsKeyring<S> {
        pub(super) store: Arc<S>,
    }

    impl<S: CredentialStoreApi> OsKeyring<S> {
        fn entry(&self, service: &str, username: &str) -> Result<Entry, KeyringError> {
            // Python's keyring names a Windows credential after the service alone.
            #[cfg(windows)]
            let modifiers = std::collections::HashMap::from([("target", service)]);
            #[cfg(windows)]
            let entry = self.store.build(service, username, Some(&modifiers));
            #[cfg(not(windows))]
            let entry = self.store.build(service, username, None);
            entry.map_err(|error| failure(&error))
        }
    }

    fn failure(error: &Error) -> KeyringError {
        KeyringError(error.to_string())
    }

    impl<S: CredentialStoreApi + Send + Sync> Keyring for OsKeyring<S> {
        fn get_password(
            &self,
            service: &str,
            username: &str,
        ) -> Result<Option<String>, KeyringError> {
            match self.entry(service, username)?.get_password() {
                Ok(password) => Ok(Some(password)),
                Err(Error::NoEntry) => Ok(None),
                // Several items match: the first, as Python's keyring takes it.
                Err(Error::Ambiguous(entries)) => match entries.first().map(Entry::get_password) {
                    Some(Ok(password)) => Ok(Some(password)),
                    Some(Err(error)) => Err(failure(&error)),
                    None => Ok(None),
                },
                Err(error) => Err(failure(&error)),
            }
        }

        fn set_password(
            &self,
            service: &str,
            username: &str,
            password: &str,
        ) -> Result<(), KeyringError> {
            self.entry(service, username)?
                .set_password(password)
                .map_err(|error| failure(&error))
        }
    }
}
