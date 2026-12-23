//! The phone app's calls into Android, over JNI: the platform's certificate verifier (so the api
//! trusts what the phone trusts, user-installed roots included), the Android Keystore, which wraps
//! the api's master key with a key that never leaves the phone's secure hardware, and the APK's
//! assets, where the speech models are.
//!
//! The Java VM and the application context come from `ndk-context`, which the app's activity sets
//! up before any Rust runs. The Keystore side is the app's Kotlin class
//! `io.github.generalerdon.voicetutor.KeyVault`.
#![allow(unsafe_code)]

use std::ffi::CString;
use std::io::{self, Read as _};
use std::ptr::NonNull;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use jni::objects::{JByteArray, JClassLoader, JObject, JString, JValue};
use jni::refs::{Global, LoaderContext};
use jni::strings::JNIStr;
use jni::{Env, JavaVM, jni_sig, jni_str};
use ndk::asset::AssetManager;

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

/// The phone, as the speed check's result names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Phone {
    /// `Build.MODEL`, the maker's name for it.
    pub model: String,
    /// Android's version, "15".
    pub android: String,
}

/// This phone's model and Android version.
///
/// # Errors
/// A JNI call failed.
pub fn phone() -> Result<Phone, AndroidError> {
    with_context(|env, _context| {
        Ok(Phone {
            model: constant(env, jni_str!("android/os/Build"), jni_str!("MODEL"))?,
            android: constant(
                env,
                jni_str!("android/os/Build$VERSION"),
                jni_str!("RELEASE"),
            )?,
        })
    })
}

/// A class's static `String` field.
fn constant(
    env: &mut Env<'_>,
    class: &'static JNIStr,
    field: &'static JNIStr,
) -> Result<String, AndroidError> {
    let value = env
        .get_static_field(class, field, jni_sig!(java.lang.String))?
        .l()?;
    let value = env.cast_local::<JString>(value)?;
    Ok(value.try_to_string(env)?)
}

/// The app's assets, and the Java object that keeps the native one alive.
struct Assets {
    manager: AssetManager,
    _java: Global<JObject<'static>>,
}

/// The whole asset `name`, a path inside the APK's `assets/`. Nothing is copied to the phone's
/// storage.
///
/// # Errors
/// The APK has no such asset, or it could not be read.
pub fn read_asset(name: &str) -> io::Result<Vec<u8>> {
    static ASSETS: OnceLock<Assets> = OnceLock::new();
    let assets = if let Some(assets) = ASSETS.get() {
        assets
    } else {
        let opened = open_assets().map_err(io::Error::other)?;
        ASSETS.get_or_init(|| opened)
    };
    let path =
        CString::new(name).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let mut asset = assets.manager.open(&path).ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, format!("{name} is not in the app"))
    })?;
    // Its own length: a model grown by doubling would take twice its memory for a moment.
    let mut bytes = Vec::with_capacity(asset.length());
    asset.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn open_assets() -> Result<Assets, AndroidError> {
    with_context(|env, context| {
        let java = env
            .call_method(
                &context,
                jni_str!("getAssets"),
                jni_sig!(() -> android.content.res.AssetManager),
                &[],
            )?
            .l()?;
        let java = env.new_global_ref(&java)?;
        // SAFETY: `env` is this thread's JNI environment and `java` an `AssetManager`, both valid
        // for the call.
        let manager =
            unsafe { ndk_sys::AAssetManager_fromJava(env.get_raw().cast(), java.as_raw().cast()) };
        let manager = NonNull::new(manager)
            .ok_or_else(|| AndroidError::Jni("the app has no asset manager".to_owned()))?;
        // SAFETY: a native manager lives as long as its Java object, which `_java` keeps for the
        // life of the process.
        let manager = unsafe { AssetManager::from_ptr(manager) };
        Ok(Assets {
            manager,
            _java: java,
        })
    })
}
