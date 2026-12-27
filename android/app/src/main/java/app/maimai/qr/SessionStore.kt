package app.maimai.qr

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import java.io.File
import java.io.FileNotFoundException
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

class SessionStore private constructor(private val dir: File, private val alias: String) {
    constructor(context: Context) : this(context.noBackupFilesDir, "maimai.session.v1")

    private fun file(kind: Int): AtomicFile = AtomicFile(File(dir, when (kind) {
        1 -> "account.v1.enc"
        2 -> "sync.v1.enc"
        3 -> "limits.v1.enc"
        4 -> "device.v1.enc"
        else -> error("unknown storage type")
    }))

    private fun key(create: Boolean): SecretKey {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        val existing = ks.getKey(alias, null) as? SecretKey
        if (existing != null) return existing
        check(create)
        val params = KeyGenParameterSpec.Builder(
            alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        ).setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .build()
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
            .apply { init(params) }.generateKey()
    }

    @Synchronized
    fun read(kind: Int): ByteArray? {
        val file = file(kind)
        val encrypted = try {
            file.openRead().use { stream ->
                check(stream.channel.size() in (IV_SIZE + TAG_SIZE + 1L)..(MAX_BYTES + IV_SIZE + TAG_SIZE + 1L))
                stream.readBytes()
            }
        } catch (error: FileNotFoundException) {
            if (file.baseFile.exists()) throw error
            return null
        }
        check(encrypted[0] == VERSION)
        val cipher = Cipher.getInstance(TRANSFORM)
        cipher.init(Cipher.DECRYPT_MODE, key(false),
            GCMParameterSpec(TAG_SIZE * 8, encrypted.copyOfRange(1, 1 + IV_SIZE)))
        cipher.updateAAD(byteArrayOf(VERSION, kind.toByte()))
        return cipher.doFinal(encrypted, 1 + IV_SIZE, encrypted.size - 1 - IV_SIZE)
    }

    @Synchronized
    fun write(kind: Int, value: ByteArray) = writeInternal(kind, value)

    private fun writeInternal(kind: Int, value: ByteArray, beforeCommit: () -> Unit = {}) {
        require(value.size <= MAX_BYTES)
        val file = file(kind)
        val cipher = Cipher.getInstance(TRANSFORM)
        cipher.init(Cipher.ENCRYPT_MODE, key(true))
        val iv = cipher.iv
        check(iv.size == IV_SIZE)
        cipher.updateAAD(byteArrayOf(VERSION, kind.toByte()))
        val encrypted = cipher.doFinal(value)
        val output = file.startWrite()
        try {
            output.write(VERSION.toInt())
            output.write(iv)
            output.write(encrypted)
            output.fd.sync()
            beforeCommit()
            file.finishWrite(output)
        } catch (error: Exception) {
            file.failWrite(output)
            throw error
        }
    }

    companion object {
        private const val VERSION: Byte = 1
        private const val MAX_BYTES = 4 * 1024 * 1024
        private const val IV_SIZE = 12
        private const val TAG_SIZE = 16
        private const val TRANSFORM = "AES/GCM/NoPadding"

        internal fun diagnose(context: Context) {
            val dir = File(context.noBackupFilesDir, "diagnostic")
            check(dir.isDirectory || dir.mkdir())
            val alias = "maimai.diagnostic.v1"
            val store = SessionStore(dir, alias)
            val fakeSession = "offline-session-fixture".encodeToByteArray()
            val fakeCursor = "offline-cursor-fixture".encodeToByteArray()
            val nextCursor = "offline-next-cursor".encodeToByteArray()
            store.write(1, fakeSession)
            store.write(2, fakeCursor)
            val before = store.file(2).readFully()
            check(!before.decodeToString().contains("offline-cursor-fixture"))
            val marker = IllegalStateException("intentionally abort an offline write")
            val failed = runCatching { store.writeInternal(2, nextCursor) { throw marker } }
            check(failed.exceptionOrNull() === marker)
            val reopened = SessionStore(dir, alias)
            check(reopened.file(2).readFully().contentEquals(before))
            check(reopened.read(2)?.contentEquals(fakeCursor) == true)
            reopened.write(2, nextCursor)
            check(store.read(1)?.contentEquals(fakeSession) == true)
            check(store.read(2)?.contentEquals(nextCursor) == true)

            // The two record types are authenticated separately, even under the same key.
            val account = store.file(1)
            val original = account.readFully()
            try {
                account.baseFile.writeBytes(store.file(2).readFully())
                check(runCatching { store.read(1) }.isFailure)
            } finally {
                account.baseFile.writeBytes(original)
            }
            check(store.read(1)?.contentEquals(fakeSession) == true)
        }
    }
}
