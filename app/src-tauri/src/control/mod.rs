use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::Manager;
use uuid::{Uuid, Version};
use zeroize::Zeroize;

pub const CONTROL_APPLICATION_ID: i64 = 0x5355_434d;
pub const CONTROL_SCHEMA_VERSION: i64 = 1;
const TOKEN_DOMAIN: &[u8] = b"jisi-mcp-token-v1\0";
const CURSOR_DOMAIN: &[u8] = b"jisi-event-cursor-v1\0";
const CONTROL_RELATIVE_PATH: &str = "control/control.sqlite3";
const RATE_WINDOW_MS: i64 = 60_000;
const BURST_WINDOW_MS: i64 = 1_000;
const MAX_RATE: i64 = 60;
const MAX_BURST: i64 = 20;
const MAX_IN_FLIGHT: i64 = 4;
const LEASE_TTL_MS: i64 = 45_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlError {
    pub code: &'static str,
    pub detail: &'static str,
    pub retry_after_ms: Option<i64>,
}

impl ControlError {
    fn new(code: &'static str, detail: &'static str) -> Self {
        Self {
            code,
            detail,
            retry_after_ms: None,
        }
    }
    fn rate_limited(retry_after_ms: i64) -> Self {
        Self {
            code: "rate_limited",
            detail: "call rate or concurrency limit reached",
            retry_after_ms: Some(retry_after_ms.max(1)),
        }
    }
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.code)
    }
}
impl std::error::Error for ControlError {}

fn storage_error(_: impl std::fmt::Debug) -> ControlError {
    ControlError::new("control_unavailable", "control store is unavailable")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    Read,
    Business,
    Destructive,
    Admin,
}

impl Scope {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Business => "business",
            Self::Destructive => "destructive",
            Self::Admin => "admin",
        }
    }
    fn parse(value: &str) -> Result<Self, ControlError> {
        match value {
            "read" => Ok(Self::Read),
            "business" => Ok(Self::Business),
            "destructive" => Ok(Self::Destructive),
            "admin" => Ok(Self::Admin),
            _ => Err(ControlError::new("invalid_scope", "scope is not supported")),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IssuedCredential {
    pub credential_id: String,
    pub token: String,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CredentialSummary {
    pub credential_id: String,
    pub label: String,
    pub actor_id: String,
    pub scopes: Vec<Scope>,
    pub issued_at_ms: i64,
    pub expires_at_ms: i64,
    pub last_used_at_ms: Option<i64>,
    pub revoked_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditSummary {
    pub audit_id: String,
    pub created_at_ms: i64,
    pub credential_id: Option<String>,
    pub actor_id: Option<String>,
    pub scope_snapshot: Vec<String>,
    pub capability_id: String,
    pub target_id: Option<String>,
    pub operation_id: Option<String>,
    pub before_version: Option<i64>,
    pub after_version: Option<i64>,
    pub impact_summary: serde_json::Value,
    pub outcome: String,
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationSummary {
    pub operation_id: String,
    pub capability_id: String,
    pub status: String,
    pub store_generation: String,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub before_version: Option<i64>,
    pub after_version: Option<i64>,
    pub error_code: Option<String>,
    pub replay_disposition: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlEventSummary {
    pub event_id: String,
    pub sequence: i64,
    pub store_generation: String,
    pub event_type: String,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub operation_id: Option<String>,
    pub before_version: Option<i64>,
    pub after_version: Option<i64>,
    pub status: String,
    pub impact_summary: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EventCursorV1 {
    pub credential_id: String,
    pub policy_version: i64,
    pub store_generation: String,
    pub scope_snapshot: Vec<String>,
    pub sequence: i64,
    #[serde(default = "legacy_event_schema_version")]
    pub event_schema_version: i64,
}

fn legacy_event_schema_version() -> i64 {
    1
}

pub struct NewOperation<'a> {
    pub operation_id: &'a str,
    pub capability_id: &'a str,
    pub target_type: &'a str,
    pub target_id: &'a str,
    pub store_generation: &'a str,
    pub precondition: &'a str,
    pub payload_canonical: &'a str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlSnapshot {
    pub locked: bool,
    pub policy_version: i64,
    pub server_now_ms: i64,
    pub credentials: Vec<CredentialSummary>,
    pub recent_audit: Vec<AuditSummary>,
    pub unknown_operations: Vec<OperationSummary>,
    pub client_check: Option<ClientCheckSummary>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientCheckSummary {
    pub credential_id: String,
    pub checked_at_ms: i64,
    pub status: String,
    pub error_code: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AuthenticatedCredential {
    pub credential_id: String,
    pub actor_id: String,
}

#[derive(Clone)]
pub struct ControlStore {
    inner: Arc<Mutex<Connection>>,
    path: Arc<PathBuf>,
}

impl ControlStore {
    pub fn open_production<R: tauri::Runtime>(
        manager: &impl Manager<R>,
    ) -> Result<Self, ControlError> {
        let root = manager.path().app_data_dir().map_err(storage_error)?;
        Self::open_root(&root)
    }

    /// 按应用数据目录打开控制库（AI 助手的后台进程用，它不创建 Tauri 应用）。
    pub fn open_root(root: &Path) -> Result<Self, ControlError> {
        Self::open_at(&root.join(CONTROL_RELATIVE_PATH))
    }

    #[cfg(any(test, feature = "mcp-test-support"))]
    pub fn open_test_root(root: &Path) -> Result<Self, ControlError> {
        Self::open_root(root)
    }

    fn open_at(path: &Path) -> Result<Self, ControlError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(storage_error)?;
        }
        let mut conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(storage_error)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(storage_error)?;
        conn.execute_batch("PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA trusted_schema=OFF;").map_err(storage_error)?;
        migrate(&mut conn)?;
        Ok(Self {
            inner: Arc::new(Mutex::new(conn)),
            path: Arc::new(path.to_path_buf()),
        })
    }

    fn conn(&self) -> Result<MutexGuard<'_, Connection>, ControlError> {
        self.inner.lock().map_err(storage_error)
    }
    pub fn database_path(&self) -> &Path {
        self.path.as_ref()
    }

    pub fn issue_credential(
        &self,
        label: &str,
        scopes: &[Scope],
        expires_in_hours: i64,
    ) -> Result<IssuedCredential, ControlError> {
        let label = label.trim();
        if label.is_empty() || label.chars().count() > 80 {
            return Err(ControlError::new(
                "invalid_label",
                "label must contain 1 to 80 characters",
            ));
        }
        if !(1..=24 * 365).contains(&expires_in_hours) {
            return Err(ControlError::new(
                "invalid_expiry",
                "expiry must be between 1 hour and 1 year",
            ));
        }
        let normalized: BTreeSet<&str> = scopes.iter().map(Scope::as_str).collect();
        if normalized.is_empty() {
            return Err(ControlError::new(
                "invalid_scope",
                "at least one explicit scope is required",
            ));
        }
        let credential_id = Uuid::new_v4().to_string();
        let actor_id = format!("agent:{credential_id}");
        let mut secret = [0_u8; 32];
        getrandom::fill(&mut secret).map_err(storage_error)?;
        let digest = token_digest(&credential_id, &secret);
        let token = format!(
            "swb_mcp_v1.{credential_id}.{}",
            URL_SAFE_NO_PAD.encode(secret)
        );
        secret.zeroize();
        let now = now_ms();
        let expires = now.saturating_add(expires_in_hours.saturating_mul(3_600_000));
        let mut conn = self.conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        tx.execute("INSERT INTO credentials(id,label,actor_id,token_digest,issued_at_ms,expires_at_ms) VALUES(?1,?2,?3,?4,?5,?6)", params![credential_id,label,actor_id,digest.as_slice(),now,expires]).map_err(storage_error)?;
        for scope in normalized {
            tx.execute(
                "INSERT INTO credential_scopes(credential_id,scope) VALUES(?1,?2)",
                params![credential_id, scope],
            )
            .map_err(storage_error)?;
        }
        append_audit(
            &tx,
            None,
            "[]",
            "workbench.v1.control.credential.create",
            "committed",
            None,
        )?;
        bump_policy(&tx, now)?;
        tx.commit().map_err(storage_error)?;
        Ok(IssuedCredential {
            credential_id,
            token,
            expires_at_ms: expires,
        })
    }

    pub fn authenticate_token(
        &self,
        raw: &mut String,
    ) -> Result<AuthenticatedCredential, ControlError> {
        let result = self.authenticate_token_inner(raw);
        raw.zeroize();
        if result.is_err() {
            if let Ok(conn) = self.conn() {
                let _ = append_audit(
                    &conn,
                    None,
                    "[]",
                    "workbench.v1.control.connect",
                    "denied",
                    Some("authentication_failed"),
                );
            }
        }
        result
    }

    fn authenticate_token_inner(&self, raw: &str) -> Result<AuthenticatedCredential, ControlError> {
        let mut parts = raw.split('.');
        if parts.next() != Some("swb_mcp_v1") {
            return Err(ControlError::new(
                "authentication_failed",
                "credential is invalid",
            ));
        }
        let id = parts
            .next()
            .ok_or_else(|| ControlError::new("authentication_failed", "credential is invalid"))?;
        let mut secret = URL_SAFE_NO_PAD
            .decode(parts.next().unwrap_or_default())
            .map_err(|_| ControlError::new("authentication_failed", "credential is invalid"))?;
        if parts.next().is_some() || secret.len() != 32 {
            secret.zeroize();
            return Err(ControlError::new(
                "authentication_failed",
                "credential is invalid",
            ));
        }
        let computed = token_digest(id, &secret);
        secret.zeroize();
        let conn = self.conn()?;
        let row: Option<(Vec<u8>, String)> = conn
            .query_row(
                "SELECT token_digest,actor_id FROM credentials WHERE id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(storage_error)?;
        let valid = row
            .as_ref()
            .map(|(stored, _)| constant_time_eq(stored, &computed))
            .unwrap_or(false);
        if !valid {
            return Err(ControlError::new(
                "authentication_failed",
                "credential is invalid",
            ));
        }
        drop(conn);
        let auth = AuthenticatedCredential {
            credential_id: id.to_owned(),
            actor_id: row.unwrap().1,
        };
        self.check_active(&auth, &[])?;
        self.audit(&auth, "workbench.v1.control.connect", "committed", None)?;
        Ok(auth)
    }

    pub fn begin_call(
        &self,
        auth: &AuthenticatedCredential,
        capability: &str,
        required: &[Scope],
    ) -> Result<CallLease, ControlError> {
        let scopes = match self.check_active(auth, required) {
            Ok(value) => value,
            Err(error) => {
                if let Ok(conn) = self.conn() {
                    let _ = append_audit(
                        &conn,
                        Some(&auth.credential_id),
                        "[]",
                        capability,
                        "denied",
                        Some(error.code),
                    );
                }
                return Err(error);
            }
        };
        let now = now_ms();
        let lease_id = Uuid::new_v4().to_string();
        let mut conn = self.conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        tx.execute("DELETE FROM inflight_leases WHERE expires_at_ms<=?1", [now])
            .map_err(storage_error)?;
        let minute: i64 = tx
            .query_row(
                "SELECT count(*) FROM audit_entries WHERE credential_id=?1 AND outcome='admitted' AND created_at_ms>?2",
                params![auth.credential_id, now - RATE_WINDOW_MS],
                |r| r.get(0),
            )
            .map_err(storage_error)?;
        let burst: i64 = tx
            .query_row(
                "SELECT count(*) FROM audit_entries WHERE credential_id=?1 AND outcome='admitted' AND created_at_ms>?2",
                params![auth.credential_id, now - BURST_WINDOW_MS],
                |r| r.get(0),
            )
            .map_err(storage_error)?;
        let inflight: i64 = tx
            .query_row("SELECT count(*) FROM inflight_leases", [], |r| r.get(0))
            .map_err(storage_error)?;
        if minute >= MAX_RATE || burst >= MAX_BURST || inflight >= MAX_IN_FLIGHT {
            let mut retry_after_ms = 1_i64;
            if minute >= MAX_RATE {
                let oldest: i64 = tx
                    .query_row(
                        "SELECT min(created_at_ms) FROM audit_entries WHERE credential_id=?1 AND outcome='admitted' AND created_at_ms>?2",
                        params![auth.credential_id, now - RATE_WINDOW_MS],
                        |row| row.get(0),
                    )
                    .map_err(storage_error)?;
                retry_after_ms = retry_after_ms.max(oldest + RATE_WINDOW_MS - now);
            }
            if burst >= MAX_BURST {
                let oldest: i64 = tx
                    .query_row(
                        "SELECT min(created_at_ms) FROM audit_entries WHERE credential_id=?1 AND outcome='admitted' AND created_at_ms>?2",
                        params![auth.credential_id, now - BURST_WINDOW_MS],
                        |row| row.get(0),
                    )
                    .map_err(storage_error)?;
                retry_after_ms = retry_after_ms.max(oldest + BURST_WINDOW_MS - now);
            }
            if inflight >= MAX_IN_FLIGHT {
                let earliest_expiry: i64 = tx
                    .query_row(
                        "SELECT min(expires_at_ms) FROM inflight_leases",
                        [],
                        |row| row.get(0),
                    )
                    .map_err(storage_error)?;
                retry_after_ms = retry_after_ms.max(earliest_expiry - now);
            }
            append_audit(
                &tx,
                Some(&auth.credential_id),
                &serde_json::to_string(&scopes).unwrap_or_else(|_| "[]".into()),
                capability,
                "denied",
                Some("rate_limited"),
            )?;
            tx.commit().map_err(storage_error)?;
            return Err(ControlError::rate_limited(retry_after_ms));
        }
        tx.execute("INSERT INTO inflight_leases(id,credential_id,capability_id,acquired_at_ms,expires_at_ms) VALUES(?1,?2,?3,?4,?5)", params![lease_id,auth.credential_id,capability,now,now+LEASE_TTL_MS]).map_err(storage_error)?;
        tx.execute(
            "UPDATE credentials SET last_used_at_ms=?2 WHERE id=?1",
            params![auth.credential_id, now],
        )
        .map_err(storage_error)?;
        append_audit(
            &tx,
            Some(&auth.credential_id),
            &serde_json::to_string(&scopes).unwrap_or_else(|_| "[]".into()),
            capability,
            "admitted",
            None,
        )?;
        tx.commit().map_err(storage_error)?;
        Ok(CallLease {
            store: self.clone(),
            lease_id,
            auth: auth.clone(),
            capability: capability.to_owned(),
            finished: false,
        })
    }

    fn check_active(
        &self,
        auth: &AuthenticatedCredential,
        required: &[Scope],
    ) -> Result<Vec<String>, ControlError> {
        let conn = self.conn()?;
        let locked: i64 = conn
            .query_row("SELECT locked FROM control_metadata WHERE id=1", [], |r| {
                r.get(0)
            })
            .map_err(storage_error)?;
        if locked != 0 {
            return Err(ControlError::new(
                "workbench_locked",
                "agent control is locked",
            ));
        }
        let active: Option<(Option<i64>, i64)> = conn
            .query_row(
                "SELECT revoked_at_ms,expires_at_ms FROM credentials WHERE id=?1",
                [&auth.credential_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(storage_error)?;
        let (revoked, expires) = active
            .ok_or_else(|| ControlError::new("authentication_failed", "credential is invalid"))?;
        if revoked.is_some() {
            return Err(ControlError::new(
                "credential_revoked",
                "credential was revoked",
            ));
        }
        if expires <= now_ms() {
            return Err(ControlError::new(
                "credential_expired",
                "credential expired",
            ));
        }
        let mut statement = conn
            .prepare("SELECT scope FROM credential_scopes WHERE credential_id=?1 ORDER BY scope")
            .map_err(storage_error)?;
        let scopes: Vec<String> = statement
            .query_map([&auth.credential_id], |r| r.get(0))
            .map_err(storage_error)?
            .collect::<Result<_, _>>()
            .map_err(storage_error)?;
        for required_scope in required {
            if !scopes.iter().any(|v| v == required_scope.as_str()) {
                return Err(ControlError::new(
                    "scope_denied",
                    "required scope is absent",
                ));
            }
        }
        Ok(scopes)
    }

    pub fn revoke(&self, credential_id: &str) -> Result<(), ControlError> {
        let now = now_ms();
        let mut conn = self.conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        if tx
            .execute(
                "UPDATE credentials SET revoked_at_ms=?2 WHERE id=?1 AND revoked_at_ms IS NULL",
                params![credential_id, now],
            )
            .map_err(storage_error)?
            != 1
        {
            return Err(ControlError::new(
                "credential_not_found",
                "active credential was not found",
            ));
        }
        bump_policy(&tx, now)?;
        append_audit(
            &tx,
            None,
            "[]",
            "workbench.v1.control.credential.revoke",
            "committed",
            None,
        )?;
        tx.commit().map_err(storage_error)
    }

    /// 紧急停用是否开着（配对用：停用期间不发新的连接请求）。
    pub fn is_locked(&self) -> Result<bool, ControlError> {
        let conn = self.conn()?;
        let locked: i64 = conn
            .query_row("SELECT locked FROM control_metadata WHERE id=1", [], |r| {
                r.get(0)
            })
            .map_err(storage_error)?;
        Ok(locked != 0)
    }

    pub fn set_locked(&self, locked: bool) -> Result<(), ControlError> {
        let now = now_ms();
        let mut conn = self.conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        tx.execute("UPDATE control_metadata SET locked=?1,policy_version=policy_version+1,updated_at_ms=?2 WHERE id=1", params![locked as i64,now]).map_err(storage_error)?;
        append_audit(
            &tx,
            None,
            "[]",
            if locked {
                "workbench.v1.control.lock"
            } else {
                "workbench.v1.control.unlock"
            },
            "committed",
            None,
        )?;
        tx.commit().map_err(storage_error)
    }

    pub fn snapshot(&self) -> Result<ControlSnapshot, ControlError> {
        let conn = self.conn()?;
        let server_now_ms = now_ms();
        let (locked, policy_version) = conn
            .query_row(
                "SELECT locked,policy_version FROM control_metadata WHERE id=1",
                [],
                |r| Ok((r.get::<_, i64>(0)? != 0, r.get(1)?)),
            )
            .map_err(storage_error)?;
        let mut query = conn.prepare("SELECT id,label,actor_id,issued_at_ms,expires_at_ms,last_used_at_ms,revoked_at_ms FROM credentials ORDER BY issued_at_ms DESC").map_err(storage_error)?;
        let raw = query
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, Option<i64>>(5)?,
                    r.get::<_, Option<i64>>(6)?,
                ))
            })
            .map_err(storage_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_error)?;
        let mut credentials = Vec::new();
        for (id, label, actor, issued, expires, last, revoked) in raw {
            let mut s = conn
                .prepare(
                    "SELECT scope FROM credential_scopes WHERE credential_id=?1 ORDER BY scope",
                )
                .map_err(storage_error)?;
            let scopes = s
                .query_map([&id], |r| r.get::<_, String>(0))
                .map_err(storage_error)?
                .map(|v| Scope::parse(&v.map_err(storage_error)?))
                .collect::<Result<Vec<_>, _>>()?;
            credentials.push(CredentialSummary {
                credential_id: id,
                label,
                actor_id: actor,
                scopes,
                issued_at_ms: issued,
                expires_at_ms: expires,
                last_used_at_ms: last,
                revoked_at_ms: revoked,
            });
        }
        let mut aq=conn.prepare("SELECT a.id,a.created_at_ms,a.credential_id,c.actor_id,a.scope_snapshot,a.capability_id,a.target_id,a.operation_id,o.before_version,o.after_version,o.target_type,o.status,a.outcome,a.error_code FROM audit_entries a LEFT JOIN credentials c ON c.id=a.credential_id LEFT JOIN external_operations o ON o.operation_id=a.operation_id ORDER BY a.created_at_ms DESC,a.rowid DESC LIMIT 50").map_err(storage_error)?;
        let audit_rows = aq
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<i64>>(8)?,
                    r.get::<_, Option<i64>>(9)?,
                    r.get::<_, Option<String>>(10)?,
                    r.get::<_, Option<String>>(11)?,
                    r.get::<_, String>(12)?,
                    r.get::<_, Option<String>>(13)?,
                ))
            })
            .map_err(storage_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_error)?;
        let recent_audit = audit_rows.into_iter().map(|(audit_id,created_at_ms,credential_id,actor_id,scope_json,capability_id,target_id,operation_id,before_version,after_version,target_type,operation_status,outcome,error_code)|{
            let scope_snapshot=serde_json::from_str(&scope_json).unwrap_or_default();
            let affected_count=if operation_status.as_deref()==Some("committed"){1}else{0};
            AuditSummary{audit_id,created_at_ms,credential_id,actor_id,scope_snapshot,capability_id,target_id,operation_id,before_version,after_version,impact_summary:serde_json::json!({"affectedCount":affected_count,"targetType":target_type,"status":operation_status}),outcome,error_code}
        }).collect();
        let mut oq=conn.prepare("SELECT operation_id,capability_id,status,store_generation,target_type,target_id,before_version,after_version,error_code,replay_disposition FROM external_operations WHERE status='result_unknown' ORDER BY updated_at_ms DESC").map_err(storage_error)?;
        let unknown_operations = oq
            .query_map([], operation_from_row)
            .map_err(storage_error)?
            .collect::<Result<_, _>>()
            .map_err(storage_error)?;
        let client_check = conn
            .query_row(
                "SELECT a.credential_id,a.created_at_ms,a.outcome,a.error_code FROM audit_entries a JOIN credentials c ON c.id=a.credential_id WHERE a.capability_id='workbench.v2.control.compatibility.check' AND c.revoked_at_ms IS NULL AND c.expires_at_ms>?1 ORDER BY a.created_at_ms DESC,a.rowid DESC LIMIT 1",
                [server_now_ms],
                |row| {
                    let outcome: String = row.get(2)?;
                    let error_code: Option<String> = row.get(3)?;
                    let status = if outcome == "committed" {
                        "current"
                    } else if error_code
                        .as_deref()
                        .is_some_and(|value| value.contains("client_catalog_stale"))
                    {
                        "stale"
                    } else if error_code
                        .as_deref()
                        .is_some_and(|value| value.contains("protocol_upgrade_required"))
                    {
                        "incompatible"
                    } else {
                        "undetected"
                    };
                    Ok(ClientCheckSummary {
                        credential_id: row.get(0)?,
                        checked_at_ms: row.get(1)?,
                        status: status.to_owned(),
                        error_code,
                    })
                },
            )
            .optional()
            .map_err(storage_error)?;
        Ok(ControlSnapshot {
            locked,
            policy_version,
            server_now_ms,
            credentials,
            recent_audit,
            unknown_operations,
            client_check,
        })
    }

    pub fn audit(
        &self,
        auth: &AuthenticatedCredential,
        capability: &str,
        outcome: &str,
        error: Option<&str>,
    ) -> Result<(), ControlError> {
        let scopes = self.check_active(auth, &[]).unwrap_or_default();
        let conn = self.conn()?;
        append_audit(
            &conn,
            Some(&auth.credential_id),
            &serde_json::to_string(&scopes).unwrap_or_else(|_| "[]".into()),
            capability,
            outcome,
            error,
        )
    }

    pub fn audit_query(&self, limit: usize) -> Result<Vec<AuditSummary>, ControlError> {
        let snapshot = self.snapshot()?;
        Ok(snapshot
            .recent_audit
            .into_iter()
            .take(limit.min(50))
            .collect())
    }

    pub fn operation_get(
        &self,
        operation_id: &str,
    ) -> Result<Option<OperationSummary>, ControlError> {
        let conn = self.conn()?;
        conn.query_row("SELECT operation_id,capability_id,status,store_generation,target_type,target_id,before_version,after_version,error_code,replay_disposition FROM external_operations WHERE operation_id=?1",[operation_id],operation_from_row).optional().map_err(storage_error)
    }

    pub fn prepare_operation(
        &self,
        auth: &AuthenticatedCredential,
        input: NewOperation<'_>,
    ) -> Result<OperationSummary, ControlError> {
        let parsed = Uuid::parse_str(input.operation_id).map_err(|_| {
            ControlError::new("invalid_operation_id", "operation_id must be UUID v4")
        })?;
        if parsed.get_version() != Some(Version::Random)
            || parsed.hyphenated().to_string() != input.operation_id.to_ascii_lowercase()
        {
            return Err(ControlError::new(
                "invalid_operation_id",
                "operation_id must be canonical UUID v4",
            ));
        }
        let digest = format!("{:x}", Sha256::digest(input.payload_canonical.as_bytes()));
        let now = now_ms();
        let mut conn = self.conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let existing:Option<(String,String,String,String,String,String)>=tx.query_row("SELECT credential_id,capability_id,target_type,target_id,store_generation,payload_digest FROM external_operations WHERE operation_id=?1",[input.operation_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional().map_err(storage_error)?;
        if let Some(binding) = existing {
            if binding
                != (
                    auth.credential_id.clone(),
                    input.capability_id.to_owned(),
                    input.target_type.to_owned(),
                    input.target_id.to_owned(),
                    input.store_generation.to_owned(),
                    digest,
                )
            {
                return Err(ControlError::new(
                    "operation_conflict",
                    "operation binding differs",
                ));
            }
            tx.commit().map_err(storage_error)?;
            drop(conn);
            return self
                .operation_get(input.operation_id)?
                .ok_or_else(|| ControlError::new("control_unavailable", "operation disappeared"));
        }
        tx.execute("INSERT INTO external_operations(operation_id,credential_id,actor_id,capability_id,target_type,target_id,store_generation,precondition_canonical,payload_digest,status,replay_disposition,created_at_ms,updated_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'prepared','query_operation',?10,?10)",params![input.operation_id,auth.credential_id,auth.actor_id,input.capability_id,input.target_type,input.target_id,input.store_generation,input.precondition,digest,now]).map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        drop(conn);
        self.operation_get(input.operation_id)?
            .ok_or_else(|| ControlError::new("control_unavailable", "operation was not recorded"))
    }

    pub fn settle_operation(
        &self,
        operation_id: &str,
        status: &str,
        before: Option<i64>,
        after: Option<i64>,
        error: Option<&str>,
        event_type: Option<&str>,
    ) -> Result<OperationSummary, ControlError> {
        if !matches!(status, "committed" | "explicit_failed" | "result_unknown") {
            return Err(ControlError::new(
                "invalid_operation_status",
                "operation status is invalid",
            ));
        }
        let now = now_ms();
        let mut conn = self.conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage_error)?;
        let binding:Option<(String,String,String,String,String)>=tx.query_row("SELECT store_generation,target_type,target_id,credential_id,capability_id FROM external_operations WHERE operation_id=?1",[operation_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional().map_err(storage_error)?;
        let (generation, target_type, target_id, credential_id, capability_id) = binding
            .ok_or_else(|| ControlError::new("operation_not_found", "operation was not found"))?;
        tx.execute("UPDATE external_operations SET status=?2,before_version=?3,after_version=?4,error_code=?5,replay_disposition=?6,updated_at_ms=?7 WHERE operation_id=?1",params![operation_id,status,before,after,error,if status=="result_unknown"{"query_operation"}else{"terminal"},now]).map_err(storage_error)?;
        if status == "committed" {
            if let Some(kind) = event_type {
                let event_id = format!("{operation_id}:{kind}");
                let sequence: i64 = tx
                    .query_row(
                        "SELECT coalesce(max(sequence),0)+1 FROM control_events",
                        [],
                        |r| r.get(0),
                    )
                    .map_err(storage_error)?;
                let summary=serde_json::json!({"affectedCount":1,"beforeVersion":before,"afterVersion":after,"status":"committed","targetType":target_type}).to_string();
                tx.execute("INSERT OR IGNORE INTO control_events(id,sequence,store_generation,event_type,target_type,target_id,operation_id,summary,created_at_ms) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",params![event_id,sequence,generation,kind,target_type,target_id,operation_id,summary,now]).map_err(storage_error)?;
            }
        }
        let scope_csv: String = tx
            .query_row(
                "SELECT coalesce(group_concat(scope,','),'') FROM credential_scopes WHERE credential_id=?1 ORDER BY scope",
                [&credential_id],
                |row| row.get(0),
            )
            .map_err(storage_error)?;
        let scope_snapshot = serde_json::to_string(
            &scope_csv
                .split(',')
                .filter(|scope| !scope.is_empty())
                .collect::<Vec<_>>(),
        )
        .map_err(storage_error)?;
        tx.execute(
            "INSERT INTO audit_entries(id,created_at_ms,credential_id,scope_snapshot,capability_id,target_id,operation_id,outcome,error_code) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![Uuid::new_v4().to_string(),now,credential_id,scope_snapshot,capability_id,target_id,operation_id,status,error],
        )
        .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        drop(conn);
        self.operation_get(operation_id)?
            .ok_or_else(|| ControlError::new("operation_not_found", "operation was not found"))
    }

    pub fn events_poll(
        &self,
        after: i64,
        limit: usize,
    ) -> Result<Vec<ControlEventSummary>, ControlError> {
        let conn = self.conn()?;
        let mut query=conn.prepare("SELECT id,sequence,store_generation,event_type,target_type,target_id,operation_id,summary FROM control_events WHERE sequence>?1 ORDER BY sequence LIMIT ?2").map_err(storage_error)?;
        let rows = query
            .query_map(params![after, limit.min(100) as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, String>(7)?,
                ))
            })
            .map_err(storage_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(storage_error)?;
        Ok(rows
            .into_iter()
            .map(
                |(
                    event_id,
                    sequence,
                    store_generation,
                    event_type,
                    target_type,
                    target_id,
                    operation_id,
                    summary,
                )| {
                    let parsed: serde_json::Value =
                        serde_json::from_str(&summary).unwrap_or_else(|_| serde_json::json!({}));
                    ControlEventSummary {
                        event_id,
                        sequence,
                        store_generation,
                        event_type,
                        target_type,
                        target_id,
                        operation_id,
                        before_version: parsed.get("beforeVersion").and_then(|v| v.as_i64()),
                        after_version: parsed.get("afterVersion").and_then(|v| v.as_i64()),
                        status: parsed
                            .get("status")
                            .and_then(|v| v.as_str())
                            .unwrap_or("committed")
                            .to_owned(),
                        impact_summary: parsed,
                    }
                },
            )
            .collect())
    }

    pub fn event_cursor(
        &self,
        auth: &AuthenticatedCredential,
        store_generation: &str,
    ) -> Result<EventCursorV1, ControlError> {
        let scopes = self.check_active(auth, &[])?;
        let conn = self.conn()?;
        let policy_version = conn
            .query_row(
                "SELECT policy_version FROM control_metadata WHERE id=1",
                [],
                |row| row.get(0),
            )
            .map_err(storage_error)?;
        let sequence = conn
            .query_row(
                "SELECT coalesce(max(sequence),0) FROM control_events",
                [],
                |row| row.get(0),
            )
            .map_err(storage_error)?;
        Ok(EventCursorV1 {
            credential_id: auth.credential_id.clone(),
            policy_version,
            store_generation: store_generation.to_owned(),
            scope_snapshot: scopes,
            sequence,
            event_schema_version: 2,
        })
    }

    pub fn encode_event_cursor(&self, cursor: &EventCursorV1) -> Result<String, ControlError> {
        let bytes = serde_json::to_vec(cursor).map_err(storage_error)?;
        let conn = self.conn()?;
        let digest: Vec<u8> = conn
            .query_row(
                "SELECT token_digest FROM credentials WHERE id=?1",
                [&cursor.credential_id],
                |row| row.get(0),
            )
            .map_err(storage_error)?;
        let mut hasher = Sha256::new();
        hasher.update(CURSOR_DOMAIN);
        hasher.update(&digest);
        hasher.update(&bytes);
        let signature = hasher.finalize();
        Ok(format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(bytes),
            URL_SAFE_NO_PAD.encode(signature)
        ))
    }

    pub fn decode_event_cursor(&self, value: &str) -> Result<EventCursorV1, ControlError> {
        let (payload, signature) = value
            .split_once('.')
            .ok_or_else(|| ControlError::new("invalid_event_cursor", "event cursor is invalid"))?;
        let bytes = URL_SAFE_NO_PAD
            .decode(payload)
            .map_err(|_| ControlError::new("invalid_event_cursor", "event cursor is invalid"))?;
        let supplied = URL_SAFE_NO_PAD
            .decode(signature)
            .map_err(|_| ControlError::new("invalid_event_cursor", "event cursor is invalid"))?;
        let cursor: EventCursorV1 = serde_json::from_slice(&bytes)
            .map_err(|_| ControlError::new("invalid_event_cursor", "event cursor is invalid"))?;
        let conn = self.conn()?;
        let digest: Vec<u8> = conn
            .query_row(
                "SELECT token_digest FROM credentials WHERE id=?1",
                [&cursor.credential_id],
                |row| row.get(0),
            )
            .map_err(|_| ControlError::new("invalid_event_cursor", "event cursor is invalid"))?;
        let mut hasher = Sha256::new();
        hasher.update(CURSOR_DOMAIN);
        hasher.update(&digest);
        hasher.update(&bytes);
        if !constant_time_eq(hasher.finalize().as_slice(), &supplied) {
            return Err(ControlError::new(
                "invalid_event_cursor",
                "event cursor is invalid",
            ));
        }
        Ok(cursor)
    }

    pub fn validate_event_cursor(
        &self,
        auth: &AuthenticatedCredential,
        cursor: &EventCursorV1,
        current_generation: &str,
    ) -> Result<Option<&'static str>, ControlError> {
        let current = self.event_cursor(auth, current_generation)?;
        if cursor.event_schema_version != current.event_schema_version {
            return Ok(Some("event_schema_changed"));
        }
        if cursor.credential_id != current.credential_id {
            return Ok(Some("credential_changed"));
        }
        if cursor.policy_version != current.policy_version {
            return Ok(Some("policy_changed"));
        }
        if cursor.scope_snapshot != current.scope_snapshot {
            return Ok(Some("scope_changed"));
        }
        if cursor.store_generation != current.store_generation {
            return Ok(Some("store_generation_changed"));
        }
        if cursor.sequence > current.sequence {
            return Ok(Some("sequence_ahead"));
        }
        Ok(None)
    }

    pub fn credential_scopes(
        &self,
        auth: &AuthenticatedCredential,
    ) -> Result<Vec<String>, ControlError> {
        self.check_active(auth, &[])
    }

    fn finish_lease(
        &self,
        lease_id: &str,
        auth: &AuthenticatedCredential,
        capability: &str,
        outcome: &str,
        error: Option<&str>,
    ) {
        if let Ok(conn) = self.conn() {
            let _ = conn.execute("DELETE FROM inflight_leases WHERE id=?1", [lease_id]);
            let _ = append_audit(
                &conn,
                Some(&auth.credential_id),
                "[]",
                capability,
                outcome,
                error,
            );
        }
    }
}

pub struct CallLease {
    store: ControlStore,
    lease_id: String,
    auth: AuthenticatedCredential,
    capability: String,
    finished: bool,
}
impl CallLease {
    pub fn finish(mut self, outcome: &str, error: Option<&str>) {
        self.store
            .finish_lease(&self.lease_id, &self.auth, &self.capability, outcome, error);
        self.finished = true;
    }
}
impl Drop for CallLease {
    fn drop(&mut self) {
        if !self.finished {
            self.store.finish_lease(
                &self.lease_id,
                &self.auth,
                &self.capability,
                "failed",
                Some("dispatch_aborted"),
            );
        }
    }
}

fn migrate(conn: &mut Connection) -> Result<(), ControlError> {
    let application_id: i64 = conn
        .query_row("PRAGMA application_id", [], |r| r.get(0))
        .map_err(storage_error)?;
    if application_id != 0 && application_id != CONTROL_APPLICATION_ID {
        return Err(ControlError::new(
            "control_identity_mismatch",
            "control store identity is invalid",
        ));
    }
    let version: i64 = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(storage_error)?;
    if version > CONTROL_SCHEMA_VERSION {
        return Err(ControlError::new(
            "control_schema_newer",
            "control schema is newer than this app",
        ));
    }
    if version == 0 {
        let now = now_ms();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Exclusive)
            .map_err(storage_error)?;
        tx.execute_batch(&format!("PRAGMA application_id={CONTROL_APPLICATION_ID};
CREATE TABLE control_schema_migrations(version INTEGER PRIMARY KEY,name TEXT NOT NULL UNIQUE,applied_at_ms INTEGER NOT NULL) STRICT;
CREATE TABLE control_metadata(id INTEGER PRIMARY KEY CHECK(id=1),policy_version INTEGER NOT NULL CHECK(policy_version>=1),locked INTEGER NOT NULL CHECK(locked IN(0,1)),created_at_ms INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL) STRICT;
CREATE TABLE credentials(id TEXT PRIMARY KEY,label TEXT NOT NULL,actor_id TEXT NOT NULL UNIQUE,token_digest BLOB NOT NULL CHECK(length(token_digest)=32),issued_at_ms INTEGER NOT NULL,expires_at_ms INTEGER NOT NULL,last_used_at_ms INTEGER,revoked_at_ms INTEGER,security_invalidated_at_ms INTEGER) STRICT;
CREATE TABLE credential_scopes(credential_id TEXT NOT NULL,scope TEXT NOT NULL CHECK(scope IN('read','business','destructive','admin')),PRIMARY KEY(credential_id,scope),FOREIGN KEY(credential_id) REFERENCES credentials(id) ON DELETE RESTRICT) STRICT;
CREATE TABLE external_operations(operation_id TEXT PRIMARY KEY,credential_id TEXT NOT NULL,actor_id TEXT NOT NULL,capability_id TEXT NOT NULL,target_type TEXT,target_id TEXT,store_generation TEXT NOT NULL,precondition_canonical TEXT NOT NULL,payload_digest TEXT NOT NULL,status TEXT NOT NULL CHECK(status IN('prepared','committed','explicit_failed','result_unknown')),before_version INTEGER,after_version INTEGER,error_code TEXT,replay_disposition TEXT NOT NULL,created_at_ms INTEGER NOT NULL,updated_at_ms INTEGER NOT NULL,FOREIGN KEY(credential_id) REFERENCES credentials(id) ON DELETE RESTRICT) STRICT;
CREATE TABLE audit_entries(id TEXT PRIMARY KEY,created_at_ms INTEGER NOT NULL,credential_id TEXT,scope_snapshot TEXT NOT NULL,capability_id TEXT NOT NULL,target_id TEXT,operation_id TEXT,outcome TEXT NOT NULL,error_code TEXT,FOREIGN KEY(credential_id) REFERENCES credentials(id) ON DELETE RESTRICT) STRICT;
CREATE INDEX audit_rate ON audit_entries(credential_id,created_at_ms);
CREATE TABLE control_events(id TEXT PRIMARY KEY,sequence INTEGER NOT NULL UNIQUE,store_generation TEXT NOT NULL,event_type TEXT NOT NULL,target_type TEXT,target_id TEXT,operation_id TEXT,summary TEXT NOT NULL,created_at_ms INTEGER NOT NULL) STRICT;
CREATE TABLE inflight_leases(id TEXT PRIMARY KEY,credential_id TEXT NOT NULL,capability_id TEXT NOT NULL,acquired_at_ms INTEGER NOT NULL,expires_at_ms INTEGER NOT NULL,FOREIGN KEY(credential_id) REFERENCES credentials(id) ON DELETE CASCADE) STRICT;
CREATE TABLE rate_windows(credential_id TEXT NOT NULL,window_key TEXT NOT NULL,count INTEGER NOT NULL,expires_at_ms INTEGER NOT NULL,PRIMARY KEY(credential_id,window_key),FOREIGN KEY(credential_id) REFERENCES credentials(id) ON DELETE CASCADE) STRICT;
PRAGMA user_version={CONTROL_SCHEMA_VERSION};")).map_err(storage_error)?;
        tx.execute(
            "INSERT INTO control_schema_migrations VALUES(1,'0001_d7a_control_foundation',?1)",
            [now],
        )
        .map_err(storage_error)?;
        tx.execute("INSERT INTO control_metadata VALUES(1,1,0,?1,?1)", [now])
            .map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
    }
    let check: String = conn
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(storage_error)?;
    if check != "ok" {
        return Err(ControlError::new(
            "control_integrity_failed",
            "control integrity check failed",
        ));
    }
    Ok(())
}

fn token_digest(id: &str, secret: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(TOKEN_DOMAIN);
    h.update(id.as_bytes());
    h.update(b"\0");
    h.update(secret);
    h.finalize().into()
}
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}
fn bump_policy(conn: &Connection, now: i64) -> Result<(), ControlError> {
    conn.execute(
        "UPDATE control_metadata SET policy_version=policy_version+1,updated_at_ms=?1 WHERE id=1",
        [now],
    )
    .map_err(storage_error)?;
    Ok(())
}
fn append_audit(
    conn: &Connection,
    credential: Option<&str>,
    scopes: &str,
    capability: &str,
    outcome: &str,
    error: Option<&str>,
) -> Result<(), ControlError> {
    conn.execute("INSERT INTO audit_entries(id,created_at_ms,credential_id,scope_snapshot,capability_id,outcome,error_code) VALUES(?1,?2,?3,?4,?5,?6,?7)",params![Uuid::new_v4().to_string(),now_ms(),credential,scopes,capability,outcome,error]).map_err(storage_error)?;
    Ok(())
}

fn operation_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<OperationSummary> {
    Ok(OperationSummary {
        operation_id: row.get(0)?,
        capability_id: row.get(1)?,
        status: row.get(2)?,
        store_generation: row.get(3)?,
        target_type: row.get(4)?,
        target_id: row.get(5)?,
        before_version: row.get(6)?,
        after_version: row.get(7)?,
        error_code: row.get(8)?,
        replay_disposition: row.get(9)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn token_is_one_time_material_and_scopes_do_not_inherit() {
        let root = tempfile::tempdir().unwrap();
        let store = ControlStore::open_test_root(root.path()).unwrap();
        let issued = store
            .issue_credential("admin only", &[Scope::Admin], 1)
            .unwrap();
        let bytes = fs::read(store.database_path()).unwrap();
        assert!(!bytes
            .windows(issued.token.len())
            .any(|w| w == issued.token.as_bytes()));
        let mut token = issued.token.clone();
        let auth = store.authenticate_token(&mut token).unwrap();
        assert!(token.bytes().all(|b| b == 0));
        assert_eq!(
            store
                .begin_call(&auth, "read", &[Scope::Read])
                .err()
                .unwrap()
                .code,
            "scope_denied"
        );
        store.revoke(&issued.credential_id).unwrap();
        assert_eq!(
            store.begin_call(&auth, "status", &[]).err().unwrap().code,
            "credential_revoked"
        );
    }
    #[test]
    fn lock_stops_next_call_and_schema_is_separate() {
        let root = tempfile::tempdir().unwrap();
        let store = ControlStore::open_test_root(root.path()).unwrap();
        let issued = store.issue_credential("reader", &[Scope::Read], 1).unwrap();
        let mut token = issued.token;
        let auth = store.authenticate_token(&mut token).unwrap();
        store.set_locked(true).unwrap();
        assert_eq!(
            store
                .begin_call(&auth, "read", &[Scope::Read])
                .err()
                .unwrap()
                .code,
            "workbench_locked"
        );
        let conn = Connection::open(store.database_path()).unwrap();
        assert_eq!(
            conn.query_row("PRAGMA application_id", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            CONTROL_APPLICATION_ID
        );
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
    #[test]
    fn expired_credential_stops_before_dispatch() {
        let root = tempfile::tempdir().unwrap();
        let store = ControlStore::open_test_root(root.path()).unwrap();
        let issued = store.issue_credential("reader", &[Scope::Read], 1).unwrap();
        let mut token = issued.token;
        let auth = store.authenticate_token(&mut token).unwrap();
        store
            .conn()
            .unwrap()
            .execute(
                "UPDATE credentials SET expires_at_ms=0 WHERE id=?1",
                [&issued.credential_id],
            )
            .unwrap();
        assert_eq!(
            store
                .begin_call(&auth, "read", &[Scope::Read])
                .err()
                .unwrap()
                .code,
            "credential_expired"
        );
    }
    #[test]
    fn invalid_credential_expiry_creates_no_credential() {
        let root = tempfile::tempdir().unwrap();
        let store = ControlStore::open_test_root(root.path()).unwrap();
        for hours in [0, -1, 8_761] {
            assert_eq!(
                store
                    .issue_credential("invalid expiry", &[Scope::Read], hours)
                    .unwrap_err()
                    .code,
                "invalid_expiry"
            );
        }
        assert!(store.snapshot().unwrap().credentials.is_empty());
    }
    #[test]
    fn all_eighteen_write_capabilities_have_stable_unknown_and_terminal_ledger() {
        let root = tempfile::tempdir().unwrap();
        let store = ControlStore::open_test_root(root.path()).unwrap();
        let issued = store
            .issue_credential(
                "writer",
                &[Scope::Business, Scope::Destructive, Scope::Read],
                1,
            )
            .unwrap();
        let mut token = issued.token;
        let auth = store.authenticate_token(&mut token).unwrap();
        let capabilities = [
            "task.create",
            "task.update",
            "task.status.set",
            "task.complete",
            "task.archive",
            "task.detail.draft.create",
            "task.detail.draft.update",
            "task.detail.draft.rebase",
            "task.detail.draft.discard",
            "task.detail.save",
            "knowledge.draft.create",
            "knowledge.draft.update",
            "knowledge.draft.rebase",
            "knowledge.draft.discard",
            "knowledge.create",
            "knowledge.update",
            "knowledge.archive",
            "knowledge.restore",
        ];
        for suffix in capabilities {
            let id = Uuid::new_v4().to_string();
            let capability = format!("workbench.v1.{suffix}");
            let target = Uuid::new_v4().to_string();
            let prepared = store
                .prepare_operation(
                    &auth,
                    NewOperation {
                        operation_id: &id,
                        capability_id: &capability,
                        target_type: "synthetic",
                        target_id: &target,
                        store_generation: "40000000-0000-4000-8000-000000000001",
                        precondition: "object_version=1",
                        payload_canonical: "{}",
                    },
                )
                .unwrap();
            assert_eq!(prepared.status, "prepared");
            let unknown = store
                .settle_operation(&id, "result_unknown", Some(1), None, None, None)
                .unwrap();
            assert_eq!(
                store.operation_get(&id).unwrap().unwrap().status,
                "result_unknown"
            );
            assert_eq!(unknown.replay_disposition, "query_operation");
            let terminal = store
                .settle_operation(
                    &id,
                    "committed",
                    Some(1),
                    Some(2),
                    None,
                    Some("synthetic.v1"),
                )
                .unwrap();
            assert_eq!(terminal.status, "committed");
        }
        assert_eq!(store.events_poll(0, 100).unwrap().len(), 18);
    }
}
