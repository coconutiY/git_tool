//! 凭证管理：IDEA 风格的本地加密文件存储（主密码 + Argon2id + XChaCha20-Poly1305）。
//!
//! 保密约定：
//! - secret 只存在加密文件内，绝不写入日志/明文配置文件/命令行参数。
//! - 内存中的明文在使用后 `zeroize`。
//! - 本模块的 `Credential` 不实现 `Debug`，避免被意外打印进日志。

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use zeroize::Zeroize;

const MAGIC: &[u8; 8] = b"GTCRED01";
const KDF_MEMORY_KIB: u32 = 64 * 1024;
const KDF_TIME: u32 = 3;
const KDF_LANES: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CredentialKind {
    UsernamePassword,
    Token,
    SshPassphrase,
}

impl CredentialKind {
    pub fn label(self) -> &'static str {
        match self {
            CredentialKind::UsernamePassword => crate::t!(CredUserPass),
            CredentialKind::Token => crate::t!(CredToken),
            CredentialKind::SshPassphrase => crate::t!(CredSshPass),
        }
    }
}

/// 一条凭证。不实现 Debug，避免被意外打印。
#[derive(Clone, Serialize, Deserialize)]
pub struct Credential {
    pub id: String,
    /// 匹配键：主机或仓储地址（如 github.com / ssh 主机名）
    pub host: String,
    pub username: String,
    pub kind: CredentialKind,
    pub secret: String,
    pub last_used: Option<String>,
}

impl Credential {
    pub fn new(
        host: impl Into<String>,
        username: impl Into<String>,
        kind: CredentialKind,
        secret: impl Into<String>,
    ) -> Self {
        Credential {
            id: random_id(),
            host: host.into(),
            username: username.into(),
            kind,
            secret: secret.into(),
            last_used: None,
        }
    }
}

fn random_id() -> String {
    use rand::RngCore;
    let mut buf = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn random_bytes<const N: usize>() -> [u8; N] {
    use rand::RngCore;
    let mut buf = [0u8; N];
    rand::thread_rng().fill_bytes(&mut buf);
    buf
}

/// 默认凭证文件位置：%APPDATA%/git_tool/credentials.enc（或 $XDG_DATA_HOME）
pub fn default_store_path() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA") {
        PathBuf::from(appdata).join("git_tool").join("credentials.enc")
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home).join(".config").join("git_tool").join("credentials.enc")
    } else {
        PathBuf::from("credentials.enc")
    }
}

/// 加密凭证库。仅在解锁后持有派生密钥，锁定即清零。
pub struct Vault {
    path: PathBuf,
    key: Option<[u8; 32]>,
    salt: [u8; 16],
    items: Vec<Credential>,
}

#[derive(Serialize, Deserialize)]
struct PlainData {
    items: Vec<Credential>,
}

impl Vault {
    /// 空库实例（未解锁）；已打开的库用 unlock/create 得到
    pub fn new(path: PathBuf) -> Self {
        Vault {
            path,
            key: None,
            salt: [0u8; 16],
            items: Vec::new(),
        }
    }

    pub fn is_unlocked(&self) -> bool {
        self.key.is_some()
    }

    /// 读取文件头部元数据（不加密的部分）
    fn read_header(path: &Path) -> Result<([u8; 16], [u8; 12], [u8; 24], Vec<u8>), String> {
        let data = std::fs::read(path).map_err(|e| crate::tr!(VaultReadFailed, e))?;
        if data.len() < 8 + 16 + 12 + 24 + 16 {
            return Err(crate::t!(VaultCorrupt).into());
        }
        if &data[..8] != MAGIC {
            return Err(crate::t!(VaultUnknownFormat).into());
        }
        let mut salt = [0u8; 16];
        salt.copy_from_slice(&data[8..24]);
        let mut params = [0u8; 12];
        params.copy_from_slice(&data[24..36]);
        let mut nonce = [0u8; 24];
        nonce.copy_from_slice(&data[36..60]);
        let ciphertext = data[60..].to_vec();
        Ok((salt, params, nonce, ciphertext))
    }

    fn derive_key(master: &str, salt: &[u8; 16], params: &[u8; 12]) -> Result<[u8; 32], String> {
        use argon2::{Algorithm, Argon2, Params, Version};
        let m = u32::from_le_bytes([params[0], params[1], params[2], params[3]]);
        let t = u32::from_le_bytes([params[4], params[5], params[6], params[7]]);
        let p = u32::from_le_bytes([params[8], params[9], params[10], params[11]]);
        let params = Params::new(m.max(1024), t.max(1), p.max(1), Some(32))
            .map_err(|e| crate::tr!(VaultBadKdf, e))?;
        let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let mut key = [0u8; 32];
        argon
            .hash_password_into(master.as_bytes(), salt, &mut key)
            .map_err(|e| crate::tr!(VaultDeriveFailed, e))?;
        Ok(key)
    }

    /// 首次创建库：生成新盐+参数，写入空库
    pub fn create(path: &Path, master: &str) -> Result<Vault, String> {
        if path.exists() {
            return Err(crate::t!(VaultExists).into());
        }
        let salt = random_bytes::<16>();
        let params_bytes = encode_params();
        let key = Self::derive_key(master, &salt, &params_bytes)?;
        let vault = Vault {
            path: path.to_path_buf(),
            key: Some(key),
            salt,
            items: Vec::new(),
        };
        vault.save()?;
        Ok(vault)
    }

    /// 用主密码解锁
    pub fn unlock(path: &Path, master: &str) -> Result<Vault, String> {
        let (salt, params, nonce, ciphertext) = Self::read_header(path)?;
        let key = Self::derive_key(master, &salt, &params)?;
        let plain = decrypt(&key, &nonce, &ciphertext)?;
        let data: PlainData = serde_json::from_slice(&plain)
            .map_err(|_| crate::t!(VaultBadPassOrCorrupt).to_string())?;
        let mut plain = plain;
        plain.zeroize();
        Ok(Vault {
            path: path.to_path_buf(),
            key: Some(key),
            salt,
            items: data.items,
        })
    }

    pub fn lock(&mut self) {
        if let Some(k) = self.key.as_mut() {
            k.zeroize();
        }
        self.key = None;
        for it in self.items.iter_mut() {
            it.secret.zeroize();
        }
        self.items.clear();
    }

    pub fn items(&self) -> &[Credential] {
        &self.items
    }

    pub fn add(&mut self, cred: Credential) -> Result<(), String> {
        if self.key.is_none() {
            return Err(crate::t!(VaultNotUnlocked).into());
        }
        self.items.push(cred);
        self.save()
    }

    pub fn update(
        &mut self,
        id: &str,
        host: String,
        username: String,
        kind: CredentialKind,
        secret: String,
    ) -> Result<(), String> {
        let item = self
            .items
            .iter_mut()
            .find(|c| c.id == id)
            .ok_or_else(|| crate::t!(CredNotFound).to_string())?;
        item.host = host;
        item.username = username;
        item.kind = kind;
        if !secret.is_empty() && secret != "••••••••" {
            item.secret = secret;
        }
        self.save()
    }

    pub fn remove(&mut self, id: &str) -> Result<(), String> {
        self.items.retain(|c| c.id != id);
        self.save()
    }

    /// 按主机+用户名（或仅主机）查找凭证
    pub fn find(&self, host: &str, username: Option<&str>) -> Option<Credential> {
        let host_l = host.to_lowercase();
        let candidates = self
            .items
            .iter()
            .filter(|c| c.host.to_lowercase() == host_l);
        match username {
            Some(u) => candidates
                .clone()
                .find(|c| c.username == u)
                .cloned()
                .or_else(|| candidates.clone().next().cloned()),
            None => candidates.clone().next().cloned(),
        }
    }

    fn save(&self) -> Result<(), String> {
        let key = self
            .key
            .as_ref()
            .ok_or_else(|| crate::t!(VaultNotUnlocked).to_string())?;
        let data = PlainData {
            items: self.items.clone(),
        };
        let mut json = serde_json::to_vec(&data).map_err(|e| crate::tr!(CredSerializeFailed, e))?;
        let nonce = random_bytes::<24>();
        let ciphertext = encrypt(key, &nonce, &json)?;
        json.zeroize();

        let params = encode_params();
        let mut out = Vec::with_capacity(8 + 16 + 12 + 24 + ciphertext.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&self.salt);
        out.extend_from_slice(&params);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ciphertext);

        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| crate::tr!(CreateDirFailed, e))?;
        }
        std::fs::write(&self.path, out).map_err(|e| crate::tr!(VaultWriteFailed, e))?;
        Ok(())
    }
}

fn encode_params() -> [u8; 12] {
    let mut out = [0u8; 12];
    out[0..4].copy_from_slice(&KDF_MEMORY_KIB.to_le_bytes());
    out[4..8].copy_from_slice(&KDF_TIME.to_le_bytes());
    out[8..12].copy_from_slice(&KDF_LANES.to_le_bytes());
    out
}

fn encrypt(key: &[u8; 32], nonce: &[u8; 24], plaintext: &[u8]) -> Result<Vec<u8>, String> {
    let key = Key::from(*key);
    let nonce = XNonce::from(*nonce);
    let cipher = XChaCha20Poly1305::new(&key);
    cipher
        .encrypt(&nonce, plaintext)
        .map_err(|e| crate::tr!(VaultEncryptFailed, e))
}

fn decrypt(key: &[u8; 32], nonce: &[u8; 24], ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    let key = Key::from(*key);
    let nonce = XNonce::from(*nonce);
    let cipher = XChaCha20Poly1305::new(&key);
    cipher
        .decrypt(&nonce, ciphertext)
        .map_err(|_| crate::t!(VaultBadPassOrCorrupt).to_string())
}

/// 本地日志/输出脱敏：清掉 URL 内嵌凭据、token、Authorization 等
pub fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        out.push_str(&redact_line(line));
        out.push('\n');
    }
    if !text.ends_with('\n') {
        out.pop();
    }
    out
}

pub(crate) fn redact_line(line: &str) -> String {
    // URL 内嵌 user:pass@
    let mut s = line.to_string();
    if let Some(idx) = s.find("://") {
        let after = &s[idx + 3..];
        if let Some(at) = after.find('@') {
            let before_at = &after[..at];
            if before_at.contains(':') || !before_at.contains('/') {
                let cred = &after[..at];
                let masked = cred
                    .split_once(':')
                    .map(|(u, _)| format!("{u}:***"))
                    .unwrap_or_else(|| "***".to_string());
                let mut next = String::new();
                next.push_str(&s[..idx + 3]);
                next.push_str(&masked);
                next.push('@');
                next.push_str(&after[at + 1..]);
                s = next;
            }
        }
    }
    // Authorization: Bearer xxx / Basic xxx
    // 查找结果还要用于原文的字节下标，Unicode 大小写转换可能改变长度。
    let lower = s.to_ascii_lowercase();
    if let Some(pos) = lower.find("authorization:") {
        let rest = &s[pos + "authorization:".len()..];
        let trimmed = rest.trim_start();
        let keep = trimmed.split_whitespace().next().unwrap_or("");
        let prefix = &s[..pos + "authorization:".len()];
        let _ = keep;
        return format!("{prefix} ***");
    }
    if lower.contains("bearer ") {
        if let Some(pos) = lower.find("bearer ") {
            return format!("{}***", &s[..pos + "bearer ".len()]);
        }
    }
    // password=xxx / token=xxx / secret=xxx
    for key in ["password=", "passwd=", "token=", "secret=", "api_key=", "apikey="] {
        if let Some(pos) = lower.find(key) {
            let val_start = pos + key.len();
            let rest = &s[val_start..];
            let end = rest.find(|c: char| c == '&' || c == ' ' || c == ';').unwrap_or(rest.len());
            let mut next = String::new();
            next.push_str(&s[..val_start]);
            next.push_str("***");
            next.push_str(&rest[end..]);
            return next;
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("git_tool_cred_{}_{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("credentials.enc")
    }

    #[test]
    fn create_unlock_crud_roundtrip() {
        let path = tmp_path("crud");
        let mut v = Vault::create(&path, "master-pass").unwrap();
        assert!(v.is_unlocked());
        v.add(Credential::new("github.com", "alice", CredentialKind::UsernamePassword, "s3cret"))
            .unwrap();
        v.add(Credential::new("gitlab.com", "bob", CredentialKind::Token, "glpat-xxx"))
            .unwrap();
        assert_eq!(v.items().len(), 2);
        v.lock();
        assert!(!v.is_unlocked());

        // 错误密码
        assert!(Vault::unlock(&path, "wrong").is_err());
        // 正确密码
        let mut v2 = Vault::unlock(&path, "master-pass").unwrap();
        assert_eq!(v2.items().len(), 2);
        let c = v2.find("github.com", Some("alice")).unwrap();
        assert_eq!(c.secret, "s3cret");
        let id = c.id.clone();
        v2.update(&id, "github.com".into(), "alice".into(), CredentialKind::UsernamePassword, "new".into())
            .unwrap();
        assert_eq!(v2.find("github.com", None).unwrap().secret, "new");
        v2.remove(&id).unwrap();
        assert!(v2.find("github.com", None).is_none());
    }

    #[test]
    fn encrypted_file_does_not_contain_plaintext() {
        let path = tmp_path("plain");
        let mut v = Vault::create(&path, "master-pass").unwrap();
        v.add(Credential::new("github.com", "alice", CredentialKind::Token, "SUPERSECRET"))
            .unwrap();
        let raw = std::fs::read(&path).unwrap();
        let hay = String::from_utf8_lossy(&raw);
        assert!(!hay.contains("SUPERSECRET"));
        assert!(!hay.contains("github.com"));
        assert!(!hay.contains("alice"));
    }

    #[test]
    fn find_by_host_and_username_fallback() {
        let path = tmp_path("find");
        let mut v = Vault::create(&path, "pw").unwrap();
        v.add(Credential::new("github.com", "alice", CredentialKind::UsernamePassword, "a"))
            .unwrap();
        v.add(Credential::new("github.com", "bob", CredentialKind::UsernamePassword, "b"))
            .unwrap();
        assert_eq!(v.find("github.com", Some("bob")).unwrap().secret, "b");
        assert_eq!(v.find("GitHub.com", Some("bob")).unwrap().secret, "b");
        assert_eq!(v.find("github.com", Some("nobody")).unwrap().secret, "a");
        assert!(v.find("gitlab.com", None).is_none());
    }

    #[test]
    fn redact_hides_secrets() {
        assert_eq!(redact("https://user:pass@github.com/a.git"), "https://user:***@github.com/a.git");
        assert_eq!(redact("Authorization: Basic abc123"), "Authorization: ***");
        assert_eq!(redact("token=abc&x=1"), "token=***&x=1");
        assert_eq!(redact("normal text"), "normal text");
        assert_eq!(redact("https://github.com/a.git"), "https://github.com/a.git");
    }
}
