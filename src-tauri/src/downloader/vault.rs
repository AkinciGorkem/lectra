use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::Argon2;
use rand::rngs::OsRng;
use rand::RngCore;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::error::{AppError, AppResult};
use crate::state::AppState;

pub const VAULT_MAGIC: [u8; 9] = *b"LECTRA_V1";
pub const VAULT_VERSION: u8 = 1;
pub const DEFAULT_CHUNK_SIZE: u32 = 1_048_576;
pub const MIN_PASSPHRASE_LEN: usize = 8;

const SALT_LEN: usize = 16;
const BASE_NONCE_LEN: usize = 8;
const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;
const GCM_TAG_LEN: usize = 16;
const HEADER_LEN: usize = 9 + 1 + SALT_LEN + BASE_NONCE_LEN + 4;
const AAD_LEN: usize = 9 + 4 + 1;
const MAX_CHUNK_SIZE: u32 = 64 * 1024 * 1024;
const VAULT_FILE_EXTENSION: &str = "lectra";
const VERIFIER_PREFIX: &str = "v1";
const VERIFIER_DOMAIN: &[u8] = b"LECTRA_V1_VERIFIER";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultToggleReport {
    pub course_id: i64,
    pub encrypted: bool,
    pub files_processed: usize,
}

#[derive(Debug, Clone, Copy)]
struct VaultHeader {
    salt: [u8; SALT_LEN],
    base_nonce: [u8; BASE_NONCE_LEN],
    chunk_size: u32,
}

impl VaultHeader {
    fn generate(chunk_size: u32) -> AppResult<Self> {
        if chunk_size == 0 || chunk_size > MAX_CHUNK_SIZE {
            return Err(AppError::InvalidInput(format!(
                "vault chunk_size must be in 1..={MAX_CHUNK_SIZE}, got {chunk_size}"
            )));
        }

        let mut salt = [0u8; SALT_LEN];
        let mut base_nonce = [0u8; BASE_NONCE_LEN];
        OsRng.fill_bytes(&mut salt);
        OsRng.fill_bytes(&mut base_nonce);

        Ok(Self {
            salt,
            base_nonce,
            chunk_size,
        })
    }

    fn encode(&self) -> [u8; HEADER_LEN] {
        let mut buf = [0u8; HEADER_LEN];
        buf[0..9].copy_from_slice(&VAULT_MAGIC);
        buf[9] = VAULT_VERSION;
        buf[10..26].copy_from_slice(&self.salt);
        buf[26..34].copy_from_slice(&self.base_nonce);
        buf[34..38].copy_from_slice(&self.chunk_size.to_le_bytes());
        buf
    }

    fn decode(bytes: &[u8; HEADER_LEN]) -> AppResult<Self> {
        if bytes[0..9] != VAULT_MAGIC {
            return Err(AppError::Encryption(
                "invalid vault header magic".to_string(),
            ));
        }
        if bytes[9] != VAULT_VERSION {
            return Err(AppError::Encryption(format!(
                "unsupported vault version {}",
                bytes[9]
            )));
        }

        let mut salt = [0u8; SALT_LEN];
        salt.copy_from_slice(&bytes[10..26]);

        let mut base_nonce = [0u8; BASE_NONCE_LEN];
        base_nonce.copy_from_slice(&bytes[26..34]);

        let chunk_size = u32::from_le_bytes([bytes[34], bytes[35], bytes[36], bytes[37]]);
        if chunk_size == 0 || chunk_size > MAX_CHUNK_SIZE {
            return Err(AppError::Encryption(format!(
                "invalid vault chunk size {chunk_size}"
            )));
        }

        Ok(Self {
            salt,
            base_nonce,
            chunk_size,
        })
    }
}

struct TempFileGuard {
    path: PathBuf,
    persisted: bool,
}

impl TempFileGuard {
    fn sibling_for(dst: &Path) -> AppResult<Self> {
        let file_name = dst.file_name().ok_or_else(|| {
            AppError::InvalidInput(format!(
                "destination path '{}' must include a file name",
                dst.display()
            ))
        })?;

        if let Some(parent) = dst.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let mut tmp_name = file_name.to_os_string();
        tmp_name.push(format!(".lectra-tmp-{}", Uuid::new_v4()));
        let tmp_path = match dst.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
            _ => PathBuf::from(tmp_name),
        };

        Ok(Self {
            path: tmp_path,
            persisted: false,
        })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn persist(mut self, dst: &Path) -> AppResult<()> {
        fs::rename(&self.path, dst)?;
        self.persisted = true;
        Ok(())
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if !self.persisted {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[must_use]
pub fn vault_keyring_key(course_id: i64) -> String {
    format!("vault:{course_id}")
}

#[must_use]
pub fn vault_path_for(plain_path: &Path) -> PathBuf {
    let mut os = plain_path.as_os_str().to_os_string();
    os.push(".");
    os.push(VAULT_FILE_EXTENSION);
    PathBuf::from(os)
}

fn derive_key(passphrase: &str, salt: &[u8; SALT_LEN]) -> AppResult<[u8; KEY_LEN]> {
    let mut key = [0u8; KEY_LEN];
    Argon2::default()
        .hash_password_into(passphrase.as_bytes(), salt, &mut key)
        .map_err(|err| AppError::Encryption(format!("vault key derivation failed: {err}")))?;
    Ok(key)
}

fn build_cipher(passphrase: &str, salt: &[u8; SALT_LEN]) -> AppResult<Aes256Gcm> {
    let mut key = derive_key(passphrase, salt)?;
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|err| AppError::Encryption(format!("failed to initialize AES-256-GCM: {err}")))?;
    key.fill(0);
    Ok(cipher)
}

fn chunk_nonce(
    base_nonce: &[u8; BASE_NONCE_LEN],
    chunk_index: u32,
) -> Nonce<aes_gcm::aead::consts::U12> {
    let mut nonce = [0u8; NONCE_LEN];
    nonce[0..BASE_NONCE_LEN].copy_from_slice(base_nonce);
    nonce[BASE_NONCE_LEN..NONCE_LEN].copy_from_slice(&chunk_index.to_le_bytes());
    Nonce::from(nonce)
}

fn chunk_aad(chunk_index: u32, is_final: bool) -> [u8; AAD_LEN] {
    let mut aad = [0u8; AAD_LEN];
    aad[0..9].copy_from_slice(&VAULT_MAGIC);
    aad[9..13].copy_from_slice(&chunk_index.to_le_bytes());
    aad[13] = u8::from(is_final);
    aad
}

fn verifier_digest(passphrase: &str, salt: &[u8; SALT_LEN]) -> AppResult<[u8; 32]> {
    let mut key = derive_key(passphrase, salt)?;
    let mut hasher = Sha256::new();
    hasher.update(VERIFIER_DOMAIN);
    hasher.update(key);
    key.fill(0);
    Ok(hasher.finalize().into())
}

fn create_vault_verifier(passphrase: &str) -> AppResult<String> {
    let mut salt = [0u8; SALT_LEN];
    OsRng.fill_bytes(&mut salt);
    let digest = verifier_digest(passphrase, &salt)?;
    Ok(format!(
        "{VERIFIER_PREFIX}:{}:{}",
        hex::encode(salt),
        hex::encode(digest)
    ))
}

fn constant_time_eq(lhs: &[u8], rhs: &[u8]) -> bool {
    if lhs.len() != rhs.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&a, &b) in lhs.iter().zip(rhs.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn verify_vault_verifier(stored: &str, passphrase: &str) -> AppResult<bool> {
    let mut parts = stored.split(':');
    let (salt_hex, digest_hex) = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(VERIFIER_PREFIX), Some(salt), Some(digest), None) => (salt, digest),
        _ => {
            return Err(AppError::Encryption(
                "malformed or unsupported vault verifier".to_string(),
            ));
        }
    };

    let salt_bytes = hex::decode(salt_hex)
        .map_err(|_| AppError::Encryption("malformed vault verifier salt".to_string()))?;
    let salt: [u8; SALT_LEN] = salt_bytes
        .try_into()
        .map_err(|_| AppError::Encryption("invalid vault verifier salt length".to_string()))?;

    let expected_digest = hex::decode(digest_hex)
        .map_err(|_| AppError::Encryption("malformed vault verifier digest".to_string()))?;
    let actual_digest = verifier_digest(passphrase, &salt)?;
    Ok(constant_time_eq(&expected_digest, &actual_digest))
}

fn read_chunk(reader: &mut impl Read, buf: &mut Vec<u8>, max_len: usize) -> io::Result<usize> {
    buf.clear();
    buf.reserve(max_len);
    let mut remaining = max_len;
    let mut temp = [0u8; 8192];
    while remaining > 0 {
        let to_read = remaining.min(temp.len());
        match reader.read(&mut temp[..to_read]) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&temp[..n]);
                remaining -= n;
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(buf.len())
}

fn is_at_eof(reader: &mut BufReader<File>) -> io::Result<bool> {
    loop {
        match reader.fill_buf() {
            Ok(slice) => return Ok(slice.is_empty()),
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
}

fn read_exact_or_crypto_err(
    reader: &mut impl Read,
    buf: &mut [u8],
    eof_message: &str,
) -> AppResult<()> {
    match reader.read_exact(buf) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::UnexpectedEof => {
            Err(AppError::Encryption(eof_message.to_string()))
        }
        Err(err) => Err(AppError::Io(err)),
    }
}

fn encrypt_file_to_staged(
    src: &Path,
    dst: &Path,
    passphrase: &str,
    chunk_size: u32,
) -> AppResult<TempFileGuard> {
    let header = VaultHeader::generate(chunk_size)?;
    let cipher = build_cipher(passphrase, &header.salt)?;
    let chunk_cap = usize::try_from(header.chunk_size)
        .map_err(|_| AppError::Encryption("chunk size exceeds addressable memory".to_string()))?;

    let mut reader = BufReader::new(File::open(src)?);
    let staged = TempFileGuard::sibling_for(dst)?;

    {
        let mut writer = BufWriter::new(File::create(staged.path())?);
        writer.write_all(&header.encode())?;

        let mut current = Vec::with_capacity(chunk_cap);
        let mut next = Vec::with_capacity(chunk_cap);
        read_chunk(&mut reader, &mut current, chunk_cap)?;

        let mut chunk_index = 0u32;
        loop {
            let is_final = if current.len() < chunk_cap {
                true
            } else {
                read_chunk(&mut reader, &mut next, chunk_cap)? == 0
            };

            let nonce = chunk_nonce(&header.base_nonce, chunk_index);
            let aad = chunk_aad(chunk_index, is_final);
            let ciphertext = cipher
                .encrypt(
                    &nonce,
                    Payload {
                        msg: &current,
                        aad: &aad,
                    },
                )
                .map_err(|_| AppError::Encryption("AES-256-GCM encryption failed".to_string()))?;

            let frame_len = u32::try_from(ciphertext.len())
                .map_err(|_| AppError::Encryption("encrypted frame length overflow".to_string()))?;
            writer.write_all(&frame_len.to_le_bytes())?;
            writer.write_all(&ciphertext)?;

            if is_final {
                break;
            }

            std::mem::swap(&mut current, &mut next);
            chunk_index = chunk_index
                .checked_add(1)
                .ok_or_else(|| AppError::Encryption("vault chunk index overflow".to_string()))?;
        }

        writer.flush()?;
    }

    Ok(staged)
}

fn decrypt_file_to_staged(src: &Path, dst: &Path, passphrase: &str) -> AppResult<TempFileGuard> {
    let mut reader = BufReader::new(File::open(src)?);

    let mut header_bytes = [0u8; HEADER_LEN];
    read_exact_or_crypto_err(&mut reader, &mut header_bytes, "truncated vault header")?;
    let header = VaultHeader::decode(&header_bytes)?;
    let cipher = build_cipher(passphrase, &header.salt)?;

    let max_frame_len = usize::try_from(header.chunk_size)
        .ok()
        .and_then(|size| size.checked_add(GCM_TAG_LEN))
        .ok_or_else(|| {
            AppError::Encryption("vault frame length exceeds platform bounds".to_string())
        })?;

    let staged = TempFileGuard::sibling_for(dst)?;

    {
        let mut writer = BufWriter::new(File::create(staged.path())?);
        let mut frame_len_bytes = [0u8; 4];
        let mut ciphertext = Vec::new();
        let mut chunk_index = 0u32;

        loop {
            read_exact_or_crypto_err(
                &mut reader,
                &mut frame_len_bytes,
                "truncated vault frame length",
            )?;
            let frame_len = usize::try_from(u32::from_le_bytes(frame_len_bytes)).map_err(|_| {
                AppError::Encryption("vault frame length exceeds addressable memory".to_string())
            })?;
            if frame_len < GCM_TAG_LEN || frame_len > max_frame_len {
                return Err(AppError::Encryption(format!(
                    "invalid vault frame length {frame_len}"
                )));
            }

            ciphertext.resize(frame_len, 0);
            read_exact_or_crypto_err(
                &mut reader,
                &mut ciphertext,
                "truncated vault frame payload",
            )?;

            // Checking EOF before decrypting binds the final-chunk bit into GCM AAD,
            // so truncating trailing chunks or appending extra bytes fails authentication.
            let is_final = is_at_eof(&mut reader)?;
            let nonce = chunk_nonce(&header.base_nonce, chunk_index);
            let aad = chunk_aad(chunk_index, is_final);
            let plaintext = cipher
                .decrypt(
                    &nonce,
                    Payload {
                        msg: &ciphertext,
                        aad: &aad,
                    },
                )
                .map_err(|_| {
                    AppError::Encryption(
                        "vault decryption failed: invalid passphrase or corrupted ciphertext"
                            .to_string(),
                    )
                })?;

            writer.write_all(&plaintext)?;

            if is_final {
                break;
            }

            chunk_index = chunk_index
                .checked_add(1)
                .ok_or_else(|| AppError::Encryption("vault chunk index overflow".to_string()))?;
        }

        writer.flush()?;
    }

    Ok(staged)
}

/// Encrypts `src` into `dst` using the streaming `LECTRA_V1` AES-256-GCM chunked format
/// via a sibling temporary file that is atomically renamed into place on completion.
///
/// # Errors
///
/// Returns `AppError::InvalidInput` if `dst` has no file name, `AppError::Io` on file I/O
/// failures, or `AppError::Encryption` if key derivation or encryption fails.
pub fn encrypt_file_streaming(src: &Path, dst: &Path, passphrase: &str) -> AppResult<()> {
    encrypt_file_to_staged(src, dst, passphrase, DEFAULT_CHUNK_SIZE)?.persist(dst)
}

/// Decrypts a `LECTRA_V1` encrypted file `src` into `dst`, authenticating every chunk tag
/// and final-chunk marker before atomically renaming the temporary file to `dst`.
///
/// # Errors
///
/// Returns `AppError::Encryption` on wrong passphrase, invalid header, tampering, reordering,
/// or truncation (leaving no corrupt `dst` file), `AppError::InvalidInput` if `dst` has no
/// file name, or `AppError::Io` on file I/O failures.
pub fn decrypt_file_streaming(src: &Path, dst: &Path, passphrase: &str) -> AppResult<()> {
    decrypt_file_to_staged(src, dst, passphrase)?.persist(dst)
}

fn load_course_vault_state(state: &AppState, course_id: i64) -> AppResult<(bool, Vec<PathBuf>)> {
    state.db.with_conn(|conn| {
        let encrypted_flag: Option<i64> = conn
            .query_row(
                "SELECT local_vault_encrypted
                 FROM courses
                 WHERE id = ?1
                 ORDER BY account_id ASC
                 LIMIT 1",
                params![course_id],
                |row| row.get(0),
            )
            .optional()?;

        let Some(flag) = encrypted_flag else {
            return Err(AppError::NotFound(format!("course {course_id} not found")));
        };

        let mut stmt = conn.prepare(
            "SELECT local_video_path
             FROM lectures
             WHERE course_id = ?1
               AND local_video_path IS NOT NULL
               AND TRIM(local_video_path) != ''
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![course_id], |row| row.get::<_, String>(0))?;

        let mut seen = HashSet::new();
        let mut paths = Vec::new();
        for raw in rows {
            let trimmed = raw?.trim().to_string();
            if trimmed.is_empty() {
                continue;
            }
            let path = PathBuf::from(trimmed);
            if seen.insert(path.clone()) {
                paths.push(path);
            }
        }

        Ok((flag != 0, paths))
    })
}

fn encrypt_course_vault(
    state: &AppState,
    course_id: i64,
    video_paths: &[PathBuf],
    passphrase: &str,
) -> AppResult<VaultToggleReport> {
    let mut staged_outputs = Vec::new();
    for plain_path in video_paths {
        if !plain_path.is_file() {
            continue;
        }
        let vault_path = vault_path_for(plain_path);
        let staged =
            encrypt_file_to_staged(plain_path, &vault_path, passphrase, DEFAULT_CHUNK_SIZE)?;
        staged_outputs.push((plain_path.clone(), vault_path, staged));
    }

    let verifier = create_vault_verifier(passphrase)?;
    let files_processed = staged_outputs.len();
    let mut committed_vaults = Vec::with_capacity(files_processed);

    for (plain_path, vault_path, staged) in staged_outputs {
        if let Err(err) = staged.persist(&vault_path) {
            for (_, written_vault) in &committed_vaults {
                let _ = fs::remove_file(written_vault);
            }
            return Err(err);
        }
        committed_vaults.push((plain_path, vault_path));
    }

    let keyring_key = vault_keyring_key(course_id);
    if let Err(err) = state.credentials.store_secret(&keyring_key, &verifier) {
        for (_, written_vault) in &committed_vaults {
            let _ = fs::remove_file(written_vault);
        }
        return Err(err);
    }

    if let Err(err) = state.db.with_conn(|conn| {
        conn.execute(
            "UPDATE courses SET local_vault_encrypted = 1 WHERE id = ?1",
            params![course_id],
        )?;
        Ok(())
    }) {
        let _ = state.credentials.delete_secret(&keyring_key);
        for (_, written_vault) in &committed_vaults {
            let _ = fs::remove_file(written_vault);
        }
        return Err(err);
    }

    for (plain_path, _) in &committed_vaults {
        fs::remove_file(plain_path)?;
    }

    Ok(VaultToggleReport {
        course_id,
        encrypted: true,
        files_processed,
    })
}

fn decrypt_course_vault(
    state: &AppState,
    course_id: i64,
    video_paths: &[PathBuf],
    passphrase: &str,
) -> AppResult<VaultToggleReport> {
    let keyring_key = vault_keyring_key(course_id);
    if let Some(stored_verifier) = state.credentials.load_secret(&keyring_key)? {
        if !verify_vault_verifier(&stored_verifier, passphrase)? {
            return Err(AppError::Encryption(
                "incorrect vault passphrase".to_string(),
            ));
        }
    }

    let mut staged_outputs = Vec::new();
    for plain_path in video_paths {
        let vault_path = vault_path_for(plain_path);
        if !vault_path.is_file() {
            continue;
        }
        let staged = decrypt_file_to_staged(&vault_path, plain_path, passphrase)?;
        staged_outputs.push((plain_path.clone(), vault_path, staged));
    }

    let files_processed = staged_outputs.len();
    let mut committed_plains = Vec::with_capacity(files_processed);

    for (plain_path, vault_path, staged) in staged_outputs {
        if let Err(err) = staged.persist(&plain_path) {
            for (written_plain, _) in &committed_plains {
                let _ = fs::remove_file(written_plain);
            }
            return Err(err);
        }
        committed_plains.push((plain_path, vault_path));
    }

    if let Err(err) = state.db.with_conn(|conn| {
        conn.execute(
            "UPDATE courses SET local_vault_encrypted = 0 WHERE id = ?1",
            params![course_id],
        )?;
        Ok(())
    }) {
        for (written_plain, _) in &committed_plains {
            let _ = fs::remove_file(written_plain);
        }
        return Err(err);
    }

    state.credentials.delete_secret(&keyring_key)?;

    for (_, vault_path) in &committed_plains {
        fs::remove_file(vault_path)?;
    }

    Ok(VaultToggleReport {
        course_id,
        encrypted: false,
        files_processed,
    })
}

/// Toggles AES-256-GCM vault encryption for all offline video files belonging to `course_id`.
///
/// # Errors
///
/// Returns `AppError::InvalidInput` if `course_id <= 0` or `passphrase.len() < 8`,
/// `AppError::NotFound` if the course does not exist, `AppError::Encryption` on wrong
/// passphrase or corrupted ciphertext, `AppError::Keyring` on credential store failures,
/// `AppError::Database` on SQL failures, or `AppError::Io` on filesystem errors.
pub fn toggle_course_vault_encryption_in_state(
    state: &AppState,
    course_id: i64,
    passphrase: &str,
) -> AppResult<VaultToggleReport> {
    if course_id <= 0 {
        return Err(AppError::InvalidInput(format!(
            "course_id must be positive, got {course_id}"
        )));
    }
    if passphrase.len() < MIN_PASSPHRASE_LEN {
        return Err(AppError::InvalidInput(format!(
            "vault passphrase must be at least {MIN_PASSPHRASE_LEN} characters"
        )));
    }

    let (currently_encrypted, video_paths) = load_course_vault_state(state, course_id)?;
    if currently_encrypted {
        decrypt_course_vault(state, course_id, &video_paths, passphrase)
    } else {
        encrypt_course_vault(state, course_id, &video_paths, passphrase)
    }
}

/// Toggles AES-256-GCM encryption for a course's offline video archive.
///
/// # Errors
///
/// Propagates validation, lookup, cryptographic, keyring, database, and I/O errors from
/// `toggle_course_vault_encryption_in_state`.
#[allow(clippy::needless_pass_by_value)]
#[tauri::command]
pub async fn toggle_course_vault_encryption(
    state: tauri::State<'_, AppState>,
    course_id: i64,
    passphrase: String,
) -> AppResult<VaultToggleReport> {
    let app_state = state.inner().clone();
    tokio::task::spawn_blocking(move || {
        toggle_course_vault_encryption_in_state(&app_state, course_id, &passphrase)
    })
    .await
    .map_err(|err| AppError::Encryption(format!("vault task failed: {err}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("lectra-vault-{label}-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn seed_course_with_lectures(db: &Database, course_id: i64, video_paths: &[PathBuf]) {
        db.with_tx(|tx| {
            tx.execute(
                "INSERT OR IGNORE INTO accounts (id, label, account_type, portal_subdomain, keyring_service_key)
                 VALUES ('acc-1', 'Personal', 'personal', 'www', 'account:acc-1')",
                [],
            )?;
            tx.execute(
                "INSERT INTO courses (id, account_id, title, local_vault_encrypted)
                 VALUES (?1, 'acc-1', ?2, 0)",
                params![course_id, format!("Course {course_id}")],
            )?;
            tx.execute(
                "INSERT INTO sections (id, course_id, account_id, object_index, title)
                 VALUES (?1, ?2, 'acc-1', 1, 'Section 1')",
                params![course_id * 10, course_id],
            )?;

            for (idx, path) in video_paths.iter().enumerate() {
                let lecture_id = course_id * 100 + i64::try_from(idx + 1).unwrap();
                tx.execute(
                    "INSERT INTO lectures (id, section_id, course_id, account_id, object_index, title, asset_type, offline_status, local_video_path)
                     VALUES (?1, ?2, ?3, 'acc-1', ?4, ?5, 'Video', 'complete', ?6)",
                    params![
                        lecture_id,
                        course_id * 10,
                        course_id,
                        i64::try_from(idx + 1).unwrap(),
                        format!("Lecture {}", idx + 1),
                        path.to_string_lossy().into_owned(),
                    ],
                )?;
            }
            Ok(())
        })
        .unwrap();
    }

    fn course_encrypted_flag(db: &Database, course_id: i64) -> i64 {
        db.with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT local_vault_encrypted FROM courses WHERE id = ?1",
                params![course_id],
                |row| row.get(0),
            )?)
        })
        .unwrap()
    }

    #[test]
    fn streaming_roundtrip_multi_chunk_and_empty_files_are_byte_identical() {
        let tmp = TempDirGuard::new("roundtrip");
        let passphrase = "correct-horse-battery-staple";

        let large_src = tmp.path().join("lecture_large.mp4");
        let large_enc = tmp.path().join("lecture_large.mp4.lectra");
        let large_dec = tmp.path().join("lecture_large.dec.mp4");
        let payload_len = usize::try_from(DEFAULT_CHUNK_SIZE).unwrap() * 2 + 137;
        let payload: Vec<u8> = (0..payload_len)
            .map(|i| u8::try_from((i * 31 + 17) % 256).unwrap())
            .collect();
        fs::write(&large_src, &payload).unwrap();

        encrypt_file_streaming(&large_src, &large_enc, passphrase).unwrap();
        let encrypted_bytes = fs::read(&large_enc).unwrap();
        assert_eq!(&encrypted_bytes[0..9], &VAULT_MAGIC);
        assert_eq!(encrypted_bytes[9], VAULT_VERSION);
        assert_ne!(encrypted_bytes, payload);

        decrypt_file_streaming(&large_enc, &large_dec, passphrase).unwrap();
        assert_eq!(fs::read(&large_dec).unwrap(), payload);

        let exact_src = tmp.path().join("exact_chunk.bin");
        let exact_enc = tmp.path().join("exact_chunk.bin.lectra");
        let exact_dec = tmp.path().join("exact_chunk.dec.bin");
        let exact_payload = vec![0x5Au8; 64 * 3];
        fs::write(&exact_src, &exact_payload).unwrap();
        encrypt_file_to_staged(&exact_src, &exact_enc, passphrase, 64)
            .unwrap()
            .persist(&exact_enc)
            .unwrap();
        decrypt_file_streaming(&exact_enc, &exact_dec, passphrase).unwrap();
        assert_eq!(fs::read(&exact_dec).unwrap(), exact_payload);

        let empty_src = tmp.path().join("empty.bin");
        let empty_enc = tmp.path().join("empty.bin.lectra");
        let empty_dec = tmp.path().join("empty.dec.bin");
        fs::write(&empty_src, b"").unwrap();
        encrypt_file_streaming(&empty_src, &empty_enc, passphrase).unwrap();
        decrypt_file_streaming(&empty_enc, &empty_dec, passphrase).unwrap();
        assert!(fs::read(&empty_dec).unwrap().is_empty());
    }

    #[test]
    fn wrong_passphrase_fails_with_encryption_error_and_leaves_no_corrupt_dst() {
        let tmp = TempDirGuard::new("wrong-pass");
        let src = tmp.path().join("lesson.mp4");
        let enc = tmp.path().join("lesson.mp4.lectra");
        let dec = tmp.path().join("lesson.dec.mp4");
        fs::write(&src, b"top secret lecture stream bytes").unwrap();

        encrypt_file_streaming(&src, &enc, "valid-passphrase-123").unwrap();
        let ciphertext_before = fs::read(&enc).unwrap();

        let err = decrypt_file_streaming(&enc, &dec, "wrong-passphrase-999").unwrap_err();
        assert!(matches!(err, AppError::Encryption(_)));
        assert!(!dec.exists());
        assert_eq!(fs::read(&enc).unwrap(), ciphertext_before);
    }

    #[test]
    fn tampered_truncated_and_reordered_ciphertext_fail_with_encryption_error() {
        let tmp = TempDirGuard::new("tamper");
        let passphrase = "tamper-test-passphrase";
        let src = tmp.path().join("multi.mp4");
        let enc = tmp.path().join("multi.mp4.lectra");
        let payload: Vec<u8> = (0..180u8).collect();
        fs::write(&src, &payload).unwrap();

        encrypt_file_to_staged(&src, &enc, passphrase, 64)
            .unwrap()
            .persist(&enc)
            .unwrap();
        let original = fs::read(&enc).unwrap();

        let flipped_path = tmp.path().join("flipped.lectra");
        let mut flipped = original.clone();
        let last = flipped.len() - 1;
        flipped[last] ^= 0x01;
        fs::write(&flipped_path, &flipped).unwrap();
        let out_flipped = tmp.path().join("out_flipped.mp4");
        assert!(matches!(
            decrypt_file_streaming(&flipped_path, &out_flipped, passphrase),
            Err(AppError::Encryption(_))
        ));
        assert!(!out_flipped.exists());

        let first_frame_len =
            u32::from_le_bytes(original[HEADER_LEN..HEADER_LEN + 4].try_into().unwrap()) as usize;
        let truncated_chunk_path = tmp.path().join("truncated_chunk.lectra");
        fs::write(
            &truncated_chunk_path,
            &original[..HEADER_LEN + 4 + first_frame_len],
        )
        .unwrap();
        let out_trunc_chunk = tmp.path().join("out_trunc_chunk.mp4");
        assert!(matches!(
            decrypt_file_streaming(&truncated_chunk_path, &out_trunc_chunk, passphrase),
            Err(AppError::Encryption(_))
        ));
        assert!(!out_trunc_chunk.exists());

        let truncated_mid_path = tmp.path().join("truncated_mid.lectra");
        fs::write(&truncated_mid_path, &original[..original.len() - 5]).unwrap();
        let out_trunc_mid = tmp.path().join("out_trunc_mid.mp4");
        assert!(matches!(
            decrypt_file_streaming(&truncated_mid_path, &out_trunc_mid, passphrase),
            Err(AppError::Encryption(_))
        ));
        assert!(!out_trunc_mid.exists());

        let second_start = HEADER_LEN + 4 + first_frame_len;
        let second_frame_len =
            u32::from_le_bytes(original[second_start..second_start + 4].try_into().unwrap())
                as usize;
        let second_end = second_start + 4 + second_frame_len;
        let mut reordered = Vec::with_capacity(original.len());
        reordered.extend_from_slice(&original[..HEADER_LEN]);
        reordered.extend_from_slice(&original[second_start..second_end]);
        reordered.extend_from_slice(&original[HEADER_LEN..second_start]);
        reordered.extend_from_slice(&original[second_end..]);
        let reordered_path = tmp.path().join("reordered.lectra");
        fs::write(&reordered_path, &reordered).unwrap();
        let out_reordered = tmp.path().join("out_reordered.mp4");
        assert!(matches!(
            decrypt_file_streaming(&reordered_path, &out_reordered, passphrase),
            Err(AppError::Encryption(_))
        ));
        assert!(!out_reordered.exists());

        let mut trailing = original.clone();
        trailing.extend_from_slice(b"extra");
        let trailing_path = tmp.path().join("trailing.lectra");
        fs::write(&trailing_path, &trailing).unwrap();
        let out_trailing = tmp.path().join("out_trailing.mp4");
        assert!(matches!(
            decrypt_file_streaming(&trailing_path, &out_trailing, passphrase),
            Err(AppError::Encryption(_))
        ));
        assert!(!out_trailing.exists());
    }

    #[test]
    fn toggle_course_vault_encryption_toggles_0_to_1_to_0_and_protects_on_wrong_passphrase() {
        let tmp = TempDirGuard::new("toggle-e2e");
        let state = AppState::new_in_memory(tmp.path().join("data")).unwrap();

        let video_1 = tmp.path().join("course_500").join("lecture_1.mp4");
        let video_2 = tmp.path().join("course_500").join("lecture_2.mp4");
        fs::create_dir_all(video_1.parent().unwrap()).unwrap();
        let bytes_1 = b"lecture one video content 0123456789".to_vec();
        let bytes_2 = vec![0xABu8; 4096];
        fs::write(&video_1, &bytes_1).unwrap();
        fs::write(&video_2, &bytes_2).unwrap();

        seed_course_with_lectures(&state.db, 500, &[video_1.clone(), video_2.clone()]);

        let short_err = toggle_course_vault_encryption_in_state(&state, 500, "short7").unwrap_err();
        assert!(matches!(short_err, AppError::InvalidInput(_)));
        assert_eq!(course_encrypted_flag(&state.db, 500), 0);

        let passphrase = "super-secret-vault-key";
        let enc_report = toggle_course_vault_encryption_in_state(&state, 500, passphrase).unwrap();
        assert_eq!(
            enc_report,
            VaultToggleReport {
                course_id: 500,
                encrypted: true,
                files_processed: 2,
            }
        );
        assert_eq!(course_encrypted_flag(&state.db, 500), 1);

        let vault_1 = vault_path_for(&video_1);
        let vault_2 = vault_path_for(&video_2);
        assert!(vault_1.is_file());
        assert!(vault_2.is_file());
        assert!(!video_1.exists());
        assert!(!video_2.exists());

        let stored_verifier = state
            .credentials
            .load_secret(&vault_keyring_key(500))
            .unwrap()
            .expect("vault verifier should be stored in keyring");
        assert!(!stored_verifier.contains(passphrase));
        assert!(stored_verifier.starts_with("v1:"));

        let vault_1_before = fs::read(&vault_1).unwrap();
        let vault_2_before = fs::read(&vault_2).unwrap();
        let wrong_err =
            toggle_course_vault_encryption_in_state(&state, 500, "definitely-wrong-key")
                .unwrap_err();
        assert!(matches!(wrong_err, AppError::Encryption(_)));
        assert_eq!(course_encrypted_flag(&state.db, 500), 1);
        assert!(vault_1.is_file());
        assert!(vault_2.is_file());
        assert!(!video_1.exists());
        assert!(!video_2.exists());
        assert_eq!(fs::read(&vault_1).unwrap(), vault_1_before);
        assert_eq!(fs::read(&vault_2).unwrap(), vault_2_before);

        // Even if the keyring verifier is absent, staged GCM decryption must still reject
        // a wrong passphrase without touching any .lectra file or writing plaintext.
        state
            .credentials
            .delete_secret(&vault_keyring_key(500))
            .unwrap();
        let wrong_without_verifier =
            toggle_course_vault_encryption_in_state(&state, 500, "wrong-without-keyring")
                .unwrap_err();
        assert!(matches!(wrong_without_verifier, AppError::Encryption(_)));
        assert_eq!(course_encrypted_flag(&state.db, 500), 1);
        assert!(vault_1.is_file());
        assert!(vault_2.is_file());
        assert!(!video_1.exists());
        assert!(!video_2.exists());
        state
            .credentials
            .store_secret(&vault_keyring_key(500), &stored_verifier)
            .unwrap();

        let dec_report = toggle_course_vault_encryption_in_state(&state, 500, passphrase).unwrap();
        assert_eq!(
            dec_report,
            VaultToggleReport {
                course_id: 500,
                encrypted: false,
                files_processed: 2,
            }
        );
        assert_eq!(course_encrypted_flag(&state.db, 500), 0);
        assert!(video_1.is_file());
        assert!(video_2.is_file());
        assert!(!vault_1.exists());
        assert!(!vault_2.exists());
        assert_eq!(fs::read(&video_1).unwrap(), bytes_1);
        assert_eq!(fs::read(&video_2).unwrap(), bytes_2);
        assert_eq!(
            state
                .credentials
                .load_secret(&vault_keyring_key(500))
                .unwrap(),
            None
        );
    }
}
