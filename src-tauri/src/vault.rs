use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use anyhow::{anyhow, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use rand::{rngs::OsRng, RngCore};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

const KEYRING_SERVICE: &str = "ascension-dreams";
const KEYRING_USER: &str = "vault-master";
const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;
const CIPHERTEXT_PREFIX: &str = "enc_v1:";
pub const MAX_IMPORT_FILE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone)]
pub struct Vault {
    master_key: [u8; KEY_BYTES],
}

impl Vault {
    /// Loads the stable master key. If the OS keyring becomes unavailable after
    /// encrypted rows exist, refuse to create a replacement key and strand them.
    pub fn open(encrypted_material_exists: bool) -> Result<Self> {
        let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER);
        match entry {
            Ok(entry) => match entry.get_password() {
                Ok(stored) => match decode_master_key(&stored) {
                    Ok(master_key) => Ok(Self { master_key }),
                    Err(keyring_error) => {
                        if let Some(master_key) = read_fallback_key_if_present()? {
                            return Ok(Self { master_key });
                        }
                        if encrypted_material_exists { return Err(keyring_error); }
                        let master_key = generate_master_key()?;
                        match entry.set_password(&STANDARD.encode(master_key)) {
                            Ok(()) => Ok(Self { master_key }),
                            Err(_) => write_fallback_key(master_key).map(|master_key| Self { master_key }),
                        }
                    }
                },
                Err(_) => {
                    if let Some(master_key) = read_fallback_key_if_present()? {
                        let stored = STANDARD.encode(master_key);
                        let _ = entry.set_password(&stored);
                        return Ok(Self { master_key });
                    }
                    if encrypted_material_exists {
                        return Err(anyhow!("The vault key is unavailable in the OS keyring and no fallback key exists; encrypted API keys were left untouched"));
                    }
                    let master_key = generate_master_key()?;
                    match entry.set_password(&STANDARD.encode(master_key)) {
                        Ok(()) => Ok(Self { master_key }),
                        Err(_) => write_fallback_key(master_key).map(|master_key| Self { master_key }),
                    }
                }
            },
            Err(_) => {
                if let Some(master_key) = read_fallback_key_if_present()? {
                    return Ok(Self { master_key });
                }
                if encrypted_material_exists {
                    return Err(anyhow!("The OS keyring is unavailable and no fallback vault key exists; encrypted API keys were left untouched"));
                }
                write_fallback_key(generate_master_key()?).map(|master_key| Self { master_key })
            }
        }
    }

    pub fn encrypt(&self, plaintext: &str) -> Result<String> {
        let cipher = Aes256Gcm::new_from_slice(&self.master_key)
            .map_err(|_| anyhow!("Invalid AES-256-GCM vault key"))?;
        let mut nonce = [0_u8; NONCE_BYTES];
        OsRng.try_fill_bytes(&mut nonce).context("generate vault nonce")?;
        let ciphertext = cipher
            .encrypt(Nonce::from_slice(&nonce), plaintext.as_bytes())
            .map_err(|_| anyhow!("Could not encrypt API key"))?;
        Ok(format!("{CIPHERTEXT_PREFIX}{}:{}", STANDARD.encode(nonce), STANDARD.encode(ciphertext)))
    }

    pub fn decrypt_or_plaintext(&self, value: &str) -> Result<(String, bool)> {
        if !value.starts_with(CIPHERTEXT_PREFIX) { return Ok((value.to_owned(), false)); }
        let mut parts = value.splitn(3, ':');
        let version = parts.next().unwrap_or_default();
        let nonce = parts.next().ok_or_else(|| anyhow!("Encrypted API key is missing its nonce"))?;
        let ciphertext = parts.next().ok_or_else(|| anyhow!("Encrypted API key is missing its ciphertext"))?;
        if version != "enc_v1" { return Err(anyhow!("Unsupported encrypted API key version")); }
        let nonce = STANDARD.decode(nonce).context("decode API-key nonce")?;
        if nonce.len() != NONCE_BYTES { return Err(anyhow!("Encrypted API key has an invalid nonce")); }
        let ciphertext = STANDARD.decode(ciphertext).context("decode API-key ciphertext")?;
        let cipher = Aes256Gcm::new_from_slice(&self.master_key)
            .map_err(|_| anyhow!("Invalid AES-256-GCM vault key"))?;
        let plaintext = cipher
            .decrypt(Nonce::from_slice(&nonce), ciphertext.as_ref())
            .map_err(|_| anyhow!("API-key decryption failed; the vault key may not match this database"))?;
        let plaintext = String::from_utf8(plaintext).context("decrypted API key is not valid UTF-8")?;
        Ok((plaintext, true))
    }

    /// A master-keyed fingerprint is used only for import deduplication. It
    /// cannot be used to recover the provider key without the vault key.
    pub fn fingerprint(&self, material: &str) -> String {
        let mut digest = Sha256::new();
        digest.update(b"Ascension Dreams API key fingerprint v1\0");
        digest.update(self.master_key);
        digest.update(material.as_bytes());
        digest.finalize().iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[cfg(test)]
    pub(crate) fn from_key(master_key: [u8; KEY_BYTES]) -> Self {
        Self { master_key }
    }
}

pub fn config_dir() -> Result<PathBuf> {
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .ok_or_else(|| anyhow!("Could not determine the user's home directory"))?;
    Ok(PathBuf::from(home).join(".config").join("ascension-dreams"))
}

pub fn key_import_file() -> Result<PathBuf> {
    Ok(config_dir()?.join("keys_import.txt"))
}

pub fn read_import_file(path: &Path) -> Result<String> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect API-key import file {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(anyhow!("API-key import path must be a regular, non-symlink file"));
    }
    if metadata.len() > MAX_IMPORT_FILE_BYTES {
        return Err(anyhow!("API-key import file exceeds the 4 MiB limit"));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let mut file = options.open(path).with_context(|| format!("open API-key import file {}", path.display()))?;
    let opened_metadata = file.metadata()?;
    if !opened_metadata.is_file() || !same_file(&opened_metadata, &metadata) {
        return Err(anyhow!("API-key import file changed while it was being opened"));
    }
    restrict_key_file_handle(&file)?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_IMPORT_FILE_BYTES + 1).read_to_end(&mut bytes).context("read API-key import file")?;
    if bytes.len() as u64 > MAX_IMPORT_FILE_BYTES { return Err(anyhow!("API-key import file exceeds the 4 MiB limit")); }
    String::from_utf8(bytes).context("API-key import file must be UTF-8 text")
}

/// Best-effort secure deletion for the one-time key import file: overwrite its
/// complete contents, sync them to storage, then unlink the file.
pub fn secure_overwrite_and_delete(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect API-key import file before deletion {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(anyhow!("Refusing to overwrite or delete a non-regular API-key import path"));
    }
    if metadata.len() > MAX_IMPORT_FILE_BYTES {
        return Err(anyhow!("API-key import file exceeds the 4 MiB secure-deletion limit"));
    }
    let mut options = OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let mut file = options.open(path).with_context(|| format!("open API-key import file for secure overwrite {}", path.display()))?;
    let opened_metadata = file.metadata()?;
    if !opened_metadata.is_file() || !same_file(&opened_metadata, &metadata) || opened_metadata.len() != metadata.len() {
        return Err(anyhow!("API-key import file changed while it was being securely deleted"));
    }
    restrict_key_file_handle(&file)?;
    file.seek(SeekFrom::Start(0)).context("seek API-key import file for overwrite")?;
    let zeroes = [0_u8; 8192];
    let mut remaining = opened_metadata.len();
    while remaining > 0 {
        let count = remaining.min(zeroes.len() as u64) as usize;
        file.write_all(&zeroes[..count]).context("overwrite API-key import file")?;
        remaining -= count as u64;
    }
    file.flush().context("flush overwritten API-key import file")?;
    file.sync_all().context("sync overwritten API-key import file")?;
    drop(file);

    let latest = fs::symlink_metadata(path).context("recheck API-key import file before unlink")?;
    if latest.file_type().is_symlink() || !latest.is_file() || !same_file(&latest, &opened_metadata) || latest.len() != opened_metadata.len() {
        return Err(anyhow!("API-key import path changed before it could be deleted"));
    }
    fs::remove_file(path).with_context(|| format!("delete overwritten API-key import file {}", path.display()))?;
    if let Some(parent) = path.parent() {
        if let Ok(directory) = fs::File::open(parent) { let _ = directory.sync_all(); }
    }
    Ok(())
}

fn fallback_key_path() -> Result<PathBuf> {
    if let Some(override_path) = env::var_os("ASCENSION_VAULT_KEY_PATH") {
        return Ok(PathBuf::from(override_path));
    }
    Ok(config_dir()?.join(".vault.key"))
}

fn decode_master_key(value: &str) -> Result<[u8; KEY_BYTES]> {
    let decoded = STANDARD.decode(value).context("decode OS keyring master key")?;
    decoded.try_into().map_err(|_| anyhow!("OS keyring master key must contain exactly 32 bytes"))
}

fn generate_master_key() -> Result<[u8; KEY_BYTES]> {
    let mut key = [0_u8; KEY_BYTES];
    OsRng.try_fill_bytes(&mut key).context("generate vault master key")?;
    Ok(key)
}

fn read_fallback_key_if_present() -> Result<Option<[u8; KEY_BYTES]>> {
    let path = fallback_key_path()?;
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("inspect fallback vault key {}", path.display())),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(anyhow!("Fallback vault key must be a regular, non-symlink file"));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let mut file = options.open(&path).with_context(|| format!("open fallback vault key {}", path.display()))?;
    let opened_metadata = file.metadata()?;
    if !opened_metadata.is_file() || !same_file(&opened_metadata, &metadata) {
        return Err(anyhow!("Fallback vault key changed while it was being opened"));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).context("read fallback vault key")?;
    if bytes.len() != KEY_BYTES { return Err(anyhow!("Fallback vault key must contain exactly 32 bytes")); }
    restrict_key_file_handle(&file)?;
    let key: [u8; KEY_BYTES] = bytes.try_into().map_err(|_| anyhow!("Fallback vault key must contain exactly 32 bytes"))?;
    Ok(Some(key))
}

fn write_fallback_key(key: [u8; KEY_BYTES]) -> Result<[u8; KEY_BYTES]> {
    let path = fallback_key_path()?;
    let parent = path.parent().ok_or_else(|| anyhow!("Fallback vault key has no parent directory"))?;
    fs::create_dir_all(parent).with_context(|| format!("create vault config directory {}", parent.display()))?;
    if let Ok(config) = config_dir() {
        if parent == config.as_path() { restrict_config_directory(parent)?; }
    }

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    match options.open(&path) {
        Ok(mut file) => {
            file.write_all(&key).context("write fallback vault key")?;
            file.sync_all().context("sync fallback vault key")?;
            restrict_key_file_handle(&file)?;
            if let Some(directory) = path.parent().and_then(|parent| fs::File::open(parent).ok()) {
                let _ = directory.sync_all();
            }
            Ok(key)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            read_fallback_key_if_present()?.ok_or_else(|| anyhow!("Fallback vault key disappeared during creation"))
        }
        Err(error) => Err(error).with_context(|| format!("create fallback vault key {}", path.display())),
    }
}

fn restrict_key_file_handle(file: &fs::File) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = file;
    Ok(())
}

fn restrict_config_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect vault config directory {}", path.display()))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(anyhow!("Vault config directory must be a regular, non-symlink directory"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(unix)]
fn same_file(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    left.dev() == right.dev() && left.ino() == right.ino()
}

#[cfg(not(unix))]
fn same_file(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    left.len() == right.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn api_key_round_trips_with_versioned_authenticated_encryption() {
        let vault = Vault::from_key([0x5a; KEY_BYTES]);
        let encoded = vault.encrypt("gsk_test_key_abcdef012345").expect("encrypt key");
        assert!(encoded.starts_with("enc_v1:"));
        assert!(!encoded.contains("gsk_test_key_abcdef012345"));
        let (decoded, was_encrypted) = vault.decrypt_or_plaintext(&encoded).expect("decrypt key");
        assert_eq!(decoded, "gsk_test_key_abcdef012345");
        assert!(was_encrypted);
    }

    #[test]
    fn plaintext_can_be_detected_for_transparent_database_migration() {
        let vault = Vault::from_key([0x2a; KEY_BYTES]);
        let (decoded, was_encrypted) = vault.decrypt_or_plaintext("legacy-plaintext-key").expect("read plaintext");
        assert_eq!(decoded, "legacy-plaintext-key");
        assert!(!was_encrypted);
    }

    #[test]
    fn encrypted_material_cannot_be_opened_with_another_master_key() {
        let original = Vault::from_key([0x11; KEY_BYTES]);
        let different = Vault::from_key([0x22; KEY_BYTES]);
        let encoded = original.encrypt("secret-provider-key").expect("encrypt key");
        assert!(different.decrypt_or_plaintext(&encoded).is_err());
    }

    #[test]
    fn one_time_import_file_is_overwritten_then_deleted() {
        let directory = env::temp_dir().join(format!("ascension-vault-delete-{}", Uuid::new_v4()));
        fs::create_dir_all(&directory).expect("create temp directory");
        let path = directory.join("keys_import.txt");
        fs::write(&path, "Groq|https://api.groq.com/openai/v1|gsk_test_secret").expect("write import fixture");
        secure_overwrite_and_delete(&path).expect("securely delete import file");
        assert!(!path.exists());
        let _ = fs::remove_dir_all(directory);
    }
}
