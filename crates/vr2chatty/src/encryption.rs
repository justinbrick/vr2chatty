// Password-based encryption for secret settings fields using the `age` crate.
//
// Provides scrypt KDF + ChaCha20-Poly1305 AEAD encryption. Secrets are
// serialized to JSON, encrypted with a user-provided password, and
// base64-encoded for JSON-safe storage in the settings file.
//
// ## Verification
//
// A hardcoded magic string ("vr2chatty-password-verification") is stored
// alongside the actual secrets. On decryption, the magic string is verified
// to detect wrong passwords (rather than relying on age's decryption failure
// which may be ambiguous).

use age::secrecy::SecretString;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

/// Magic string embedded in encrypted secrets for password verification.
pub const MAGIC_STRING: &str = "vr2chatty-password-verification";

/// The plaintext secrets payload before encryption/after decryption.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct AgeSecretsPayload {
    magic: String,
    api_key: String,
}

/// Errors that can occur during encryption/decryption operations.
#[derive(Debug)]
pub enum EncryptionError {
    /// The password was incorrect (decryption failed or magic string mismatch).
    WrongPassword,
    /// The encrypted data is corrupt or tampered with.
    CorruptData(String),
    /// No encrypted secrets exist to operate on.
    NoSecrets,
    /// The password is too short (minimum 8 characters).
    PasswordTooShort,
    /// I/O or encoding error.
    Other(String),
}

impl std::fmt::Display for EncryptionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WrongPassword => write!(f, "incorrect password"),
            Self::CorruptData(msg) => write!(f, "corrupt encrypted data: {msg}"),
            Self::NoSecrets => write!(f, "no encrypted secrets found"),
            Self::PasswordTooShort => write!(f, "password must be at least 8 characters"),
            Self::Other(msg) => write!(f, "encryption error: {msg}"),
        }
    }
}

impl From<std::io::Error> for EncryptionError {
    fn from(e: std::io::Error) -> Self {
        EncryptionError::Other(e.to_string())
    }
}

/// Encrypt a `SecretsVault`-like payload with a password.
///
/// Returns a base64-encoded age ciphertext string suitable for storage in
/// `SettingsFile::encrypted_secrets`.
pub fn encrypt_secrets(
    secrets: &crate::settings::SecretsVault,
    password: &str,
) -> Result<String, EncryptionError> {
    if password.len() < 8 {
        return Err(EncryptionError::PasswordTooShort);
    }

    let payload = AgeSecretsPayload {
        magic: secrets.magic.clone(),
        api_key: secrets.api_key.clone(),
    };

    let plaintext = serde_json::to_vec(&payload)
        .map_err(|e| EncryptionError::Other(format!("serialization failed: {e}")))?;

    let passphrase = SecretString::from(password.to_string());
    let encryptor = age::Encryptor::with_user_passphrase(passphrase);

    let mut ciphertext = Vec::new();
    let mut writer = encryptor
        .wrap_output(&mut ciphertext)
        .map_err(|e| EncryptionError::Other(format!("encryption failed: {e}")))?;

    writer
        .write_all(&plaintext)
        .map_err(|e| EncryptionError::Other(format!("write failed: {e}")))?;

    writer
        .finish()
        .map_err(|e| EncryptionError::Other(format!("finish failed: {e}")))?;

    Ok(BASE64.encode(&ciphertext))
}

/// Decrypt a base64-encoded age ciphertext with a password.
///
/// Verifies the magic string before returning secrets.
/// Returns `EncryptionError::WrongPassword` if the password is incorrect
/// or the magic string doesn't match.
pub fn decrypt_secrets(
    ciphertext_b64: &str,
    password: &str,
) -> Result<crate::settings::SecretsVault, EncryptionError> {
    if password.len() < 8 {
        return Err(EncryptionError::PasswordTooShort);
    }

    let ciphertext = BASE64
        .decode(ciphertext_b64)
        .map_err(|e| EncryptionError::Other(format!("base64 decode failed: {e}")))?;

    let decryptor = match age::Decryptor::new(&ciphertext[..]) {
        Ok(d) => d,
        Err(e) => {
            return Err(EncryptionError::CorruptData(format!(
                "failed to parse age header: {e}"
            )));
        }
    };

    let passphrase = SecretString::from(password.to_string());

    let mut reader = match decryptor {
        age::Decryptor::Passphrase(d) => d
            .decrypt(&passphrase, None)
            .map_err(|_| EncryptionError::WrongPassword)?,
        age::Decryptor::Recipients(_) => {
            return Err(EncryptionError::CorruptData(
                "age file encrypted with keys, not passphrase".into(),
            ));
        }
    };

    let mut plaintext = Vec::new();
    reader
        .read_to_end(&mut plaintext)
        .map_err(|_| EncryptionError::WrongPassword)?;

    let payload: AgeSecretsPayload = match serde_json::from_slice(&plaintext) {
        Ok(p) => p,
        Err(e) => {
            return Err(EncryptionError::CorruptData(format!(
                "failed to deserialize decrypted payload: {e}"
            )));
        }
    };

    // Verify magic string.
    if payload.magic != MAGIC_STRING {
        return Err(EncryptionError::WrongPassword);
    }

    Ok(crate::settings::SecretsVault {
        magic: payload.magic,
        api_key: payload.api_key,
    })
}

/// Change the encryption password: decrypt with the old password,
/// re-encrypt with the new password.
///
/// Returns the new base64-encoded age ciphertext.
pub fn change_password(
    ciphertext_b64: &str,
    old_password: &str,
    new_password: &str,
) -> Result<String, EncryptionError> {
    let secrets = decrypt_secrets(ciphertext_b64, old_password)?;
    encrypt_secrets(&secrets, new_password)
}

/// Convenience function: load the settings file and decrypt its secrets
/// with the given password. Returns the decrypted vault.
pub fn decrypt_secrets_from_file(
    password: &str,
) -> Result<crate::settings::SecretsVault, EncryptionError> {
    let file = crate::settings::SettingsFile::load();
    let ciphertext = file.encrypted_secrets.ok_or(EncryptionError::NoSecrets)?;
    decrypt_secrets(&ciphertext, password)
}

// ── Tests ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::SecretsVault;

    fn make_vault(api_key: &str) -> SecretsVault {
        SecretsVault {
            magic: MAGIC_STRING.to_string(),
            api_key: api_key.to_string(),
        }
    }

    #[test]
    fn encrypt_decrypt_roundtrip() {
        let vault = make_vault("sk-test-abc123");
        let password = "my-secure-password";
        let ciphertext = encrypt_secrets(&vault, password).unwrap();
        let decrypted = decrypt_secrets(&ciphertext, password).unwrap();
        assert_eq!(decrypted.api_key, "sk-test-abc123");
        assert_eq!(decrypted.magic, MAGIC_STRING);
    }

    #[test]
    fn wrong_password_rejected() {
        let vault = make_vault("sk-test-abc123");
        let ciphertext = encrypt_secrets(&vault, "correct-password").unwrap();
        let result = decrypt_secrets(&ciphertext, "wrong-password");
        assert!(matches!(result, Err(EncryptionError::WrongPassword)));
    }

    #[test]
    fn tampered_ciphertext_rejected() {
        let vault = make_vault("sk-test-abc123");
        let ciphertext = encrypt_secrets(&vault, "password123").unwrap();
        // Tamper with the base64 by changing a character.
        let tampered = ciphertext.replace('A', "B");
        let result = decrypt_secrets(&tampered, "password123");
        assert!(result.is_err(), "tampered ciphertext should error");
    }

    #[test]
    fn change_password_works() {
        let vault = make_vault("sk-test-abc123");
        let old_pw = "old-password123";
        let new_pw = "new-password456";
        let old_cipher = encrypt_secrets(&vault, old_pw).unwrap();

        let new_cipher = change_password(&old_cipher, old_pw, new_pw).unwrap();

        // Old password should now fail.
        assert!(matches!(
            decrypt_secrets(&new_cipher, old_pw),
            Err(EncryptionError::WrongPassword)
        ));

        // New password should work.
        let decrypted = decrypt_secrets(&new_cipher, new_pw).unwrap();
        assert_eq!(decrypted.api_key, "sk-test-abc123");
    }

    #[test]
    fn magic_string_verified() {
        // Create a vault with wrong magic, encrypt, decrypt — should detect mismatch.
        let bad_vault = SecretsVault {
            magic: "wrong-magic".to_string(),
            api_key: "sk-test".to_string(),
        };
        let ciphertext = encrypt_secrets(&bad_vault, "password123").unwrap();
        let result = decrypt_secrets(&ciphertext, "password123");
        assert!(
            matches!(result, Err(EncryptionError::WrongPassword)),
            "wrong magic string should produce WrongPassword error"
        );
    }

    #[test]
    fn password_too_short_rejected() {
        let vault = make_vault("sk-test");
        let result = encrypt_secrets(&vault, "short");
        assert!(matches!(result, Err(EncryptionError::PasswordTooShort)));
    }

    #[test]
    fn empty_string_rejected() {
        let result = decrypt_secrets("", "password123");
        assert!(result.is_err(), "empty ciphertext should error");
    }

    #[test]
    fn different_api_keys_produce_different_ciphertext() {
        let vault1 = make_vault("sk-aaa");
        let vault2 = make_vault("sk-bbb");
        let pw = "password123";
        let ct1 = encrypt_secrets(&vault1, pw).unwrap();
        let ct2 = encrypt_secrets(&vault2, pw).unwrap();
        assert_ne!(
            ct1, ct2,
            "different secrets should produce different ciphertext"
        );
    }

    #[test]
    fn same_input_different_ciphertext() {
        // age uses random nonces, so encrypting the same data twice should
        // produce different ciphertext (semantic security).
        let vault = make_vault("sk-test");
        let pw = "password123";
        let ct1 = encrypt_secrets(&vault, pw).unwrap();
        let ct2 = encrypt_secrets(&vault, pw).unwrap();
        assert_ne!(
            ct1, ct2,
            "same input should produce different ciphertext (random nonce)"
        );
        // Both should decrypt to the same value.
        assert_eq!(
            decrypt_secrets(&ct1, pw).unwrap().api_key,
            decrypt_secrets(&ct2, pw).unwrap().api_key,
        );
    }
}
