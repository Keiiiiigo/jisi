//! AI 助手配对：AI 助手自己把工作台加进配置，第一次连上来时在工作台里点「允许」。
//!
//! - 连接请求：`<数据目录>/agent-pairing/<助手>.<请求编号>.json`，由 MCP 进程写，工作台读。
//!   每条请求有自己的编号，允许 / 拒绝只作用于界面上看到的那一条。
//! - 钥匙：`<数据目录>/agent-keys/<助手>.json`（目录 0700、文件 0600，不跟随符号链接），
//!   由工作台批准时写，MCP 进程读来认证。凭证本身仍由控制库签发。
//! - 「助手」按 MCP 握手时自报的名字区分。同一台电脑、同一个系统用户下自称同名的程序会被当成
//!   同一个助手——这和以前把凭证明文写在助手配置文件里是同一个安全边界：本机同用户的程序
//!   本来就能读这些文件和数据库，工作台不把它当作防线。
//! - 两个目录都不进数据库，删掉就回到「没配对过」。

use crate::control::{AuthenticatedCredential, ControlStore, Scope};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use zeroize::{Zeroize, Zeroizing};

const KEYS_DIR: &str = "agent-keys";
const REQUESTS_DIR: &str = "agent-pairing";
const MAX_FILE_BYTES: u64 = 16 * 1024;
/// 配对签发的凭证有效期：一年。到期后 AI 助手下次连上来会再请求一次。
pub const CREDENTIAL_HOURS: i64 = 24 * 365;
/// MCP 服务器在 AI 助手配置里的名字。
pub const SERVER_NAME: &str = "jisi";
const MAX_CLIENT_ID: usize = 64;

#[derive(Debug, Clone)]
pub struct PairingDirs {
    keys: PathBuf,
    requests: PathBuf,
}

impl PairingDirs {
    pub fn at_root(root: &Path) -> Self {
        Self {
            keys: root.join(KEYS_DIR),
            requests: root.join(REQUESTS_DIR),
        }
    }
    fn key_path(&self, client_id: &str) -> PathBuf {
        self.keys.join(format!("{client_id}.json"))
    }
    fn request_path(&self, client_id: &str, request_id: &str) -> PathBuf {
        self.requests.join(format!("{client_id}.{request_id}.json"))
    }
    fn rejected_path(&self, request_id: &str) -> PathBuf {
        self.requests.join(format!("{request_id}.rejected"))
    }
}

/// 文件名用：只留小写字母、数字、`-`、`_`，其余换成 `-`；截到 64 个字符。对自己的结果再算一次不变。
pub fn client_id(name: &str) -> String {
    let mapped: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let truncated: String = mapped
        .trim_matches('-')
        .chars()
        .take(MAX_CLIENT_ID)
        .collect();
    let trimmed = truncated.trim_matches('-');
    if trimmed.is_empty() {
        "client".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn valid_client_id(value: &str) -> bool {
    !value.is_empty() && client_id(value) == value
}

fn valid_request_id(value: &str) -> bool {
    uuid::Uuid::parse_str(value).is_ok_and(|id| id.hyphenated().to_string() == value)
}

/// 常见 AI 助手在 MCP 握手里报的名字 → 给人看的名字。
pub fn display_name(name: &str) -> String {
    let trimmed = name.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "claude-code" => "Claude Code".to_owned(),
        "codex" | "codex-mcp-client" | "codex_mcp_client" => "Codex".to_owned(),
        "claude-ai" | "claude desktop" | "claude-desktop" => "Claude 桌面版".to_owned(),
        "cursor" | "cursor-vscode" => "Cursor".to_owned(),
        "" => "未知 AI 助手".to_owned(),
        _ => trimmed.chars().take(40).collect(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PairingKind {
    /// 第一次连，或者之前的连接被断开了。
    First,
    /// 之前的连接到期了。
    Renew,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingRequest {
    pub request_id: String,
    pub client_id: String,
    pub client_name: String,
    pub display_name: String,
    pub client_version: String,
    pub kind: PairingKind,
    pub requested_at_ms: i64,
    pub pid: u32,
    /// 启动这个 MCP 进程的程序（父进程）路径，由系统给出，让人能认出请求真的来自哪个 AI 助手。
    pub launcher: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeyFile {
    token: String,
    credential_id: String,
    label: String,
}

impl Drop for KeyFile {
    fn drop(&mut self) {
        self.token.zeroize();
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 建目录（0700）；已存在时必须是真目录，不是符号链接。
fn ensure_private_dir(dir: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Err(std::io::Error::other(
                "pairing directory is not a plain directory",
            ))
        }
        Ok(_) => {}
        Err(_) => fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?,
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

fn dir_is_plain(dir: &Path) -> bool {
    fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink())
}

/// 先写同目录临时文件（0600，不跟随符号链接）再改名，读的一方不会读到半个文件。
fn write_private(dir: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    ensure_private_dir(dir)?;
    let tmp = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// 读小文件：目录必须是真目录，文件不跟随符号链接，超过 16KB 不读。
fn read_private(dir: &Path, path: &Path) -> Option<Zeroizing<Vec<u8>>> {
    if !dir_is_plain(dir) {
        return None;
    }
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_FILE_BYTES).then_some(bytes)
}

fn read_key(dirs: &PairingDirs, client_id: &str) -> Option<KeyFile> {
    let bytes = read_private(&dirs.keys, &dirs.key_path(client_id))?;
    serde_json::from_slice(&bytes).ok()
}

fn write_key(dirs: &PairingDirs, client_id: &str, key: &KeyFile) -> std::io::Result<()> {
    let bytes = Zeroizing::new(serde_json::to_vec(key).map_err(std::io::Error::other)?);
    write_private(&dirs.keys, &dirs.key_path(client_id), &bytes)
}

/// 只删「还是那张凭证」的钥匙：别的进程刚换上的新钥匙不能被旧凭证失效顺手删掉。
fn remove_key_if(dirs: &PairingDirs, client_id: &str, credential_id: &str) {
    if read_key(dirs, client_id).is_some_and(|key| key.credential_id == credential_id) {
        let _ = fs::remove_file(dirs.key_path(client_id));
    }
}

/// 断开（撤销）某个凭证时，把指向它的钥匙一起删掉，那个 AI 助手下次连上来会重新请求。
pub fn remove_keys_for_credential(dirs: &PairingDirs, credential_id: &str) {
    if !dir_is_plain(&dirs.keys) {
        return;
    }
    let Ok(entries) = fs::read_dir(&dirs.keys) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            if valid_client_id(stem) {
                remove_key_if(dirs, stem, credential_id);
            }
        }
    }
}

fn write_request(dirs: &PairingDirs, request: &PairingRequest) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(request).map_err(std::io::Error::other)?;
    write_private(
        &dirs.requests,
        &dirs.request_path(&request.client_id, &request.request_id),
        &bytes,
    )
}

fn request_exists(dirs: &PairingDirs, request: &PairingRequest) -> bool {
    read_private(
        &dirs.requests,
        &dirs.request_path(&request.client_id, &request.request_id),
    )
    .is_some()
}

fn remove_request(dirs: &PairingDirs, request: &PairingRequest) {
    let _ = fs::remove_file(dirs.request_path(&request.client_id, &request.request_id));
}

fn pid_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: kill(pid, 0) 只检查进程是否存在，不发送信号。
    let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
    result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

#[cfg(target_os = "macos")]
fn launcher_path() -> Option<String> {
    // SAFETY: getppid 总是成功；proc_pidpath 最多写 buf.len() 字节并返回写入长度。
    let ppid = unsafe { libc::getppid() };
    let mut buf = vec![0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let len = unsafe { libc::proc_pidpath(ppid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if len <= 0 {
        return None;
    }
    buf.truncate(len as usize);
    String::from_utf8(buf).ok()
}

#[cfg(not(target_os = "macos"))]
fn launcher_path() -> Option<String> {
    None
}

/// 全部请求文件（含已不在的进程的），不做清理。
fn read_all_requests(dirs: &PairingDirs) -> Vec<(PathBuf, Option<PairingRequest>)> {
    if !dir_is_plain(&dirs.requests) {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(&dirs.requests) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("json"))
        .map(|path| {
            let parsed = read_private(&dirs.requests, &path)
                .and_then(|bytes| serde_json::from_slice::<PairingRequest>(&bytes).ok())
                .filter(|request| {
                    valid_client_id(&request.client_id)
                        && valid_request_id(&request.request_id)
                        && path == dirs.request_path(&request.client_id, &request.request_id)
                });
            (path, parsed)
        })
        .collect()
}

/// 工作台读待处理的请求：每个助手只给最新一条；发起请求的进程已经不在了的，顺手删掉。
pub fn list_requests(dirs: &PairingDirs) -> Vec<PairingRequest> {
    let mut latest: std::collections::BTreeMap<String, PairingRequest> = Default::default();
    for (path, parsed) in read_all_requests(dirs) {
        match parsed {
            Some(request) if pid_alive(request.pid) => {
                let keep = latest
                    .get(&request.client_id)
                    .is_none_or(|current| request.requested_at_ms > current.requested_at_ms);
                if keep {
                    latest.insert(request.client_id.clone(), request);
                }
            }
            // 每条请求的文件名唯一，删的只会是这一条，不会误删别的进程刚写的。
            _ => {
                let _ = fs::remove_file(&path);
            }
        }
    }
    prune_rejections(dirs);
    let mut requests: Vec<_> = latest.into_values().collect();
    requests.sort_by(|a, b| b.requested_at_ms.cmp(&a.requested_at_ms));
    requests
}

fn requests_of_client(dirs: &PairingDirs, client_id: &str) -> Vec<PairingRequest> {
    read_all_requests(dirs)
        .into_iter()
        .filter_map(|(_, parsed)| parsed)
        .filter(|request| request.client_id == client_id)
        .collect()
}

fn find_request(dirs: &PairingDirs, request_id: &str) -> Option<PairingRequest> {
    read_all_requests(dirs)
        .into_iter()
        .filter_map(|(_, parsed)| parsed)
        .find(|request| request.request_id == request_id)
}

/// 拒绝记号里写着发起请求的 pid；那个进程不在了，记号也就没用了。
fn prune_rejections(dirs: &PairingDirs) {
    let Ok(entries) = fs::read_dir(&dirs.requests) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("rejected") {
            continue;
        }
        let pid = read_private(&dirs.requests, &path)
            .and_then(|bytes| std::str::from_utf8(&bytes).ok()?.trim().parse::<u32>().ok());
        if !pid.is_some_and(pid_alive) {
            let _ = fs::remove_file(&path);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PairingAccess {
    Read,
    ReadWrite,
}

impl PairingAccess {
    fn scopes(self) -> Vec<Scope> {
        match self {
            Self::Read => vec![Scope::Read],
            Self::ReadWrite => vec![Scope::Read, Scope::Business],
        }
    }
}

/// 批准界面上看到的那一条请求：签发凭证 → 写钥匙 → 收走这个助手的所有请求。
/// 请求已经换了（同名的新会话覆盖、进程退出）就返回冲突，让界面重新读。
/// 凭证只在 Rust 里经过，不回传界面。
pub fn approve(
    control: &ControlStore,
    dirs: &PairingDirs,
    request_id: &str,
    access: PairingAccess,
) -> Result<(), &'static str> {
    if !valid_request_id(request_id) {
        return Err("invalid_request");
    }
    let request = find_request(dirs, request_id).ok_or("pairing_request_gone")?;
    if !pid_alive(request.pid) {
        remove_request(dirs, &request);
        return Err("pairing_request_gone");
    }
    let issued = control
        .issue_credential(&request.display_name, &access.scopes(), CREDENTIAL_HOURS)
        .map_err(|error| error.code)?;
    let key = KeyFile {
        token: issued.token,
        credential_id: issued.credential_id,
        label: request.display_name.clone(),
    };
    if write_key(dirs, &request.client_id, &key).is_err() {
        let _ = control.revoke(&key.credential_id);
        return Err("pairing_key_write_failed");
    }
    for sibling in requests_of_client(dirs, &request.client_id) {
        remove_request(dirs, &sibling);
    }
    Ok(())
}

/// 拒绝界面上看到的那一条请求所属的助手：给它当前所有等待中的请求留拒绝记号再删请求。
/// 记号写不进去就不删请求、如实报错，免得等待的进程把「被拒绝」当成「请求丢了」又补发。
pub fn reject(dirs: &PairingDirs, request_id: &str) -> Result<(), &'static str> {
    if !valid_request_id(request_id) {
        return Err("invalid_request");
    }
    let request = find_request(dirs, request_id).ok_or("pairing_request_gone")?;
    for pending in requests_of_client(dirs, &request.client_id) {
        write_private(
            &dirs.requests,
            &dirs.rejected_path(&pending.request_id),
            pending.pid.to_string().as_bytes(),
        )
        .map_err(|_| "pairing_reject_write_failed")?;
        remove_request(dirs, &pending);
    }
    Ok(())
}

#[derive(Default)]
struct ClientState {
    client_id: Option<String>,
    client_name: String,
    client_version: String,
    display_name: String,
    /// 本进程当前等待中的请求。
    request: Option<PairingRequest>,
    request_failed: bool,
    rejected: bool,
}

/// 一次 MCP 连接的认证状态：环境变量凭证 → 钥匙文件 → 请求允许。
pub struct AgentSession {
    control: ControlStore,
    dirs: Option<PairingDirs>,
    credential: Mutex<Option<AuthenticatedCredential>>,
    /// 环境变量凭证因紧急停用或控制库暂时打不开而没认证成功时先留着，恢复后再试。
    deferred_token: Mutex<Option<Zeroizing<String>>>,
    client: Mutex<ClientState>,
}

impl AgentSession {
    pub fn authenticated(control: ControlStore, credential: AuthenticatedCredential) -> Self {
        Self {
            control,
            dirs: None,
            credential: Mutex::new(Some(credential)),
            deferred_token: Mutex::new(None),
            client: Mutex::new(ClientState::default()),
        }
    }

    /// 正式入口。`token` 是环境变量凭证（可能为空）：能认证就用；暂时受阻就留着重试；
    /// 确实无效就丢掉，等握手拿到助手名字再配对。
    pub fn with_pairing(control: ControlStore, mut token: String, root: &Path) -> Self {
        let mut credential = None;
        let mut deferred = None;
        if !token.is_empty() {
            let raw = Zeroizing::new(token.clone());
            match control.authenticate_token(&mut token) {
                Ok(value) => credential = Some(value),
                Err(error) if transient(error.code) => deferred = Some(raw),
                Err(_) => {}
            }
        }
        token.zeroize();
        Self {
            control,
            dirs: Some(PairingDirs::at_root(root)),
            credential: Mutex::new(credential),
            deferred_token: Mutex::new(deferred),
            client: Mutex::new(ClientState::default()),
        }
    }

    pub fn credential(&self) -> Option<AuthenticatedCredential> {
        self.credential.lock().ok().and_then(|slot| slot.clone())
    }

    fn set_credential(&self, credential: AuthenticatedCredential) {
        if let Ok(mut slot) = self.credential.lock() {
            *slot = Some(credential);
        }
    }

    fn has_deferred_token(&self) -> bool {
        self.deferred_token.lock().is_ok_and(|slot| slot.is_some())
    }

    /// 重试留着的环境变量凭证：成功就用；确实无效就丢掉；仍受阻就继续留着。
    fn retry_deferred_token(&self) -> Option<Result<(), &'static str>> {
        let mut slot = self.deferred_token.lock().ok()?;
        let raw = slot.as_ref()?;
        let mut token = String::from(raw.as_str());
        match self.control.authenticate_token(&mut token) {
            Ok(credential) => {
                *slot = None;
                drop(slot);
                self.set_credential(credential);
                Some(Ok(()))
            }
            Err(error) if transient(error.code) => Some(Err(error.code)),
            Err(_) => {
                *slot = None;
                None
            }
        }
    }

    /// MCP 握手时调用：还没有凭证就先找钥匙，找不到就写一条连接请求。
    pub fn on_initialize(&self, client_name: &str, client_version: &str) {
        let Some(dirs) = self.dirs.as_ref() else {
            return;
        };
        let id = client_id(client_name);
        {
            let Ok(mut client) = self.client.lock() else {
                return;
            };
            client.client_id = Some(id.clone());
            client.client_name = client_name.trim().chars().take(80).collect();
            client.client_version = client_version.trim().chars().take(40).collect();
            client.display_name = display_name(client_name);
        }
        if self.credential().is_some() || self.has_deferred_token() {
            return;
        }
        match self.try_key(dirs, &id) {
            KeyOutcome::Authenticated | KeyOutcome::Blocked => {}
            KeyOutcome::Missing => self.request_pairing(dirs, &id, PairingKind::First),
            KeyOutcome::Expired => self.request_pairing(dirs, &id, PairingKind::Renew),
        }
    }

    fn request_pairing(&self, dirs: &PairingDirs, id: &str, kind: PairingKind) {
        // 紧急停用期间不打扰：调用时会说明已暂停；恢复后下一次调用再请求。
        if self.control.is_locked().unwrap_or(true) {
            return;
        }
        let Ok(mut client) = self.client.lock() else {
            return;
        };
        if let Some(previous) = client.request.take() {
            remove_request(dirs, &previous);
        }
        let request = PairingRequest {
            request_id: uuid::Uuid::new_v4().hyphenated().to_string(),
            client_id: id.to_owned(),
            client_name: client.client_name.clone(),
            display_name: client.display_name.clone(),
            client_version: client.client_version.clone(),
            kind,
            requested_at_ms: now_ms(),
            pid: std::process::id(),
            launcher: launcher_path(),
        };
        client.rejected = false;
        match write_request(dirs, &request) {
            Ok(()) => {
                client.request = Some(request);
                client.request_failed = false;
            }
            Err(_) => client.request_failed = true,
        }
    }

    fn try_key(&self, dirs: &PairingDirs, id: &str) -> KeyOutcome {
        let Some(mut key) = read_key(dirs, id) else {
            return KeyOutcome::Missing;
        };
        let mut token = std::mem::take(&mut key.token);
        match self.control.authenticate_token(&mut token) {
            Ok(credential) => {
                self.set_credential(credential);
                KeyOutcome::Authenticated
            }
            // 紧急停用或控制库暂时打不开：钥匙本身没问题，留着，不发新请求。
            Err(error) if transient(error.code) => KeyOutcome::Blocked,
            Err(error) => {
                remove_key_if(dirs, id, &key.credential_id);
                if error.code == "credential_expired" {
                    KeyOutcome::Expired
                } else {
                    KeyOutcome::Missing
                }
            }
        }
    }

    /// 每次调用工具前：返回这次调用要用的身份；没有就说明为什么（还没允许 / 被拒绝 / 已停用）。
    pub fn ensure(&self) -> Result<AuthenticatedCredential, String> {
        if let Some(credential) = self.credential() {
            let Some(dirs) = self.dirs.as_ref() else {
                return Ok(credential);
            };
            // 连接用着用着到期或被断开：这次调用照常用旧身份，让权限检查返回准确的
            // credential_expired / credential_revoked（并记审计）；同时在后台发起请求，
            // 工作台点允许后，下一次调用换上新钥匙，不用重启。
            // 紧急停用、控制库暂时打不开等其他情况交给每次调用自己的检查报告。
            let kind = match self.control.credential_scopes(&credential) {
                Err(error) if error.code == "credential_expired" => PairingKind::Renew,
                Err(error)
                    if error.code == "credential_revoked"
                        || error.code == "authentication_failed" =>
                {
                    PairingKind::First
                }
                _ => return Ok(credential),
            };
            let id = self
                .client
                .lock()
                .ok()
                .and_then(|client| client.client_id.clone());
            if let Some(id) = id {
                match self.try_key(dirs, &id) {
                    KeyOutcome::Authenticated
                        if self
                            .credential()
                            .is_some_and(|next| next.credential_id != credential.credential_id) =>
                    {
                        return self.ready(dirs)
                    }
                    KeyOutcome::Authenticated | KeyOutcome::Blocked => {}
                    KeyOutcome::Missing | KeyOutcome::Expired => {
                        if !self.waiting_or_rejected(dirs) {
                            self.request_pairing(dirs, &id, kind);
                        }
                    }
                }
            }
            return Ok(credential);
        }
        let Some(dirs) = self.dirs.as_ref() else {
            return Err("authentication_failed".to_owned());
        };
        match self.retry_deferred_token() {
            Some(Ok(())) => return self.ready(dirs),
            Some(Err(code)) => return Err(transient_message(code)),
            None => {}
        }
        let (id, name, request, request_failed, rejected) = match self.client.lock() {
            Ok(client) => (
                client.client_id.clone(),
                client.display_name.clone(),
                client.request.clone(),
                client.request_failed,
                client.rejected,
            ),
            Err(_) => return Err("authentication_failed".to_owned()),
        };
        let Some(id) = id else {
            return Err("工作台还没允许这个连接：请让 AI 助手重新连接一次工作台。".to_owned());
        };
        if rejected {
            return Err(rejected_message(&name));
        }
        let kind = match self.try_key(dirs, &id) {
            KeyOutcome::Authenticated => return self.ready(dirs),
            KeyOutcome::Blocked => return Err(LOCKED_MESSAGE.to_owned()),
            KeyOutcome::Missing => PairingKind::First,
            KeyOutcome::Expired => PairingKind::Renew,
        };
        if self.control.is_locked().unwrap_or(false) {
            return Err(LOCKED_MESSAGE.to_owned());
        }
        match request {
            Some(request) if !request_exists(dirs, &request) => {
                if read_private(&dirs.requests, &dirs.rejected_path(&request.request_id)).is_some()
                {
                    let _ = fs::remove_file(dirs.rejected_path(&request.request_id));
                    if let Ok(mut client) = self.client.lock() {
                        client.rejected = true;
                        client.request = None;
                    }
                    return Err(rejected_message(&name));
                }
                // 请求文件不见了又没有拒绝记号（被清理了）：补发一次。
                self.request_pairing(dirs, &id, kind);
            }
            Some(_) => {}
            // 停用期间或写失败时没发出去的请求，现在补发。
            None => self.request_pairing(dirs, &id, kind),
        }
        let failed = request_failed && self.client.lock().is_ok_and(|client| client.request_failed);
        if failed {
            return Err(
                "工作台写不了连接请求（数据目录不可写），所以不会弹出允许提示。请检查工作台的数据目录。"
                    .to_owned(),
            );
        }
        Err(pending_message(&name))
    }

    /// 本进程已经有一条还在等的请求，或者刚被拒绝了：不再重复请求。
    fn waiting_or_rejected(&self, dirs: &PairingDirs) -> bool {
        let Ok(mut client) = self.client.lock() else {
            return true;
        };
        if client.rejected {
            return true;
        }
        let Some(request) = client.request.clone() else {
            return false;
        };
        if request_exists(dirs, &request) {
            return true;
        }
        if read_private(&dirs.requests, &dirs.rejected_path(&request.request_id)).is_some() {
            let _ = fs::remove_file(dirs.rejected_path(&request.request_id));
            client.rejected = true;
            client.request = None;
            return true;
        }
        false
    }

    /// 认证成功：收走本进程的请求，返回身份。
    fn ready(&self, dirs: &PairingDirs) -> Result<AuthenticatedCredential, String> {
        if let Ok(mut client) = self.client.lock() {
            if let Some(request) = client.request.take() {
                remove_request(dirs, &request);
            }
        }
        self.credential()
            .ok_or_else(|| "authentication_failed".to_owned())
    }

    /// 连接结束：删掉本进程发出、还没处理的请求。文件名唯一，不会删到别的进程的。
    pub fn on_exit(&self) {
        let (Some(dirs), Ok(mut client)) = (self.dirs.as_ref(), self.client.lock()) else {
            return;
        };
        if let Some(request) = client.request.take() {
            remove_request(dirs, &request);
            let _ = fs::remove_file(dirs.rejected_path(&request.request_id));
        }
    }
}

fn transient(code: &str) -> bool {
    code == "workbench_locked" || code == "control_unavailable"
}

const LOCKED_MESSAGE: &str =
    "工作台已暂停所有 AI 助手的连接（设置 › AI 助手 › 技术详情 › 紧急停用）。";

fn transient_message(code: &str) -> String {
    if code == "workbench_locked" {
        LOCKED_MESSAGE.to_owned()
    } else {
        "工作台的连接记录暂时打不开，请稍后再试。".to_owned()
    }
}

fn pending_message(name: &str) -> String {
    format!("工作台还没允许 {name} 连接：请打开工作台，在弹出的提示里点「允许」，然后再试一次。")
}

fn rejected_message(name: &str) -> String {
    format!("工作台拒绝了 {name} 的连接。如果是误点，重新启动这个 MCP 服务器会再请求一次。")
}

enum KeyOutcome {
    Authenticated,
    Missing,
    Expired,
    Blocked,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, ControlStore, PairingDirs) {
        let root = tempfile::tempdir().unwrap();
        let control = ControlStore::open_test_root(root.path()).unwrap();
        let dirs = PairingDirs::at_root(root.path());
        (root, control, dirs)
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn session(control: &ControlStore, root: &Path, name: &str) -> AgentSession {
        let session = AgentSession::with_pairing(control.clone(), String::new(), root);
        session.on_initialize(name, "1");
        session
    }

    fn only_request(dirs: &PairingDirs) -> PairingRequest {
        let requests = list_requests(dirs);
        assert_eq!(requests.len(), 1, "{requests:?}");
        requests.into_iter().next().unwrap()
    }

    #[test]
    fn client_ids_are_safe_idempotent_file_names() {
        assert_eq!(client_id("claude-code"), "claude-code");
        assert_eq!(client_id(" Claude Desktop "), "claude-desktop");
        assert_eq!(client_id("../../etc/passwd"), "etc-passwd");
        assert_eq!(client_id("助手"), "client");
        // 第 64 位正好是内部连字符：截断后不能留下结尾的 `-`，否则批准时再算一次就对不上。
        let long = format!("{}-{}", "a".repeat(63), "b".repeat(10));
        let id = client_id(&long);
        assert!(!id.ends_with('-'));
        assert_eq!(client_id(&id), id);
        assert!(valid_client_id(&id));
        assert_eq!(display_name("codex-mcp-client"), "Codex");
        assert_eq!(display_name("claude-ai"), "Claude 桌面版");
        assert_eq!(display_name("my-agent"), "my-agent");
    }

    #[test]
    fn unknown_client_is_held_until_its_request_is_approved() {
        let (root, control, dirs) = setup();
        let first = session(&control, root.path(), "claude-code");
        let request = only_request(&dirs);
        assert_eq!(request.display_name, "Claude Code");
        assert_eq!(request.kind, PairingKind::First);
        assert_eq!(request.pid, std::process::id());
        assert_eq!(mode(&dirs.requests), 0o700);
        let held = first.ensure().unwrap_err();
        assert!(held.contains("还没允许 Claude Code"), "{held}");

        // 同一个助手再开一个会话：界面上只显示最新一条。
        let second = session(&control, root.path(), "claude-code");
        let latest = only_request(&dirs);
        assert_ne!(latest.request_id, request.request_id);

        approve(
            &control,
            &dirs,
            &latest.request_id,
            PairingAccess::ReadWrite,
        )
        .unwrap();
        assert!(list_requests(&dirs).is_empty());
        assert_eq!(mode(&dirs.key_path("claude-code")), 0o600);
        assert_eq!(mode(&dirs.keys), 0o700);
        // 两个会话都不用重启，下次调用就放行。
        let credential = first.ensure().unwrap();
        second.ensure().unwrap();
        let scopes = control.credential_scopes(&credential).unwrap();
        assert_eq!(scopes, vec!["business".to_owned(), "read".to_owned()]);
        let snapshot = control.snapshot().unwrap();
        assert_eq!(snapshot.credentials.len(), 1);
        assert_eq!(snapshot.credentials[0].label, "Claude Code");

        // 下一个进程直接读钥匙，不再请求。
        let next = session(&control, root.path(), "claude-code");
        next.ensure().unwrap();
        assert!(list_requests(&dirs).is_empty());
    }

    #[test]
    fn a_decision_on_a_stale_request_is_refused() {
        let (root, control, dirs) = setup();
        let _first = session(&control, root.path(), "claude-code");
        let shown = only_request(&dirs);
        // 界面还显示着旧的那条时，它被收走了（例如会话退出）。
        let ghost = PairingRequest {
            pid: u32::MAX - 1,
            ..shown.clone()
        };
        write_request(&dirs, &ghost).unwrap();
        assert_eq!(
            approve(&control, &dirs, &ghost.request_id, PairingAccess::ReadWrite),
            Err("pairing_request_gone")
        );
        assert!(control.snapshot().unwrap().credentials.is_empty());
        assert_eq!(
            approve(
                &control,
                &dirs,
                &uuid::Uuid::new_v4().to_string(),
                PairingAccess::Read
            ),
            Err("pairing_request_gone")
        );
        assert_eq!(
            approve(&control, &dirs, "../x", PairingAccess::Read),
            Err("invalid_request")
        );
        assert_eq!(reject(&dirs, "a/b"), Err("invalid_request"));
    }

    #[test]
    fn read_only_approval_grants_only_read() {
        let (root, control, dirs) = setup();
        let session = session(&control, root.path(), "codex-mcp-client");
        let request = only_request(&dirs);
        approve(&control, &dirs, &request.request_id, PairingAccess::Read).unwrap();
        let credential = session.ensure().unwrap();
        assert_eq!(
            control.credential_scopes(&credential).unwrap(),
            vec!["read".to_owned()]
        );
    }

    #[test]
    fn rejection_covers_every_waiting_session_of_that_client() {
        let (root, control, dirs) = setup();
        let first = session(&control, root.path(), "cursor-vscode");
        let second = session(&control, root.path(), "cursor-vscode");
        let shown = only_request(&dirs);
        reject(&dirs, &shown.request_id).unwrap();
        assert!(list_requests(&dirs).is_empty());
        for session in [&first, &second] {
            let message = session.ensure().unwrap_err();
            assert!(message.contains("拒绝了 Cursor"), "{message}");
            // 不再补发。
            assert!(session.ensure().unwrap_err().contains("拒绝了"));
        }
        assert!(list_requests(&dirs).is_empty());
    }

    #[test]
    fn a_vanished_request_without_rejection_is_sent_again() {
        let (root, control, dirs) = setup();
        let first = session(&control, root.path(), "claude-code");
        let request = only_request(&dirs);
        remove_request(&dirs, &request);
        assert!(first.ensure().unwrap_err().contains("还没允许"));
        assert_ne!(only_request(&dirs).request_id, request.request_id);
    }

    #[test]
    fn revoked_key_is_dropped_and_a_new_request_is_made() {
        let (root, control, dirs) = setup();
        let first = session(&control, root.path(), "claude-code");
        approve(
            &control,
            &dirs,
            &only_request(&dirs).request_id,
            PairingAccess::ReadWrite,
        )
        .unwrap();
        let id = first.ensure().unwrap().credential_id;
        control.revoke(&id).unwrap();
        remove_keys_for_credential(&dirs, &id);
        assert!(!dirs.key_path("claude-code").exists());

        let _next = session(&control, root.path(), "claude-code");
        assert_eq!(only_request(&dirs).kind, PairingKind::First);
    }

    #[test]
    fn stale_key_cleanup_never_deletes_a_newer_key() {
        let (root, control, dirs) = setup();
        let _first = session(&control, root.path(), "claude-code");
        approve(
            &control,
            &dirs,
            &only_request(&dirs).request_id,
            PairingAccess::ReadWrite,
        )
        .unwrap();
        let current = read_key(&dirs, "claude-code")
            .unwrap()
            .credential_id
            .clone();
        remove_key_if(&dirs, "claude-code", "some-older-credential");
        assert_eq!(
            read_key(&dirs, "claude-code").unwrap().credential_id,
            current
        );
    }

    #[test]
    fn expired_key_asks_to_renew() {
        let (root, control, dirs) = setup();
        let _first = session(&control, root.path(), "claude-code");
        approve(
            &control,
            &dirs,
            &only_request(&dirs).request_id,
            PairingAccess::ReadWrite,
        )
        .unwrap();
        let old = read_key(&dirs, "claude-code")
            .unwrap()
            .credential_id
            .clone();
        rusqlite::Connection::open(control.database_path())
            .unwrap()
            .execute("UPDATE credentials SET expires_at_ms=1 WHERE id=?1", [&old])
            .unwrap();

        let next = session(&control, root.path(), "claude-code");
        let request = only_request(&dirs);
        assert_eq!(request.kind, PairingKind::Renew);
        approve(
            &control,
            &dirs,
            &request.request_id,
            PairingAccess::ReadWrite,
        )
        .unwrap();
        assert_ne!(next.ensure().unwrap().credential_id, old);
    }

    #[test]
    fn credential_expiring_mid_session_turns_into_a_renew_request() {
        let (root, control, dirs) = setup();
        let session = session(&control, root.path(), "claude-code");
        approve(
            &control,
            &dirs,
            &only_request(&dirs).request_id,
            PairingAccess::ReadWrite,
        )
        .unwrap();
        let old = session.ensure().unwrap().credential_id;
        rusqlite::Connection::open(control.database_path())
            .unwrap()
            .execute("UPDATE credentials SET expires_at_ms=1 WHERE id=?1", [&old])
            .unwrap();
        // 这次调用仍用旧身份，让权限检查如实返回 credential_expired；同时发起续期请求，只发一条。
        let held = session.ensure().unwrap();
        assert_eq!(held.credential_id, old);
        assert_eq!(
            control.credential_scopes(&held).unwrap_err().code,
            "credential_expired"
        );
        assert_eq!(session.ensure().unwrap().credential_id, old);
        let request = only_request(&dirs);
        assert_eq!(request.kind, PairingKind::Renew);
        approve(
            &control,
            &dirs,
            &request.request_id,
            PairingAccess::ReadWrite,
        )
        .unwrap();
        assert_ne!(session.ensure().unwrap().credential_id, old);
        assert!(list_requests(&dirs).is_empty());
    }

    #[test]
    fn locked_workbench_keeps_the_key_and_sends_no_request() {
        let (root, control, dirs) = setup();
        let _first = session(&control, root.path(), "claude-code");
        approve(
            &control,
            &dirs,
            &only_request(&dirs).request_id,
            PairingAccess::ReadWrite,
        )
        .unwrap();
        control.set_locked(true).unwrap();

        let next = session(&control, root.path(), "claude-code");
        assert!(list_requests(&dirs).is_empty());
        assert!(dirs.key_path("claude-code").exists());
        assert!(next.ensure().unwrap_err().contains("暂停"));
        control.set_locked(false).unwrap();
        next.ensure().unwrap();
    }

    #[test]
    fn locked_workbench_sends_no_new_request_until_unlocked() {
        let (root, control, dirs) = setup();
        control.set_locked(true).unwrap();
        let session = session(&control, root.path(), "claude-code");
        assert!(list_requests(&dirs).is_empty());
        assert!(session.ensure().unwrap_err().contains("暂停"));
        assert!(list_requests(&dirs).is_empty());
        control.set_locked(false).unwrap();
        assert!(session.ensure().unwrap_err().contains("还没允许"));
        assert_eq!(list_requests(&dirs).len(), 1);
    }

    #[test]
    fn env_credential_blocked_by_lock_is_kept_and_used_after_unlock() {
        let (root, control, dirs) = setup();
        let issued = control
            .issue_credential("Codex", &[Scope::Read, Scope::Business], 1)
            .unwrap();
        control.set_locked(true).unwrap();
        let session = AgentSession::with_pairing(control.clone(), issued.token, root.path());
        session.on_initialize("codex-mcp-client", "1");
        assert!(list_requests(&dirs).is_empty());
        assert!(session.ensure().unwrap_err().contains("暂停"));
        control.set_locked(false).unwrap();
        assert_eq!(
            session.ensure().unwrap().credential_id,
            issued.credential_id
        );
        assert!(list_requests(&dirs).is_empty());
    }

    #[test]
    fn env_credential_skips_pairing_and_invalid_env_falls_back() {
        let (root, control, dirs) = setup();
        let issued = control
            .issue_credential("Codex", &[Scope::Read], 1)
            .unwrap();
        let session = AgentSession::with_pairing(control.clone(), issued.token, root.path());
        session.on_initialize("codex-mcp-client", "1");
        session.ensure().unwrap();
        assert!(list_requests(&dirs).is_empty());

        let bogus =
            AgentSession::with_pairing(control.clone(), "swb_mcp_v1.x.y".into(), root.path());
        bogus.on_initialize("codex-mcp-client", "1");
        assert!(bogus.ensure().is_err());
        assert_eq!(list_requests(&dirs).len(), 1);
    }

    #[test]
    fn exit_removes_only_own_request_and_dead_requests_are_pruned() {
        let (root, control, dirs) = setup();
        let mine = session(&control, root.path(), "claude-code");
        let other = PairingRequest {
            request_id: uuid::Uuid::new_v4().to_string(),
            client_id: "other".into(),
            client_name: "other".into(),
            display_name: "other".into(),
            client_version: "1".into(),
            kind: PairingKind::First,
            requested_at_ms: 1,
            pid: std::process::id(),
            launcher: None,
        };
        write_request(&dirs, &other).unwrap();
        mine.on_exit();
        assert_eq!(only_request(&dirs).client_id, "other");

        let dead = PairingRequest {
            request_id: uuid::Uuid::new_v4().to_string(),
            pid: u32::MAX - 1,
            ..other.clone()
        };
        write_request(&dirs, &dead).unwrap();
        assert_eq!(only_request(&dirs).request_id, other.request_id);
        assert!(!dirs
            .request_path(&dead.client_id, &dead.request_id)
            .exists());
    }

    #[test]
    fn symlinked_pairing_directories_are_refused() {
        let (root, control, dirs) = setup();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), &dirs.requests).unwrap();
        let session = session(&control, root.path(), "claude-code");
        assert!(fs::read_dir(elsewhere.path()).unwrap().next().is_none());
        assert!(list_requests(&dirs).is_empty());
        assert!(session.ensure().unwrap_err().contains("写不了连接请求"));
    }
}
