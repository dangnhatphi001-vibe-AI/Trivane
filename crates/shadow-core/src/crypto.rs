//! Cryptography for Trivane:
//! - Vault encryption (AES-256-GCM) for imported passwords at rest.
//! - Chrome Linux password decryption (AES-128-CBC, `v10`/`v11` blobs).

use std::fmt;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

#[cfg(test)]
use aes::cipher::BlockEncryptMut;
use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use aes_gcm::aead::{Aead, KeyInit, OsRng};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;

#[cfg(test)]
type Aes128CbcEnc = cbc::Encryptor<aes::Aes128>;
type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;

pub const CHROME_LINUX_SALT: &[u8] = b"saltysalt";
pub const CHROME_LINUX_ITERATIONS: u32 = 1;
pub const CHROME_LINUX_IV: [u8; 16] = [b' '; 16];
const VAULT_NONCE_LEN: usize = 12;
const VAULT_KEY_LEN: usize = 32;

/// How long a copied password may stay on the clipboard before
/// Trivane clears it (only if the clipboard still holds that exact
/// value). The password dialog renders this number, so the text shown to
/// the user can never drift from the timer that actually runs.
pub const PASSWORD_CLIPBOARD_TTL_SECS: u32 = 30;

/// Equality token for a password that was just copied to the clipboard.
///
/// The plaintext itself is never retained: only a random per-copy salt and
/// `SHA1(salt || secret)` are kept, in RAM, until the expiry timer fires.
/// That is enough to answer "is the clipboard still holding the value we
/// copied?" without storing the secret. This is not password storage — the
/// clipboard holds the plaintext for the TTL anyway — and the token is
/// dropped (and scrubbed) as soon as the timer has run. Deliberately no
/// `Debug` impl: the digest must never reach a log line.
pub struct ClipboardSecretFingerprint {
    salt: [u8; 16],
    digest: [u8; 20],
}

impl Drop for ClipboardSecretFingerprint {
    fn drop(&mut self) {
        // Best-effort scrub, same approach as `Vault`.
        for b in self.salt.iter_mut().chain(self.digest.iter_mut()) {
            *b = 0;
        }
        std::hint::black_box(&self.salt);
        std::hint::black_box(&self.digest);
    }
}

impl ClipboardSecretFingerprint {
    pub fn new(secret: &str) -> Self {
        let mut salt = [0u8; 16];
        use rand::RngCore;
        OsRng.fill_bytes(&mut salt);
        Self {
            digest: Self::digest(&salt, secret),
            salt,
        }
    }

    fn digest(salt: &[u8; 16], secret: &str) -> [u8; 20] {
        use sha1::{Digest, Sha1};
        let mut hasher = Sha1::new();
        hasher.update(salt);
        // Length prefix so no (salt, secret) boundary ambiguity is possible.
        hasher.update((secret.len() as u64).to_be_bytes());
        hasher.update(secret.as_bytes());
        hasher.finalize().into()
    }

    /// True only when `current` is exactly the copied value. `None`
    /// (clipboard empty / non-text / owner gone) never matches, so the
    /// expiry timer leaves other clipboard content untouched.
    pub fn should_clear(&self, current: Option<&str>) -> bool {
        let Some(current) = current else {
            return false;
        };
        let candidate = Self::digest(&self.salt, current);
        // Constant-time comparison: the digest is secret-derived.
        let mut diff = 0u8;
        for (a, b) in self.digest.iter().zip(candidate.iter()) {
            diff |= a ^ b;
        }
        diff == 0
    }
}

#[derive(Debug)]
pub enum CryptoError {
    Io(std::io::Error),
    InvalidVaultKey,
    InvalidEncoding,
    InvalidNonce,
    EncryptFailed,
    DecryptFailed,
    UnsupportedChromeBlob,
    ChromeDecryptFailed,
    NonUtf8,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CryptoError::Io(e) => write!(f, "lỗi tệp khóa vault: {e}"),
            CryptoError::InvalidVaultKey => write!(f, "khóa vault không hợp lệ (cần đúng 32 byte)"),
            CryptoError::InvalidEncoding => write!(f, "dữ liệu mã hóa không phải base64 hợp lệ"),
            CryptoError::InvalidNonce => write!(f, "nonce vault không hợp lệ"),
            CryptoError::EncryptFailed => write!(f, "không mã hóa được dữ liệu"),
            CryptoError::DecryptFailed => {
                write!(f, "không giải mã được vault (sai khóa hoặc dữ liệu hỏng)")
            }
            CryptoError::UnsupportedChromeBlob => {
                write!(f, "định dạng mật khẩu Chrome không được hỗ trợ")
            }
            CryptoError::ChromeDecryptFailed => {
                write!(f, "không giải mã được mật khẩu Chrome bằng khóa hiện có")
            }
            CryptoError::NonUtf8 => write!(f, "dữ liệu giải mã không phải UTF-8"),
        }
    }
}

impl std::error::Error for CryptoError {}

impl From<std::io::Error> for CryptoError {
    fn from(value: std::io::Error) -> Self {
        CryptoError::Io(value)
    }
}

/// AES-256-GCM vault. The 32-byte key lives in a mode-0600 file under the
/// user's Trivane data directory (never in the SQLite database).
/// Deliberately no `Debug` impl: the key must never reach a log line.
pub struct Vault {
    key: [u8; VAULT_KEY_LEN],
}

impl Drop for Vault {
    fn drop(&mut self) {
        // Best-effort scrub of key material from memory.
        for b in self.key.iter_mut() {
            *b = 0;
        }
        std::hint::black_box(&self.key);
    }
}

impl Vault {
    pub fn from_key(key: [u8; VAULT_KEY_LEN]) -> Self {
        Self { key }
    }

    /// Load the vault key, creating it atomically with mode 0600 if absent.
    /// An existing key must be a regular file (a symlink is refused, so
    /// the key can never be redirected outside the data directory) and
    /// is re-tightened to 0600, with permission failures reported
    /// instead of silently leaving a readable key behind.
    pub fn open_or_create(path: &Path) -> Result<Self, CryptoError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                // A data directory we create ourselves is owner-only
                // from the start; an existing one is left as the user
                // (or paths::ensure) set it.
                let mut builder = std::fs::DirBuilder::new();
                builder.recursive(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                builder.create(parent)?;
            }
        }
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(CryptoError::InvalidVaultKey);
            }
        }
        match OpenOptions::new().read(true).open(path) {
            Ok(mut file) => {
                // Exactly 32 bytes: a longer file is not a vault key we
                // wrote, and silently truncating it could mask corruption.
                if file.metadata().map(|m| m.len()).unwrap_or(0) != VAULT_KEY_LEN as u64 {
                    return Err(CryptoError::InvalidVaultKey);
                }
                // Tighten permissions if the key file was ever loosened.
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
                }
                let mut key = [0u8; VAULT_KEY_LEN];
                file.read_exact(&mut key)
                    .map_err(|_| CryptoError::InvalidVaultKey)?;
                Ok(Self { key })
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut key = [0u8; VAULT_KEY_LEN];
                use rand::RngCore;
                OsRng.fill_bytes(&mut key);
                let mut options = OpenOptions::new();
                options.write(true).create_new(true).mode(0o600);
                match options.open(path) {
                    Ok(mut file) => {
                        file.write_all(&key)?;
                        file.sync_all()?;
                        Ok(Self { key })
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        Self::open_or_create(path)
                    }
                    Err(e) => Err(e.into()),
                }
            }
            Err(e) => Err(e.into()),
        }
    }

    pub fn encrypt(&self, plaintext: &[u8]) -> Result<String, CryptoError> {
        let cipher =
            Aes256Gcm::new_from_slice(&self.key).map_err(|_| CryptoError::InvalidVaultKey)?;
        let mut nonce_bytes = [0u8; VAULT_NONCE_LEN];
        use rand::RngCore;
        OsRng.fill_bytes(&mut nonce_bytes);
        let ciphertext = cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), plaintext)
            .map_err(|_| CryptoError::EncryptFailed)?;
        let mut blob = Vec::with_capacity(VAULT_NONCE_LEN + ciphertext.len());
        blob.extend_from_slice(&nonce_bytes);
        blob.extend_from_slice(&ciphertext);
        Ok(BASE64.encode(blob))
    }

    pub fn decrypt(&self, encoded: &str) -> Result<Vec<u8>, CryptoError> {
        let blob = BASE64
            .decode(encoded.trim())
            .map_err(|_| CryptoError::InvalidEncoding)?;
        if blob.len() < VAULT_NONCE_LEN + 16 {
            return Err(CryptoError::InvalidEncoding);
        }
        let (nonce_bytes, ciphertext) = blob.split_at(VAULT_NONCE_LEN);
        let cipher =
            Aes256Gcm::new_from_slice(&self.key).map_err(|_| CryptoError::InvalidVaultKey)?;
        let plaintext = cipher
            .decrypt(Nonce::from_slice(nonce_bytes), ciphertext)
            .map_err(|_| CryptoError::DecryptFailed)?;
        Ok(plaintext)
    }

    pub fn decrypt_string(&self, encoded: &str) -> Result<String, CryptoError> {
        let bytes = self.decrypt(encoded)?;
        String::from_utf8(bytes).map_err(|_| CryptoError::NonUtf8)
    }
}

/// Derive Chrome's Linux AES-128 key from the "Chrome Safe Storage" secret.
pub fn derive_chrome_linux_key(key_password: &str) -> [u8; 16] {
    let mut key = [0u8; 16];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(
        key_password.as_bytes(),
        CHROME_LINUX_SALT,
        CHROME_LINUX_ITERATIONS,
        &mut key,
    );
    key
}

/// Try candidate keyring secrets against a Chrome `v10`/`v11` blob. Returns
/// the decrypted password and the index of the candidate that worked.
pub fn decrypt_chrome_linux_blob(
    blob: &[u8],
    candidate_keys: &[String],
) -> Result<(String, usize), CryptoError> {
    if blob.len() < 3 + 16 || !(blob.starts_with(b"v10") || blob.starts_with(b"v11")) {
        return Err(CryptoError::UnsupportedChromeBlob);
    }
    let ciphertext = &blob[3..];
    if ciphertext.len() % 16 != 0 {
        return Err(CryptoError::UnsupportedChromeBlob);
    }
    for (idx, password) in candidate_keys.iter().enumerate() {
        let mut key = derive_chrome_linux_key(password);
        let decryptor = Aes128CbcDec::new_from_slices(&key, &CHROME_LINUX_IV);
        // The derived key does not outlive this candidate attempt.
        for b in key.iter_mut() {
            *b = 0;
        }
        std::hint::black_box(&key);
        let Ok(decryptor) = decryptor else {
            continue;
        };
        let mut buffer = ciphertext.to_vec();
        let plain = decryptor
            .decrypt_padded_mut::<Pkcs7>(&mut buffer)
            .ok()
            .and_then(|plain| std::str::from_utf8(plain).ok().map(str::to_string));
        // Scrub the decrypted buffer; only the returned String (which
        // the caller scrubs after re-encrypting) holds the plaintext.
        for b in buffer.iter_mut() {
            *b = 0;
        }
        std::hint::black_box(&buffer);
        if let Some(text) = plain {
            return Ok((text, idx));
        }
    }
    Err(CryptoError::ChromeDecryptFailed)
}

/// Encrypt like Chrome on Linux. Test-fixture helper only: production
/// code must never need to mint Chrome-format blobs, so this is not
/// part of the shipped API.
#[cfg(test)]
pub fn encrypt_chrome_linux_blob(key_password: &str, plaintext: &str) -> Vec<u8> {
    let key = derive_chrome_linux_key(key_password);
    let encryptor =
        Aes128CbcEnc::new_from_slices(&key, &CHROME_LINUX_IV).expect("valid key/iv lengths");
    let mut out = b"v10".to_vec();
    out.extend_from_slice(&encryptor.encrypt_padded_vec_mut::<Pkcs7>(plaintext.as_bytes()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn vault_roundtrip_and_tamper_detection() {
        let vault = Vault::from_key([7u8; 32]);
        let enc = vault.encrypt("mật khẩu bí mật".as_bytes()).unwrap();
        assert_ne!(enc, "mật khẩu bí mật");
        assert_eq!(vault.decrypt_string(&enc).unwrap(), "mật khẩu bí mật");
        // Two encryptions of the same plaintext differ (random nonce).
        let enc2 = vault.encrypt("mật khẩu bí mật".as_bytes()).unwrap();
        assert_ne!(enc, enc2);
        // Tampering is rejected by GCM authentication.
        let mut raw = BASE64.decode(&enc).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 0x01;
        assert!(vault.decrypt(&BASE64.encode(raw)).is_err());
        // Wrong key is rejected.
        let other = Vault::from_key([8u8; 32]);
        assert!(other.decrypt(&enc).is_err());
    }

    #[test]
    fn vault_key_file_created_with_0600_and_reused() {
        let dir = std::env::temp_dir().join(format!(
            "shadow-vault-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("vault.key");
        let v1 = Vault::open_or_create(&path).unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(meta.len(), 32);
        let v2 = Vault::open_or_create(&path).unwrap();
        let ct = v1.encrypt(b"hello").unwrap();
        assert_eq!(v2.decrypt_string(&ct).unwrap(), "hello");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn invalid_vault_key_file_rejected() {
        let dir = std::env::temp_dir().join(format!("shadow-vault-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("vault.key");
        std::fs::write(&path, b"too-short").unwrap();
        assert!(Vault::open_or_create(&path).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn vault_key_symlink_refused_and_loose_mode_retightened() {
        let dir = std::env::temp_dir().join(format!(
            "shadow-vault-link-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // A real key elsewhere, linked into place: refused, even
        // though its contents would be a valid 32-byte key.
        let real = dir.join("real.key");
        std::fs::write(&real, [9u8; 32]).unwrap();
        let link = dir.join("vault.key");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(Vault::open_or_create(&link).is_err());
        std::fs::remove_file(&link).unwrap();
        // Loosened existing key is tightened back to 0600 on open.
        std::fs::write(&link, [9u8; 32]).unwrap();
        std::fs::set_permissions(&link, std::fs::Permissions::from_mode(0o644)).unwrap();
        let _vault = Vault::open_or_create(&link).unwrap();
        assert_eq!(
            std::fs::metadata(&link).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn clipboard_fingerprint_only_clears_unchanged_value() {
        let fp = ClipboardSecretFingerprint::new("s3cr3t-p@ss");
        // Still the copied value -> clear it.
        assert!(fp.should_clear(Some("s3cr3t-p@ss")));
        // User copied something else in the meantime -> leave it alone.
        assert!(!fp.should_clear(Some("nội dung khác")));
        assert!(!fp.should_clear(Some("s3cr3t-p@ss ")));
        assert!(!fp.should_clear(Some("")));
        // Clipboard empty / non-text / owner gone -> nothing to clear.
        assert!(!fp.should_clear(None));
    }

    #[test]
    fn clipboard_fingerprint_is_salted_and_holds_no_plaintext() {
        let a = ClipboardSecretFingerprint::new("same-password");
        let b = ClipboardSecretFingerprint::new("same-password");
        // Random per-copy salt: tokens differ, both still match the value.
        assert_ne!(a.salt, b.salt);
        assert_ne!(a.digest, b.digest);
        assert!(a.should_clear(Some("same-password")));
        assert!(b.should_clear(Some("same-password")));
        // The retained bytes are not the secret in any plain form.
        assert!(!a.digest.windows(4).any(|w| w == b"same"));
        assert_eq!(PASSWORD_CLIPBOARD_TTL_SECS, 30);
    }

    #[test]
    fn chrome_linux_blob_roundtrip() {
        let blob = encrypt_chrome_linux_blob("peanuts", "s3cr3t-p@ss");
        assert_eq!(&blob[..3], b"v10");
        let keys = vec!["wrong".to_string(), "peanuts".to_string()];
        let (plain, idx) = decrypt_chrome_linux_blob(&blob, &keys).unwrap();
        assert_eq!(plain, "s3cr3t-p@ss");
        assert_eq!(idx, 1);
        // v11 prefix is handled the same way.
        let mut v11 = blob.clone();
        v11[2] = b'1';
        assert_eq!(
            decrypt_chrome_linux_blob(&v11, &["peanuts".into()])
                .unwrap()
                .0,
            "s3cr3t-p@ss"
        );
        assert!(decrypt_chrome_linux_blob(&blob, &["nope".into()]).is_err());
        assert!(decrypt_chrome_linux_blob(b"plain-text", &["peanuts".into()]).is_err());
    }
}
