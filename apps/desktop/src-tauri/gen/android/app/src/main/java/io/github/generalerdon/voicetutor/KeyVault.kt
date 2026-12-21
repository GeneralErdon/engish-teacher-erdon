package io.github.generalerdon.voicetutor

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Wraps the api's master key with a key held by the Android Keystore, which never leaves the
 * phone's secure hardware: the wrapped key on disk is useless on another phone or after the
 * Keystore is reset. Called from Rust over JNI (vt_os::android::keystore_wrap and _unwrap).
 *
 * AES-256-GCM under the alias `voice-tutor-master`, made on first use, with no user
 * authentication (the api must start without the learner unlocking anything). The output is the
 * 12-byte IV, then the ciphertext and its 16-byte tag.
 */
object KeyVault {
    private const val KEYSTORE = "AndroidKeyStore"
    private const val ALIAS = "voice-tutor-master"
    private const val TRANSFORMATION = "AES/GCM/NoPadding"
    private const val IV_BYTES = 12
    private const val TAG_BITS = 128

    @JvmStatic
    @Suppress("UNUSED_PARAMETER") // The context is kept in the signature for future Keystore needs.
    fun wrap(context: Context, key: ByteArray): ByteArray {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, existingKey() ?: newKey())
        return cipher.iv + cipher.doFinal(key)
    }

    @JvmStatic
    @Suppress("UNUSED_PARAMETER")
    fun unwrap(context: Context, wrapped: ByteArray): ByteArray {
        require(wrapped.size > IV_BYTES) { "the wrapped key is too short" }
        val key = existingKey()
            ?: throw IllegalStateException("the Keystore holds no key named $ALIAS")
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(
            Cipher.DECRYPT_MODE,
            key,
            GCMParameterSpec(TAG_BITS, wrapped, 0, IV_BYTES),
        )
        return cipher.doFinal(wrapped, IV_BYTES, wrapped.size - IV_BYTES)
    }

    private fun existingKey(): SecretKey? {
        val keyStore = KeyStore.getInstance(KEYSTORE).apply { load(null) }
        return keyStore.getKey(ALIAS, null) as? SecretKey
    }

    private fun newKey(): SecretKey {
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE)
        generator.init(
            KeyGenParameterSpec.Builder(
                ALIAS,
                KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
            )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return generator.generateKey()
    }
}
