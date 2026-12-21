//! The phone app's calls into Android, over JNI: the platform's certificate verifier (so the api
//! trusts what the phone trusts, user-installed roots included) and the Android Keystore, which
//! wraps the api's master key with a key that never leaves the phone's secure hardware.
//!
//! The Java VM and the application context come from `ndk-context`, which the app's activity sets
//! up before any Rust runs. The Keystore side is the app's Kotlin class
//! `io.github.generalerdon.voicetutor.KeyVault`.
#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};

use jni::objects::{JByteArray, JClassLoader, JObject, JValue};
use jni::refs::LoaderContext;
use jni::strings::JNIStr;
use jni::{Env, JavaVM, jni_sig, jni_str};

/// `init_trust` has succeeded: the verifier can be used.
static TRUST_READY: AtomicBool = AtomicBool::new(false);

/// A JNI call that failed. The text names what failed, never the bytes passed.
#[derive(Debug, thiserror::Error)]
pub enum AndroidError {
    /// The call itself could not be made (no VM, a missing class or method, a bad signature).
    #[error("JNI: {0}")]
    Jni(String),
    /// The Java code threw: the exception's class and message.
    #[error("{0}")]
    Java(String),
}

impl From<jni::errors::Error> for AndroidError {
    fn from(error: jni::errors::Error) -> Self {
        match error {
            jni::errors::Error::CaughtJavaException { name, msg, .. } => {
                Self::Java(format!("{name}: {msg}"))
            }
            other => Self::Jni(other.to_string()),
        }
    }
}

/// Runs `call` on this thread, attached to the app's Java VM, with the application context.
fn with_context<T>(
    call: impl for<'local> FnOnce(&mut Env<'local>, JObject<'local>) -> Result<T, AndroidError>,
) -> Result<T, AndroidError> {
    let android = ndk_context::android_context();
    if android.vm().is_null() || android.context().is_null() {
        return Err(AndroidError::Jni(
            "the app's Java VM is not set up".to_owned(),
        ));
    }
    // SAFETY: the pointer is the process's JavaVM, which ndk-context received from the activity at
    // start-up and which lives as long as the process; it was checked for null above.
    let vm = unsafe { JavaVM::from_raw(android.vm().cast()) };
    vm.attach_current_thread(|env| {
        // SAFETY: the pointer is the application context, a global reference ndk-context keeps for
        // the life of the process (checked for null above); a global reference is valid in any
        // attached thread's frame.
        let context = unsafe { JObject::from_raw(env, android.context().cast()) };
        call(env, context)
    })
}

/// Sets up rustls-platform-verifier from the app's context: from then on the api checks
/// certificates as Android does. Calling it again does nothing.
///
/// # Errors
/// The VM or the context is not there, or the verifier's set-up call failed.
pub fn init_trust() -> Result<(), AndroidError> {
    with_context(|env, context| {
        rustls_platform_verifier::android::init_with_env(env, context).map_err(AndroidError::from)
    })?;
    TRUST_READY.store(true, Ordering::Release);
    Ok(())
}

/// Whether [`init_trust`] has succeeded. The verifier panics at its first handshake when it was
/// never set up, so the api checks this before using it.
#[must_use]
pub fn trust_ready() -> bool {
    TRUST_READY.load(Ordering::Acquire)
}

/// `key`, encrypted by the Android Keystore (`KeyVault.wrap`).
///
/// # Errors
/// The JNI call failed, or the Keystore refused (the exception's class and message).
pub fn keystore_wrap(key: &[u8]) -> Result<Vec<u8>, AndroidError> {
    key_vault(jni_str!("wrap"), key)
}

/// What [`keystore_wrap`] made, decrypted (`KeyVault.unwrap`).
///
/// # Errors
/// The JNI call failed, or the Keystore could not decrypt it (another phone's data, a reset
/// Keystore): the exception's class and message.
pub fn keystore_unwrap(wrapped: &[u8]) -> Result<Vec<u8>, AndroidError> {
    key_vault(jni_str!("unwrap"), wrapped)
}

/// `KeyVault.<method>(context, input)`, a static `(Context, ByteArray): ByteArray`.
fn key_vault(method: &'static JNIStr, input: &[u8]) -> Result<Vec<u8>, AndroidError> {
    with_context(|env, context| {
        // The app's own class loader, from `Context.getClassLoader()` (as rustls-platform-verifier
        // does): a thread Rust started has no context class loader, and the application context's
        // class is the framework's, whose loader cannot see the app's classes either.
        let loader = env
            .call_method(
                &context,
                jni_str!("getClassLoader"),
                jni_sig!(() -> java.lang.ClassLoader),
                &[],
            )?
            .l()?;
        let loader = env.cast_local::<JClassLoader>(loader)?;
        let class = LoaderContext::Loader(&loader).load_class(
            env,
            jni_str!("io.github.generalerdon.voicetutor.KeyVault"),
            true,
        )?;
        let input = env.byte_array_from_slice(input)?;
        let output = env
            .call_static_method(
                &class,
                method,
                jni_sig!((android.content.Context, byte[]) -> byte[]),
                &[JValue::from(&context), JValue::from(&input)],
            )?
            .l()?;
        let output = env.cast_local::<JByteArray>(output)?;
        Ok(env.convert_byte_array(&output)?)
    })
}
