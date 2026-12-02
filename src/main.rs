use aes_gcm::{
    aead::Aead,
    Aes256Gcm, KeyInit, Nonce,
};
use async_trait::async_trait;
use axum::body::Bytes;
use axum::{
    extract::{FromRef, FromRequestParts, Path, Query, State},
    http::{request::Parts, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post, put},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use bcrypt::{hash, verify, DEFAULT_COST};
use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc};
use hmac::{Hmac, Mac};
use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{migrate::Migrator, postgres::PgPoolOptions, PgPool, Row};
use std::{collections::HashMap, env, net::SocketAddr, sync::Arc, time::Duration as StdDuration};
use thiserror::Error;
use tokio::sync::RwLock;
use tower_http::{cors::CorsLayer, trace::TraceLayer};
use uuid::Uuid;

static CONTROL_MIGRATOR: Migrator = sqlx::migrate!("./migrations_control");
static TENANT_MIGRATOR: Migrator = sqlx::migrate!("./migrations");

#[derive(Clone)]
struct AppState {
    control: PgPool,
    shared: PgPool,
    jwt_secret: String,
    enc_key: [u8; 32],
    tenant_pools: Arc<RwLock<HashMap<Uuid, PgPool>>>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct Claims {
    sub: String,
    email: String,
    role: String,
    exp: usize,
    #[serde(default)]
    company_id: Option<Uuid>,
    #[serde(default)]
    tenant: Option<String>,
}

#[derive(Clone, Debug)]
struct User {
    id: Uuid,
    company_id: Uuid,
    email: String,
    role: String,
    full_name: String,
    manager_id: Option<Uuid>,
}

#[derive(Clone, Debug)]
struct TenantCtx {
    user: User,
    db: PgPool,
}

#[derive(Debug, Error)]
enum ApiError {
    #[error("{0}")]
    Public(StatusCode, &'static str, String),
    #[error("{0}")]
    Database(#[from] sqlx::Error),
    #[error("{0}")]
    Internal(String),
}
impl ApiError {
    fn bad(message: impl Into<String>) -> Self {
        Self::Public(StatusCode::BAD_REQUEST, "VALIDATION_ERROR", message.into())
    }
    fn unauthorized() -> Self {
        Self::Public(
            StatusCode::UNAUTHORIZED,
            "UNAUTHORIZED",
            "A valid bearer token is required.".into(),
        )
    }
    fn forbidden() -> Self {
        Self::Public(
            StatusCode::FORBIDDEN,
            "FORBIDDEN",
            "You do not have permission to access this resource.".into(),
        )
    }
    fn not_found(message: impl Into<String>) -> Self {
        Self::Public(StatusCode::NOT_FOUND, "NOT_FOUND", message.into())
    }
    fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::Public(StatusCode::CONFLICT, code, message.into())
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            ApiError::Public(s, c, m) => (s, c, m),
            ApiError::Database(e) => {
                if let sqlx::Error::Database(db) = &e {
                    if db.code().as_deref() == Some("23P01")
                        || db.code().as_deref() == Some("23505")
                    {
                        return (StatusCode::CONFLICT,Json(json!({"success":false,"error":{"code":"CONFLICT","message":"The request conflicts with an existing record or business rule.","details":null}}))).into_response();
                    }
                }
                tracing::error!(error=%e,"database operation failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "DATABASE_ERROR",
                    "The database request could not be completed.".to_string(),
                )
            }
            ApiError::Internal(e) => {
                tracing::error!(error=%e,"internal error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "INTERNAL_ERROR",
                    "The request could not be completed.".to_string(),
                )
            }
        };
        (
            status,
            Json(json!({"success":false,"error":{"code":code,"message":message,"details":null}})),
        )
            .into_response()
    }
}
type ApiResult = Result<Json<Value>, ApiError>;
fn ok(value: impl Serialize) -> Json<Value> {
    Json(json!({"success":true,"data":value}))
}
fn is_company_admin(role: &str) -> bool {
    role == "CompanyAdmin" || role == "Administrator"
}
fn normalize_email(email: &str) -> String {
    email.trim().to_lowercase()
}
fn derive_enc_key(raw: &str) -> Result<[u8; 32], ApiError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(ApiError::Internal("TENANT_DB_ENCRYPTION_KEY is required.".into()));
    }
    if let Ok(bytes) = B64.decode(raw) {
        if bytes.len() == 32 {
            let mut out = [0u8; 32];
            out.copy_from_slice(&bytes);
            return Ok(out);
        }
    }
    if let Ok(bytes) = hex::decode(raw) {
        if bytes.len() == 32 {
            let mut out = [0u8; 32];
            out.copy_from_slice(&bytes);
            return Ok(out);
        }
    }
    let digest = Sha256::digest(raw.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    Ok(out)
}
fn encrypt_url(key: &[u8; 32], plaintext: &str) -> Result<String, ApiError> {
    let cipher = <aes_gcm::Aes256Gcm as aes_gcm::KeyInit>::new_from_slice(key).map_err(|e| ApiError::Internal(e.to_string()))?;
    let mut nonce_bytes = [0u8; 12];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce_bytes);
    let nonce = aes_gcm::Nonce::from_slice(&nonce_bytes);
    let ct = cipher
        .encrypt(nonce, plaintext.as_bytes())
        .map_err(|_| ApiError::Internal("Failed to encrypt database URL.".into()))?;
    let mut out = Vec::with_capacity(12 + ct.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ct);
    Ok(B64.encode(out))
}
fn decrypt_url(key: &[u8; 32], encoded: &str) -> Result<String, ApiError> {
    let data = B64.decode(encoded).map_err(|_| ApiError::Internal("Stored database configuration is invalid.".into()))?;
    if data.len() < 13 {
        return Err(ApiError::Internal("Stored database configuration is invalid.".into()));
    }
    let (nonce_bytes, ct) = data.split_at(12);
    let cipher = <aes_gcm::Aes256Gcm as aes_gcm::KeyInit>::new_from_slice(key).map_err(|e| ApiError::Internal(e.to_string()))?;
    let nonce = aes_gcm::Nonce::from_slice(nonce_bytes);
    let pt = cipher
        .decrypt(nonce, ct)
        .map_err(|_| ApiError::Internal("Stored database configuration could not be decrypted.".into()))?;
    String::from_utf8(pt).map_err(|_| ApiError::Internal("Stored database configuration is invalid.".into()))
}
fn mask_db_url(url: &str) -> (Option<String>, Option<String>, Option<String>) {
    let without_scheme = url.split("://").nth(1).unwrap_or(url);
    let (userinfo_host, db) = if let Some((l, r)) = without_scheme.rsplit_once('/') {
        (l, Some(r.split('?').next().unwrap_or(r).to_string()))
    } else {
        (without_scheme, None)
    };
    let (user, host) = if let Some((u, h)) = userinfo_host.rsplit_once('@') {
        let uname = u.split(':').next().unwrap_or(u);
        (Some(uname.to_string()), Some(h.split('?').next().unwrap_or(h).to_string()))
    } else {
        (None, Some(userinfo_host.split('?').next().unwrap_or(userinfo_host).to_string()))
    };
    (host, db.filter(|s| !s.is_empty()), user.filter(|s| !s.is_empty()))
}
impl AppState {
    async fn tenant_db(&self, company_id: Uuid) -> Result<PgPool, ApiError> {
        let row = sqlx::query("SELECT status, encrypted_database_url FROM tenant_db_configs WHERE company_id=$1")
            .bind(company_id)
            .fetch_optional(&self.control)
            .await?;
        if let Some(r) = row {
            let status: String = r.get("status");
            if status == "external_active" {
                if let Some(enc) = r.get::<Option<String>, _>("encrypted_database_url") {
                    if let Some(pool) = self.tenant_pools.read().await.get(&company_id).cloned() {
                        return Ok(pool);
                    }
                    let url = decrypt_url(&self.enc_key, &enc)?;
                    let pool = PgPoolOptions::new()
                        .max_connections(5)
                        .acquire_timeout(StdDuration::from_secs(10))
                        .connect(&url)
                        .await
                        .map_err(|_| ApiError::Internal("Tenant database is unavailable.".into()))?;
                    self.tenant_pools.write().await.insert(company_id, pool.clone());
                    return Ok(pool);
                }
            }
        }
        Ok(self.shared.clone())
    }
    async fn invalidate_tenant_pool(&self, company_id: Uuid) {
        self.tenant_pools.write().await.remove(&company_id);
    }
    async fn company_access_allowed(&self, company_id: Uuid) -> Result<bool, ApiError> {
        let allowed: bool = sqlx::query_scalar("SELECT c.status='active' AND (c.subscription_status IN ('active','licensed') AND (EXISTS(SELECT 1 FROM subscriptions s WHERE s.company_id=c.id AND s.status='active') OR EXISTS(SELECT 1 FROM company_licenses l WHERE l.activated_company_id=c.id AND l.revoked_at IS NULL AND (l.expires_at IS NULL OR l.expires_at>now()))) OR (c.subscription_status='trialing' AND c.trial_ends_at>now())) FROM companies c WHERE c.id=$1")
            .bind(company_id).fetch_one(&self.control).await?;
        Ok(allowed)
    }
}
async fn upsert_login_directory(db: &PgPool, email: &str, company_id: Uuid, user_id: Uuid, is_platform_owner: bool) -> Result<(), ApiError> {
    sqlx::query("INSERT INTO login_directory(email_normalized,company_id,user_id,is_platform_owner) VALUES($1,$2,$3,$4) ON CONFLICT(email_normalized) DO UPDATE SET company_id=EXCLUDED.company_id,user_id=EXCLUDED.user_id,is_platform_owner=EXCLUDED.is_platform_owner,updated_at=now()")
        .bind(normalize_email(email)).bind(company_id).bind(user_id).bind(is_platform_owner).execute(db).await?;
    Ok(())
}

#[async_trait]
impl<S> FromRequestParts<S> for User
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let State(app) = State::<AppState>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiError::unauthorized())?;
        let token = parts
            .headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .ok_or_else(ApiError::unauthorized)?;
        let data = decode::<Claims>(
            token,
            &DecodingKey::from_secret(app.jwt_secret.as_bytes()),
            &Validation::default(),
        )
        .map_err(|_| ApiError::unauthorized())?;
        let id = Uuid::parse_str(&data.claims.sub).map_err(|_| ApiError::unauthorized())?;
        let company_id = data.claims.company_id.unwrap_or_else(Uuid::nil);
        let path = parts.uri.path().to_string();
        let user_db = if data.claims.role == "PlatformOwner" || company_id.is_nil() {
            app.shared.clone()
        } else {
            app.tenant_db(company_id).await.unwrap_or_else(|_| app.shared.clone())
        };
        let row = sqlx::query("SELECT u.id,u.company_id,u.email,u.full_name,u.manager_id,r.name AS role FROM users u JOIN roles r ON r.id=u.role_id WHERE u.id=$1 AND u.is_active=true")
            .bind(id)
            .fetch_optional(&user_db)
            .await?
            .ok_or_else(ApiError::unauthorized)?;
        let user = User {
            id: row.try_get("id")?,
            company_id: row.try_get("company_id")?,
            email: row.try_get("email")?,
            full_name: row.try_get("full_name")?,
            manager_id: row.try_get("manager_id")?,
            role: row.try_get("role")?,
        };
        if user.role != "PlatformOwner"
            && !path.starts_with("/v1/billing/")
            && path != "/v1/licenses/redeem"
            && path != "/v1/auth/me"
            && !path.starts_with("/v1/company/")
        {
            if !app.company_access_allowed(user.company_id).await.unwrap_or(false) {
                return Err(ApiError::forbidden());
            }
        }
        Ok(user)
    }
}

#[async_trait]
impl<S> FromRequestParts<S> for TenantCtx
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let State(app) = State::<AppState>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiError::unauthorized())?;
        let user = User::from_request_parts(parts, state).await?;
        let db = if user.role == "PlatformOwner" {
            app.shared.clone()
        } else {
            app.tenant_db(user.company_id).await?
        };
        Ok(TenantCtx { user, db })
    }
}

#[derive(Deserialize)]
struct Login {
    email: String,
    password: String,
}
async fn login(State(s): State<AppState>, Json(body): Json<Login>) -> ApiResult {
    let email = normalize_email(&body.email);
    let dir = sqlx::query("SELECT company_id, user_id, is_platform_owner FROM login_directory WHERE email_normalized=$1")
        .bind(&email)
        .fetch_optional(&s.control)
        .await?;
    let (_company_id_hint, user_id, tenant_db, _is_platform_owner): (Uuid, Option<Uuid>, PgPool, bool) = if let Some(r) = dir {
        let cid: Uuid = r.try_get("company_id")?;
        let uid: Uuid = r.try_get("user_id")?;
        let is_po: bool = r.try_get("is_platform_owner")?;
        let db = if is_po { s.shared.clone() } else { s.tenant_db(cid).await? };
        (cid, Some(uid), db, is_po)
    } else {
        // fallback for environments not yet backfilled
        (Uuid::nil(), None, s.shared.clone(), false)
    };
    let row = if let Some(uid) = user_id {
        sqlx::query("SELECT u.id,u.company_id,u.email,u.password_hash,u.full_name,r.name AS role FROM users u JOIN roles r ON r.id=u.role_id WHERE u.id=$1 AND u.is_active=true")
            .bind(uid).fetch_optional(&tenant_db).await?
    } else {
        sqlx::query("SELECT u.id,u.company_id,u.email,u.password_hash,u.full_name,r.name AS role FROM users u JOIN roles r ON r.id=u.role_id WHERE lower(u.email)=lower($1) AND u.is_active=true")
            .bind(&email).fetch_optional(&tenant_db).await?
    }.ok_or_else(ApiError::unauthorized)?;
    let stored: String = row.try_get("password_hash")?;
    if !verify(&body.password, &stored).unwrap_or(false) {
        return Err(ApiError::unauthorized());
    }
    let id: Uuid = row.try_get("id")?;
    let company_id: Uuid = row.try_get("company_id")?;
    let email_out: String = row.try_get("email")?;
    let name: String = row.try_get("full_name")?;
    let role: String = row.try_get("role")?;
    if role != "PlatformOwner" {
        // ensure directory exists/synced for future logins
        let _ = upsert_login_directory(&s.control, &email_out, company_id, id, false).await;
        if !s.company_access_allowed(company_id).await.unwrap_or(false) && role != "PlatformOwner" {
            // allow auth/me/billing paths to handle? login still issues token; gating happens on requests except whitelisted
        }
    } else {
        let _ = upsert_login_directory(&s.control, &email_out, company_id, id, true).await;
    }
    let exp = (Utc::now() + Duration::hours(24)).timestamp() as usize;
    let tenant_mode = if role == "PlatformOwner" { "control".to_string() } else {
        let status: Option<String> = sqlx::query_scalar("SELECT status FROM tenant_db_configs WHERE company_id=$1").bind(company_id).fetch_optional(&s.control).await?;
        if status.as_deref() == Some("external_active") { "external".into() } else { "shared".into() }
    };
    let token = encode(
        &Header::default(),
        &Claims {
            sub: id.to_string(),
            email: email_out.clone(),
            role: role.clone(),
            exp,
            company_id: Some(company_id),
            tenant: Some(tenant_mode),
        },
        &EncodingKey::from_secret(s.jwt_secret.as_bytes()),
    )
    .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(ok(
        json!({"access_token":token,"token_type":"Bearer","expires_in":86400,"user":{"id":id,"company_id":company_id,"email":email_out,"full_name":name,"role":role}}),
    ))
}
async fn me(user: User) -> Json<Value> {
    ok(
        json!({"id":user.id,"company_id":user.company_id,"email":user.email,"full_name":user.full_name,"role":user.role,"manager_id":user.manager_id}),
    )
}

async fn active(State(s): State<AppState>, u: User) -> ApiResult {
    let row=sqlx::query("SELECT a.id,a.check_in,a.location,b.id AS break_id,b.started_at AS break_started_at FROM attendance a LEFT JOIN breaks b ON b.attendance_id=a.id AND b.ended_at IS NULL WHERE a.user_id=$1 AND a.check_out IS NULL")
  .bind(u.id).fetch_optional(&s.shared).await?;
    if let Some(r) = row {
        let break_id: Option<Uuid> = r.try_get("break_id")?;
        let break_started: Option<DateTime<Utc>> = r.try_get("break_started_at")?;
        let current_break = break_id.map(|id| json!({"id":id,"started_at":break_started}));
        Ok(ok(
            json!({"has_active_checkin":true,"attendance":{"id":r.try_get::<Uuid,_>("id")?,"check_in":r.try_get::<DateTime<Utc>,_>("check_in")?,"location":r.try_get::<String,_>("location")?,"current_break":current_break}}),
        ))
    } else {
        Ok(ok(json!({"has_active_checkin":false,"attendance":null})))
    }
}
#[derive(Deserialize)]
struct CheckInBody {
    notes: Option<String>,
    location: Option<String>,
}
async fn check_in(
    State(s): State<AppState>,
    u: User,
    body: Option<Json<CheckInBody>>,
) -> ApiResult {
    let b = body.map(|x| x.0).unwrap_or(CheckInBody {
        notes: None,
        location: None,
    });
    let r=sqlx::query("INSERT INTO attendance(company_id,user_id,notes,location) VALUES($1,$2,$3,$4) RETURNING id,check_in,location").bind(u.company_id).bind(u.id).bind(b.notes).bind(b.location.unwrap_or_else(||"Office".into())).fetch_one(&s.shared).await.map_err(|e|match e{sqlx::Error::Database(ref d) if d.code().as_deref()==Some("23505")=>ApiError::conflict("ACTIVE_CHECKIN_EXISTS","User already has an active check-in session."),other=>ApiError::Database(other)})?;
    Ok(ok(
        json!({"attendance_id":r.try_get::<Uuid,_>("id")?,"check_in":r.try_get::<DateTime<Utc>,_>("check_in")?,"status":"Active","location":r.try_get::<String,_>("location")?}),
    ))
}
async fn check_out(State(s): State<AppState>, u: User) -> ApiResult {
    let mut tx = s.shared.begin().await?;
    let row = sqlx::query(
        "SELECT id,check_in FROM attendance WHERE user_id=$1 AND check_out IS NULL FOR UPDATE",
    )
    .bind(u.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| {
        ApiError::conflict("NO_ACTIVE_CHECKIN", "There is no active check-in to close.")
    })?;
    let id: Uuid = row.try_get("id")?;
    let checkin: DateTime<Utc> = row.try_get("check_in")?;
    let now = Utc::now();
    sqlx::query("UPDATE breaks SET ended_at=$2 WHERE attendance_id=$1 AND ended_at IS NULL")
        .bind(id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE attendance SET check_out=$2 WHERE id=$1")
        .bind(id)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    let break_hours:f64=sqlx::query_scalar("SELECT COALESCE(SUM(EXTRACT(EPOCH FROM (COALESCE(ended_at,$2)-started_at))/3600),0)::float8 FROM breaks WHERE attendance_id=$1").bind(id).bind(now).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    let gross = (now - checkin).num_seconds() as f64 / 3600.0;
    Ok(ok(
        json!({"attendance_id":id,"check_in":checkin,"check_out":now,"total_gross_hours":round2(gross),"total_break_hours":round2(break_hours),"total_net_hours":round2((gross-break_hours).max(0.0))}),
    ))
}
fn round2(n: f64) -> f64 {
    (n * 100.0).round() / 100.0
}
async fn attendance_history(
    State(s): State<AppState>,
    u: User,
    Query(q): Query<DateRange>,
) -> ApiResult {
    let start = q
        .start_date
        .unwrap_or_else(|| Utc::now().date_naive() - Duration::days(30));
    let end = q.end_date.unwrap_or_else(|| Utc::now().date_naive());
    if end < start {
        return Err(ApiError::bad("end_date must be on or after start_date."));
    }
    let rows=sqlx::query("SELECT a.id,a.check_in,a.check_out,a.location,COALESCE(SUM(EXTRACT(EPOCH FROM (COALESCE(b.ended_at,CASE WHEN a.check_out IS NULL THEN now() ELSE a.check_out END)-b.started_at))/3600),0)::float8 AS break_hours FROM attendance a LEFT JOIN breaks b ON b.attendance_id=a.id WHERE a.user_id=$1 AND a.check_in >= $2::date AND a.check_in < ($3::date + 1) GROUP BY a.id ORDER BY a.check_in DESC")
  .bind(u.id).bind(start).bind(end).fetch_all(&s.shared).await?;
    let data:Vec<Value>=rows.into_iter().map(|r|{let ci:DateTime<Utc>=r.get("check_in");let co:Option<DateTime<Utc>>=r.get("check_out");let br:f64=r.get("break_hours");json!({"id":r.get::<Uuid,_>("id"),"check_in":ci,"check_out":co,"location":r.get::<String,_>("location"),"gross_hours":round2(co.map(|x|(x-ci).num_seconds() as f64/3600.0).unwrap_or((Utc::now()-ci).num_seconds() as f64/3600.0)),"break_hours":round2(br),"net_hours":round2((co.map(|x|(x-ci).num_seconds() as f64/3600.0).unwrap_or((Utc::now()-ci).num_seconds() as f64/3600.0)-br).max(0.0))})}).collect();
    Ok(ok(data))
}
async fn break_start(State(s): State<AppState>, u: User) -> ApiResult {
    let att = sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM attendance WHERE user_id=$1 AND check_out IS NULL",
    )
    .bind(u.id)
    .fetch_optional(&s.shared)
    .await?
    .ok_or_else(|| ApiError::conflict("NO_ACTIVE_CHECKIN", "Check in before starting a break."))?;
    let r = sqlx::query(
        "INSERT INTO breaks(company_id,attendance_id) VALUES($1,$2) RETURNING id,started_at",
    )
    .bind(u.company_id)
    .bind(att)
    .fetch_one(&s.shared)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(ref d) if d.code().as_deref() == Some("23505") => {
            ApiError::conflict("BREAK_ALREADY_ACTIVE", "A break is already active.")
        }
        other => ApiError::Database(other),
    })?;
    Ok(ok(
        json!({"id":r.try_get::<Uuid,_>("id")?,"started_at":r.try_get::<DateTime<Utc>,_>("started_at")?}),
    ))
}
async fn break_end(State(s): State<AppState>, u: User) -> ApiResult {
    let r=sqlx::query("UPDATE breaks b SET ended_at=now() FROM attendance a WHERE b.attendance_id=a.id AND a.user_id=$1 AND a.check_out IS NULL AND b.ended_at IS NULL RETURNING b.id,b.started_at,b.ended_at").bind(u.id).fetch_optional(&s.shared).await?.ok_or_else(||ApiError::conflict("NO_ACTIVE_BREAK","There is no active break to end."))?;
    let start: DateTime<Utc> = r.try_get("started_at")?;
    let end: DateTime<Utc> = r.try_get("ended_at")?;
    Ok(ok(
        json!({"id":r.try_get::<Uuid,_>("id")?,"started_at":start,"ended_at":end,"duration_minutes":(end-start).num_minutes()}),
    ))
}

#[derive(Deserialize)]
struct DateRange {
    start_date: Option<NaiveDate>,
    end_date: Option<NaiveDate>,
}
async fn timesheets(State(s): State<AppState>, u: User, Query(q): Query<DateRange>) -> ApiResult {
    let start = q
        .start_date
        .unwrap_or_else(|| Utc::now().date_naive() - Duration::days(30));
    let end = q.end_date.unwrap_or_else(|| Utc::now().date_naive());
    if end < start {
        return Err(ApiError::bad("end_date must be on or after start_date."));
    }
    let rows=sqlx::query("SELECT id,period_start,period_end,total_gross_hours,total_break_hours,total_net_hours,overtime_hours,approval_status,submitted_at,decided_at,decision_comments FROM timesheets WHERE user_id=$1 AND period_start<=$3 AND period_end>=$2 ORDER BY period_start DESC").bind(u.id).bind(start).bind(end).fetch_all(&s.shared).await?;
    Ok(ok(rows.into_iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"period_start":r.get::<NaiveDate,_>("period_start"),"period_end":r.get::<NaiveDate,_>("period_end"),"total_gross_hours":r.get::<f64,_>("total_gross_hours"),"total_break_hours":r.get::<f64,_>("total_break_hours"),"total_net_hours":r.get::<f64,_>("total_net_hours"),"overtime_hours":r.get::<f64,_>("overtime_hours"),"status":r.get::<String,_>("approval_status"),"submitted_at":r.get::<Option<DateTime<Utc>>,_>("submitted_at"),"decided_at":r.get::<Option<DateTime<Utc>>,_>("decided_at"),"comments":r.get::<Option<String>,_>("decision_comments")})).collect::<Vec<_>>()))
}
#[derive(Deserialize)]
struct Period {
    period_start: NaiveDate,
    period_end: NaiveDate,
}
async fn create_timesheet(State(s): State<AppState>, u: User, Json(p): Json<Period>) -> ApiResult {
    if p.period_end < p.period_start {
        return Err(ApiError::bad(
            "period_end must be on or after period_start.",
        ));
    }
    let standard: f64 = setting_f64(&s.shared, u.company_id, "standard_week_hours", 37.5).await?;
    let mut tx = s.shared.begin().await?;
    let totals=sqlx::query("WITH shifts AS (SELECT date_trunc('week',a.check_in)::date AS week_start,EXTRACT(EPOCH FROM(a.check_out-a.check_in))/3600 AS gross,COALESCE(b.h,0) AS breaks FROM attendance a LEFT JOIN LATERAL (SELECT SUM(EXTRACT(EPOCH FROM(COALESCE(x.ended_at,a.check_out)-x.started_at))/3600) h FROM breaks x WHERE x.attendance_id=a.id) b ON true WHERE a.user_id=$1 AND a.check_out IS NOT NULL AND a.check_in >= $2::date AND a.check_in < ($3::date+1)),weekly AS (SELECT week_start,SUM(gross-breaks) AS net FROM shifts GROUP BY week_start) SELECT COALESCE((SELECT SUM(gross) FROM shifts),0)::float8 AS gross,COALESCE((SELECT SUM(breaks) FROM shifts),0)::float8 AS breaks,COALESCE((SELECT SUM(GREATEST(net,0)) FROM weekly),0)::float8 AS net,COALESCE((SELECT SUM(GREATEST(net-$4,0)) FROM weekly),0)::float8 AS overtime").bind(u.id).bind(p.period_start).bind(p.period_end).bind(standard).fetch_one(&mut *tx).await?;
    let gross: f64 = totals.try_get("gross")?;
    let breaks: f64 = totals.try_get("breaks")?;
    let net: f64 = totals.try_get("net")?;
    let overtime: f64 = totals.try_get("overtime")?;
    let r=sqlx::query("INSERT INTO timesheets(company_id,user_id,period_start,period_end,total_gross_hours,total_break_hours,total_net_hours,overtime_hours) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(user_id,period_start,period_end) DO UPDATE SET total_gross_hours=EXCLUDED.total_gross_hours,total_break_hours=EXCLUDED.total_break_hours,total_net_hours=EXCLUDED.total_net_hours,overtime_hours=EXCLUDED.overtime_hours,updated_at=now() WHERE timesheets.approval_status IN ('Draft','Rejected') RETURNING id,approval_status,total_gross_hours,total_break_hours,total_net_hours,overtime_hours").bind(u.company_id).bind(u.id).bind(p.period_start).bind(p.period_end).bind(gross).bind(breaks).bind(net).bind(overtime).fetch_optional(&mut *tx).await?.ok_or_else(||ApiError::conflict("TIMESHEET_LOCKED","A submitted or approved timesheet cannot be regenerated."))?;
    tx.commit().await?;
    Ok(ok(
        json!({"id":r.try_get::<Uuid,_>("id")?,"status":r.try_get::<String,_>("approval_status")?,"total_gross_hours":r.try_get::<f64,_>("total_gross_hours")?,"total_break_hours":r.try_get::<f64,_>("total_break_hours")?,"total_net_hours":r.try_get::<f64,_>("total_net_hours")?,"overtime_hours":r.try_get::<f64,_>("overtime_hours")?}),
    ))
}
async fn submit_timesheet(State(s): State<AppState>, u: User, Path(id): Path<Uuid>) -> ApiResult {
    let r=sqlx::query("UPDATE timesheets SET approval_status='Pending',submitted_at=now(),updated_at=now() WHERE id=$1 AND user_id=$2 AND approval_status IN ('Draft','Rejected') RETURNING id,approval_status,submitted_at").bind(id).bind(u.id).fetch_optional(&s.shared).await?.ok_or_else(||ApiError::not_found("Draft timesheet not found or it cannot be submitted."))?;
    Ok(ok(
        json!({"id":r.try_get::<Uuid,_>("id")?,"status":r.try_get::<String,_>("approval_status")?,"submitted_at":r.try_get::<DateTime<Utc>,_>("submitted_at")?}),
    ))
}
#[derive(Deserialize)]
struct Decision {
    status: String,
    comments: Option<String>,
}
async fn timesheet_decision(
    State(s): State<AppState>,
    u: User,
    Path(id): Path<Uuid>,
    Json(d): Json<Decision>,
) -> ApiResult {
    let target = sqlx::query_scalar::<_, Uuid>("SELECT user_id FROM timesheets WHERE id=$1")
        .bind(id)
        .fetch_optional(&s.shared)
        .await?
        .ok_or_else(|| ApiError::not_found("Timesheet not found."))?;
    ensure_review_access(&s.shared, &u, target).await?;
    if target == u.id {
        return Err(ApiError::forbidden());
    }
    if !["Approved", "Rejected"].contains(&d.status.as_str()) {
        return Err(ApiError::bad("status must be Approved or Rejected."));
    }
    let mut tx = s.shared.begin().await?;
    let r=sqlx::query("UPDATE timesheets SET approval_status=$2,decided_at=now(),decided_by=$3,decision_comments=$4,updated_at=now() WHERE id=$1 AND approval_status='Pending' RETURNING id,user_id,approval_status").bind(id).bind(&d.status).bind(u.id).bind(&d.comments).fetch_optional(&mut *tx).await?.ok_or_else(||ApiError::conflict("INVALID_STATE","Only pending timesheets can be decided."))?;
    let owner: Uuid = r.try_get("user_id")?;
    notify(
        &mut tx,
        owner,
        "Timesheet update",
        &format!("Your timesheet was {}.", d.status),
    )
    .await?;
    audit(
        &mut tx,
        u.id,
        "timesheets",
        id,
        &d.status,
        None,
        json!({"status":d.status,"comments":d.comments}),
    )
    .await?;
    tx.commit().await?;
    Ok(ok(json!({"id":id,"status":d.status,"decided_by":u.id})))
}

async fn leave_balances(
    State(s): State<AppState>,
    u: User,
    Query(q): Query<YearQuery>,
) -> ApiResult {
    let year = q.year.unwrap_or(Utc::now().year());
    let rows=sqlx::query("SELECT lt.id AS leave_type_id,lt.name,lt.unit,COALESCE(lb.entitlement,0)::float8 entitlement,COALESCE(lb.carry_over,0)::float8 carry_over,COALESCE(lb.taken,0)::float8 taken,COALESCE(lb.pending,0)::float8 pending,(COALESCE(lb.entitlement,0)+COALESCE(lb.carry_over,0)-COALESCE(lb.taken,0))::float8 remaining FROM leave_types lt LEFT JOIN leave_balances lb ON lb.leave_type_id=lt.id AND lb.user_id=$1 AND lb.year=$2 WHERE lt.enabled=true ORDER BY lt.name").bind(u.id).bind(year).fetch_all(&s.shared).await?;
    Ok(ok(rows.into_iter().map(|r|json!({"leave_type_id":r.get::<Uuid,_>("leave_type_id"),"name":r.get::<String,_>("name"),"unit":r.get::<String,_>("unit"),"entitlement":r.get::<f64,_>("entitlement"),"carry_over":r.get::<f64,_>("carry_over"),"taken":r.get::<f64,_>("taken"),"pending":r.get::<f64,_>("pending"),"remaining":r.get::<f64,_>("remaining")})).collect::<Vec<_>>()))
}
#[derive(Deserialize)]
struct YearQuery {
    year: Option<i32>,
}
#[derive(Deserialize)]
struct LeaveRequestBody {
    leave_type_id: Uuid,
    start_date: NaiveDate,
    end_date: NaiveDate,
    is_half_day: Option<bool>,
    reason: Option<String>,
}
async fn create_leave(
    State(s): State<AppState>,
    u: User,
    Json(b): Json<LeaveRequestBody>,
) -> ApiResult {
    if b.end_date < b.start_date {
        return Err(ApiError::bad("end_date must be on or after start_date."));
    }
    if b.is_half_day.unwrap_or(false) && b.end_date != b.start_date {
        return Err(ApiError::bad("A half-day request must use a single date."));
    }
    let kind = sqlx::query("SELECT name,unit FROM leave_types WHERE id=$1 AND enabled=true")
        .bind(b.leave_type_id)
        .fetch_optional(&s.shared)
        .await?
        .ok_or_else(|| ApiError::bad("Unknown leave_type_id."))?;
    let name: String = kind.try_get("name")?;
    let days = if b.is_half_day.unwrap_or(false) {
        0.5
    } else {
        count_working_days(&s.shared, u.company_id, b.start_date, b.end_date).await?
    };
    if days <= 0.0 {
        return Err(ApiError::bad(
            "Leave request must include at least one working day.",
        ));
    }
    let year = b.start_date.year();
    let mut tx = s.shared.begin().await?;
    if name == "Annual leave" {
        sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
            .bind(u.id)
            .fetch_one(&mut *tx)
            .await?;
        let bal=sqlx::query("SELECT entitlement+carry_over-taken-pending AS available FROM leave_balances WHERE user_id=$1 AND leave_type_id=$2 AND year=$3").bind(u.id).bind(b.leave_type_id).bind(year).fetch_optional(&mut *tx).await?;
        if let Some(row) = bal {
            let available: f64 = row.try_get("available")?;
            if days > available {
                return Err(ApiError::conflict(
                    "INSUFFICIENT_LEAVE_BALANCE",
                    "The request exceeds the available leave balance.",
                ));
            }
        }
    }
    let r=sqlx::query("INSERT INTO leave_requests(company_id,user_id,leave_type_id,start_date,end_date,is_half_day,total_days,reason) VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id,status,submitted_at").bind(u.company_id).bind(u.id).bind(b.leave_type_id).bind(b.start_date).bind(b.end_date).bind(b.is_half_day.unwrap_or(false)).bind(days).bind(b.reason.unwrap_or_default()).fetch_one(&mut *tx).await?;
    sqlx::query("INSERT INTO leave_balances(company_id,user_id,leave_type_id,year,entitlement,pending) VALUES($1,$2,$3,$4,0,$5) ON CONFLICT(user_id,leave_type_id,year) DO UPDATE SET pending=leave_balances.pending+EXCLUDED.pending,updated_at=now()").bind(u.company_id).bind(u.id).bind(b.leave_type_id).bind(year).bind(days).execute(&mut *tx).await?;
    let id: Uuid = r.try_get("id")?;
    audit(
        &mut tx,
        u.id,
        "leave_requests",
        id,
        "Created",
        None,
        json!({"type":name,"start_date":b.start_date,"end_date":b.end_date,"total_days":days}),
    )
    .await?;
    if let Some(manager) = u.manager_id {
        notify(
            &mut tx,
            manager,
            "Leave request submitted",
            &format!("{} requested {} leave.", u.full_name, name),
        )
        .await?
    }
    tx.commit().await?;
    Ok(ok(
        json!({"id":id,"status":r.try_get::<String,_>("status")?,"submitted_at":r.try_get::<DateTime<Utc>,_>("submitted_at")?,"total_days":days}),
    ))
}
async fn list_leave(State(s): State<AppState>, u: User) -> ApiResult {
    let rows=sqlx::query("SELECT lr.id,lt.name AS leave_type,lr.start_date,lr.end_date,lr.is_half_day,lr.total_days,lr.reason,lr.status,lr.submitted_at,lr.decision_comments FROM leave_requests lr JOIN leave_types lt ON lt.id=lr.leave_type_id WHERE lr.user_id=$1 ORDER BY lr.start_date DESC").bind(u.id).fetch_all(&s.shared).await?;
    Ok(ok(rows.into_iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"leave_type":r.get::<String,_>("leave_type"),"start_date":r.get::<NaiveDate,_>("start_date"),"end_date":r.get::<NaiveDate,_>("end_date"),"is_half_day":r.get::<bool,_>("is_half_day"),"total_days":r.get::<f64,_>("total_days"),"reason":r.get::<String,_>("reason"),"status":r.get::<String,_>("status"),"submitted_at":r.get::<DateTime<Utc>,_>("submitted_at"),"decision_comments":r.get::<Option<String>,_>("decision_comments")})).collect::<Vec<_>>()))
}
async fn cancel_leave(State(s): State<AppState>, u: User, Path(id): Path<Uuid>) -> ApiResult {
    let mut tx = s.shared.begin().await?;
    let r=sqlx::query("UPDATE leave_requests SET status='Cancelled' WHERE id=$1 AND user_id=$2 AND status='Pending' RETURNING leave_type_id,start_date,total_days").bind(id).bind(u.id).fetch_optional(&mut *tx).await?.ok_or_else(||ApiError::conflict("INVALID_STATE","Only your pending leave request can be cancelled."))?;
    sqlx::query("UPDATE leave_balances SET pending=GREATEST(0,pending-$4),updated_at=now() WHERE user_id=$1 AND leave_type_id=$2 AND year=$3").bind(u.id).bind(r.get::<Uuid,_>("leave_type_id")).bind(r.get::<NaiveDate,_>("start_date").year()).bind(r.get::<f64,_>("total_days")).execute(&mut *tx).await?;
    audit(
        &mut tx,
        u.id,
        "leave_requests",
        id,
        "Cancelled",
        None,
        json!({"status":"Cancelled"}),
    )
    .await?;
    tx.commit().await?;
    Ok(ok(json!({"id":id,"status":"Cancelled"})))
}
async fn leave_decision(
    State(s): State<AppState>,
    u: User,
    Path(id): Path<Uuid>,
    Json(d): Json<Decision>,
) -> ApiResult {
    let target = sqlx::query_scalar::<_, Uuid>("SELECT user_id FROM leave_requests WHERE id=$1")
        .bind(id)
        .fetch_optional(&s.shared)
        .await?
        .ok_or_else(|| ApiError::not_found("Leave request not found."))?;
    ensure_review_access(&s.shared, &u, target).await?;
    if target == u.id {
        return Err(ApiError::forbidden());
    }
    if !["Approved", "Rejected"].contains(&d.status.as_str()) {
        return Err(ApiError::bad("status must be Approved or Rejected."));
    }
    let mut tx = s.shared.begin().await?;
    let r=sqlx::query("UPDATE leave_requests SET status=$2,decided_at=now(),decided_by=$3,decision_comments=$4 WHERE id=$1 AND status='Pending' RETURNING user_id,leave_type_id,start_date,total_days").bind(id).bind(&d.status).bind(u.id).bind(&d.comments).fetch_optional(&mut *tx).await?.ok_or_else(||ApiError::conflict("INVALID_STATE","Only pending leave requests can be decided."))?;
    let owner: Uuid = r.get("user_id");
    let leave_type: Uuid = r.get("leave_type_id");
    let year: i32 = r.get::<NaiveDate, _>("start_date").year();
    let days: f64 = r.get("total_days");
    sqlx::query("UPDATE leave_balances SET pending=GREATEST(0,pending-$4),taken=taken+CASE WHEN $5='Approved' THEN $4 ELSE 0 END,updated_at=now() WHERE user_id=$1 AND leave_type_id=$2 AND year=$3").bind(owner).bind(leave_type).bind(year).bind(days).bind(&d.status).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO leave_approvals(company_id,leave_request_id,approver_id,decision,comments) VALUES($1,$2,$3,$4,$5)").bind(u.company_id).bind(id).bind(u.id).bind(&d.status).bind(d.comments.clone().unwrap_or_default()).execute(&mut *tx).await?;
    notify(
        &mut tx,
        owner,
        "Leave request update",
        &format!("Your leave request was {}.", d.status),
    )
    .await?;
    audit(
        &mut tx,
        u.id,
        "leave_requests",
        id,
        &d.status,
        None,
        json!({"status":d.status,"comments":d.comments}),
    )
    .await?;
    tx.commit().await?;
    Ok(ok(json!({"id":id,"status":d.status,"decided_by":u.id})))
}
async fn count_working_days(
    db: &PgPool,
    company_id: Uuid,
    start: NaiveDate,
    end: NaiveDate,
) -> Result<f64, ApiError> {
    let holidays:Vec<NaiveDate>=sqlx::query_scalar("SELECT calendar_date FROM working_calendar WHERE calendar_date BETWEEN $1 AND $2 AND is_working_day=false").bind(start).bind(end).fetch_all(db).await?;
    let configured = sqlx::query_scalar::<_, Value>(
        "SELECT setting_value FROM company_settings WHERE company_id=$1 AND setting_key='workweek_days'",
    )
    .bind(company_id)
    .fetch_optional(db)
    .await?;
    let working: Vec<u32> = configured
        .and_then(|v| v.as_array().cloned())
        .map(|a| {
            a.into_iter()
                .filter_map(|v| v.as_u64().map(|n| n as u32))
                .collect()
        })
        .unwrap_or_else(|| vec![1, 2, 3, 4, 5]);
    let mut d = start;
    let mut n = 0;
    while d <= end {
        if working.contains(&d.weekday().number_from_monday()) && !holidays.contains(&d) {
            n += 1
        }
        d += Duration::days(1)
    }
    Ok(n as f64)
}

async fn toil_balance(State(s): State<AppState>, u: User) -> ApiResult {
    let r = sqlx::query(
        "SELECT COALESCE(SUM(hours),0)::float8 AS balance FROM toil_transactions WHERE user_id=$1",
    )
    .bind(u.id)
    .fetch_one(&s.shared)
    .await?;
    let pending:f64=sqlx::query_scalar("SELECT COALESCE(SUM(hours),0)::float8 FROM toil_requests WHERE user_id=$1 AND status='Pending'").bind(u.id).fetch_one(&s.shared).await?;
    Ok(ok(
        json!({"balance_hours":r.get::<f64,_>("balance"),"pending_hours":pending}),
    ))
}
async fn list_toil(State(s): State<AppState>, u: User) -> ApiResult {
    let rows=sqlx::query("SELECT id,transaction_type,hours,reason,source_id,expires_at,created_at FROM toil_transactions WHERE user_id=$1 ORDER BY created_at DESC").bind(u.id).fetch_all(&s.shared).await?;
    Ok(ok(rows.into_iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"type":r.get::<String,_>("transaction_type"),"hours":r.get::<f64,_>("hours"),"reason":r.get::<String,_>("reason"),"source_id":r.get::<Option<Uuid>,_>("source_id"),"expires_at":r.get::<Option<DateTime<Utc>>,_>("expires_at"),"created_at":r.get::<DateTime<Utc>,_>("created_at")})).collect::<Vec<_>>()))
}
#[derive(Deserialize)]
struct ToilRequestBody {
    request_type: String,
    hours: f64,
    requested_date: NaiveDate,
    reason: String,
}
async fn create_toil_request(
    State(s): State<AppState>,
    u: User,
    Json(b): Json<ToilRequestBody>,
) -> ApiResult {
    if !["Credit", "Usage"].contains(&b.request_type.as_str()) || b.hours <= 0.0 {
        return Err(ApiError::bad(
            "request_type must be Credit or Usage and hours must be positive.",
        ));
    }
    let mut tx = s.shared.begin().await?;
    if b.request_type == "Usage" {
        sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
            .bind(u.id)
            .fetch_one(&mut *tx)
            .await?;
        let bal: f64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(hours),0)::float8 FROM toil_transactions WHERE user_id=$1",
        )
        .bind(u.id)
        .fetch_one(&mut *tx)
        .await?;
        let waiting:f64=sqlx::query_scalar("SELECT COALESCE(SUM(hours),0)::float8 FROM toil_requests WHERE user_id=$1 AND request_type='Usage' AND status='Pending'").bind(u.id).fetch_one(&mut *tx).await?;
        if b.hours > bal - waiting {
            return Err(ApiError::conflict(
                "INSUFFICIENT_TOIL_BALANCE",
                "The request exceeds the available TOIL balance.",
            ));
        }
    }
    let r=sqlx::query("INSERT INTO toil_requests(company_id,user_id,request_type,hours,requested_date,reason) VALUES($1,$2,$3,$4,$5,$6) RETURNING id,status,submitted_at").bind(u.company_id).bind(u.id).bind(&b.request_type).bind(b.hours).bind(b.requested_date).bind(&b.reason).fetch_one(&mut *tx).await?;
    let id: Uuid = r.get("id");
    audit(
        &mut tx,
        u.id,
        "toil_requests",
        id,
        "Created",
        None,
        json!({"request_type":b.request_type,"hours":b.hours,"requested_date":b.requested_date}),
    )
    .await?;
    if let Some(m) = u.manager_id {
        notify(
            &mut tx,
            m,
            "TOIL request submitted",
            &format!(
                "{} submitted a TOIL {} request.",
                u.full_name,
                b.request_type.to_lowercase()
            ),
        )
        .await?
    }
    tx.commit().await?;
    Ok(ok(
        json!({"id":id,"status":r.get::<String,_>("status"),"submitted_at":r.get::<DateTime<Utc>,_>("submitted_at")}),
    ))
}
async fn toil_decision(
    State(s): State<AppState>,
    u: User,
    Path(id): Path<Uuid>,
    Json(d): Json<Decision>,
) -> ApiResult {
    let row =
        sqlx::query("SELECT user_id,request_type,hours,reason FROM toil_requests WHERE id=$1")
            .bind(id)
            .fetch_optional(&s.shared)
            .await?
            .ok_or_else(|| ApiError::not_found("TOIL request not found."))?;
    let owner: Uuid = row.get("user_id");
    ensure_review_access(&s.shared, &u, owner).await?;
    if owner == u.id {
        return Err(ApiError::forbidden());
    }
    if !["Approved", "Rejected"].contains(&d.status.as_str()) {
        return Err(ApiError::bad("status must be Approved or Rejected."));
    }
    let mut tx = s.shared.begin().await?;
    let req=sqlx::query("UPDATE toil_requests SET status=$2,decided_at=now(),decided_by=$3,decision_comments=$4 WHERE id=$1 AND status='Pending' RETURNING request_type,hours,reason,user_id").bind(id).bind(&d.status).bind(u.id).bind(&d.comments).fetch_optional(&mut *tx).await?.ok_or_else(||ApiError::conflict("INVALID_STATE","Only pending TOIL requests can be decided."))?;
    let kind: String = req.get("request_type");
    let hours: f64 = req.get("hours");
    let owner: Uuid = req.get("user_id");
    if d.status == "Approved" {
        if kind == "Usage" {
            sqlx::query("SELECT id FROM users WHERE id=$1 FOR UPDATE")
                .bind(owner)
                .fetch_one(&mut *tx)
                .await?;
            let bal: f64 = sqlx::query_scalar(
                "SELECT COALESCE(SUM(hours),0)::float8 FROM toil_transactions WHERE user_id=$1",
            )
            .bind(owner)
            .fetch_one(&mut *tx)
            .await?;
            if hours > bal {
                return Err(ApiError::conflict(
                    "INSUFFICIENT_TOIL_BALANCE",
                    "The available TOIL balance changed before approval.",
                ));
            }
        }
        let (tt, signed) = if kind == "Credit" {
            ("Earned", hours)
        } else {
            ("Used", -hours)
        };
        sqlx::query("INSERT INTO toil_transactions(company_id,user_id,transaction_type,hours,reason,source_id,created_by) VALUES($1,$2,$3,$4,$5,$6,$7)").bind(u.company_id).bind(owner).bind(tt).bind(signed).bind(req.get::<String,_>("reason")).bind(id).bind(u.id).execute(&mut *tx).await?;
    }
    notify(
        &mut tx,
        owner,
        "TOIL request update",
        &format!("Your TOIL request was {}.", d.status),
    )
    .await?;
    audit(
        &mut tx,
        u.id,
        "toil_requests",
        id,
        &d.status,
        None,
        json!({"status":d.status,"comments":d.comments}),
    )
    .await?;
    tx.commit().await?;
    Ok(ok(json!({"id":id,"status":d.status})))
}

async fn remote_list(State(s): State<AppState>, u: User) -> ApiResult {
    let rows=sqlx::query("SELECT id,start_date,end_date,location,arrangement,notes,status,submitted_at,decision_comments FROM remote_working WHERE user_id=$1 ORDER BY start_date DESC").bind(u.id).fetch_all(&s.shared).await?;
    Ok(ok(rows.into_iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"start_date":r.get::<NaiveDate,_>("start_date"),"end_date":r.get::<NaiveDate,_>("end_date"),"location":r.get::<String,_>("location"),"arrangement":r.get::<String,_>("arrangement"),"notes":r.get::<String,_>("notes"),"status":r.get::<String,_>("status"),"submitted_at":r.get::<DateTime<Utc>,_>("submitted_at"),"decision_comments":r.get::<Option<String>,_>("decision_comments")})).collect::<Vec<_>>()))
}
#[derive(Deserialize)]
struct RemoteBody {
    start_date: NaiveDate,
    end_date: Option<NaiveDate>,
    location: String,
    arrangement: Option<String>,
    notes: Option<String>,
}
async fn create_remote(State(s): State<AppState>, u: User, Json(b): Json<RemoteBody>) -> ApiResult {
    let end = b.end_date.unwrap_or(b.start_date);
    if end < b.start_date {
        return Err(ApiError::bad("end_date must be on or after start_date."));
    }
    let arrangement = b.arrangement.unwrap_or_else(|| "Full day".into());
    if !["Full day", "Morning only", "Afternoon only"].contains(&arrangement.as_str()) {
        return Err(ApiError::bad(
            "arrangement must be Full day, Morning only, or Afternoon only.",
        ));
    }
    let mut tx = s.shared.begin().await?;
    let conflict:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM remote_working WHERE user_id=$1 AND status IN ('Pending','Approved') AND daterange(start_date,end_date,'[]') && daterange($2,$3,'[]'))").bind(u.id).bind(b.start_date).bind(end).fetch_one(&mut *tx).await?;
    if conflict {
        return Err(ApiError::conflict(
            "REMOTE_WORK_CONFLICT",
            "A pending or approved remote work arrangement already overlaps these dates.",
        ));
    }
    let r=sqlx::query("INSERT INTO remote_working(company_id,user_id,start_date,end_date,location,arrangement,notes) VALUES($1,$2,$3,$4,$5,$6,$7) RETURNING id,status,submitted_at").bind(u.company_id).bind(u.id).bind(b.start_date).bind(end).bind(&b.location).bind(&arrangement).bind(b.notes.unwrap_or_default()).fetch_one(&mut *tx).await?;
    let id: Uuid = r.get("id");
    audit(&mut tx,u.id,"remote_working",id,"Created",None,json!({"start_date":b.start_date,"end_date":end,"location":b.location,"arrangement":arrangement})).await?;
    if let Some(m) = u.manager_id {
        notify(
            &mut tx,
            m,
            "Remote work request",
            &format!("{} submitted a remote work request.", u.full_name),
        )
        .await?
    }
    tx.commit().await?;
    Ok(ok(
        json!({"id":id,"status":r.get::<String,_>("status"),"submitted_at":r.get::<DateTime<Utc>,_>("submitted_at")}),
    ))
}
async fn remote_decision(
    State(s): State<AppState>,
    u: User,
    Path(id): Path<Uuid>,
    Json(d): Json<Decision>,
) -> ApiResult {
    let owner = sqlx::query_scalar::<_, Uuid>("SELECT user_id FROM remote_working WHERE id=$1")
        .bind(id)
        .fetch_optional(&s.shared)
        .await?
        .ok_or_else(|| ApiError::not_found("Remote work request not found."))?;
    ensure_review_access(&s.shared, &u, owner).await?;
    if owner == u.id {
        return Err(ApiError::forbidden());
    }
    if !["Approved", "Rejected"].contains(&d.status.as_str()) {
        return Err(ApiError::bad("status must be Approved or Rejected."));
    }
    let mut tx = s.shared.begin().await?;
    let r=sqlx::query("UPDATE remote_working SET status=$2,decided_at=now(),decided_by=$3,decision_comments=$4 WHERE id=$1 AND status='Pending' RETURNING user_id").bind(id).bind(&d.status).bind(u.id).bind(&d.comments).fetch_optional(&mut *tx).await?.ok_or_else(||ApiError::conflict("INVALID_STATE","Only pending remote work requests can be decided."))?;
    notify(
        &mut tx,
        r.get("user_id"),
        "Remote work request update",
        &format!("Your remote work request was {}.", d.status),
    )
    .await?;
    audit(
        &mut tx,
        u.id,
        "remote_working",
        id,
        &d.status,
        None,
        json!({"status":d.status,"comments":d.comments}),
    )
    .await?;
    tx.commit().await?;
    Ok(ok(json!({"id":id,"status":d.status})))
}

async fn reports(State(s): State<AppState>, u: User, Query(q): Query<DateRange>) -> ApiResult {
    let start = q
        .start_date
        .unwrap_or_else(|| Utc::now().date_naive() - Duration::days(7));
    let end = q.end_date.unwrap_or_else(|| Utc::now().date_naive());
    let rows = if is_company_admin(&u.role) {
        sqlx::query("SELECT u.id,u.full_name,COALESCE(SUM(CASE WHEN a.check_out IS NOT NULL THEN EXTRACT(EPOCH FROM(a.check_out-a.check_in))/3600 ELSE 0 END),0)::float8 gross_hours,COUNT(a.id)::int shifts FROM users u LEFT JOIN attendance a ON a.user_id=u.id AND a.check_in >= $1::date AND a.check_in < ($2::date+1) WHERE u.company_id=$3 GROUP BY u.id ORDER BY u.full_name").bind(start).bind(end).bind(u.company_id).fetch_all(&s.shared).await?
    } else if u.role == "Manager" {
        sqlx::query("SELECT u.id,u.full_name,COALESCE(SUM(CASE WHEN a.check_out IS NOT NULL THEN EXTRACT(EPOCH FROM(a.check_out-a.check_in))/3600 ELSE 0 END),0)::float8 gross_hours,COUNT(a.id)::int shifts FROM users u LEFT JOIN attendance a ON a.user_id=u.id AND a.check_in >= $1::date AND a.check_in < ($2::date+1) WHERE u.manager_id=$3 GROUP BY u.id ORDER BY u.full_name").bind(start).bind(end).bind(u.id).fetch_all(&s.shared).await?
    } else {
        sqlx::query("SELECT u.id,u.full_name,COALESCE(SUM(CASE WHEN a.check_out IS NOT NULL THEN EXTRACT(EPOCH FROM(a.check_out-a.check_in))/3600 ELSE 0 END),0)::float8 gross_hours,COUNT(a.id)::int shifts FROM users u LEFT JOIN attendance a ON a.user_id=u.id AND a.check_in >= $1::date AND a.check_in < ($2::date+1) WHERE u.id=$3 GROUP BY u.id").bind(start).bind(end).bind(u.id).fetch_all(&s.shared).await?
    };
    Ok(ok(rows.into_iter().map(|r|json!({"user_id":r.get::<Uuid,_>("id"),"full_name":r.get::<String,_>("full_name"),"gross_hours":r.get::<f64,_>("gross_hours"),"shift_count":r.get::<i32,_>("shifts")})).collect::<Vec<_>>()))
}
async fn audit_logs(State(s): State<AppState>, u: User, Query(q): Query<AuditQuery>) -> ApiResult {
    if !is_company_admin(&u.role) {
        return Err(ApiError::forbidden());
    }
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let rows=sqlx::query("SELECT id,occurred_at,actor_id,entity_name,entity_id,action,old_values,new_values,reason FROM audit_logs WHERE company_id=$3 AND ($1::text IS NULL OR entity_name=$1) ORDER BY occurred_at DESC LIMIT $2").bind(q.entity_name).bind(limit).bind(u.company_id).fetch_all(&s.shared).await?;
    Ok(ok(rows.into_iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"occurred_at":r.get::<DateTime<Utc>,_>("occurred_at"),"actor_id":r.get::<Option<Uuid>,_>("actor_id"),"entity_name":r.get::<String,_>("entity_name"),"entity_id":r.get::<Uuid,_>("entity_id"),"action":r.get::<String,_>("action"),"old_values":r.get::<Option<Value>,_>("old_values"),"new_values":r.get::<Option<Value>,_>("new_values"),"reason":r.get::<Option<String>,_>("reason")})).collect::<Vec<_>>()))
}
#[derive(Deserialize)]
struct AuditQuery {
    entity_name: Option<String>,
    limit: Option<i64>,
}
async fn notifications(State(s): State<AppState>, u: User) -> ApiResult {
    let rows=sqlx::query("SELECT id,title,body,read_at,created_at FROM notifications WHERE user_id=$1 ORDER BY created_at DESC LIMIT 100").bind(u.id).fetch_all(&s.shared).await?;
    Ok(ok(rows.into_iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"title":r.get::<String,_>("title"),"body":r.get::<String,_>("body"),"read_at":r.get::<Option<DateTime<Utc>>,_>("read_at"),"created_at":r.get::<DateTime<Utc>,_>("created_at")})).collect::<Vec<_>>()))
}

async fn approval_queue(State(s): State<AppState>, u: User) -> ApiResult {
    if u.role != "Manager" && !is_company_admin(&u.role) {
        return Err(ApiError::forbidden());
    }
    let scope = if is_company_admin(&u.role) {
        format!(" AND owner.company_id='{}'", u.company_id)
    } else {
        format!(
            " AND owner.manager_id='{}' AND owner.company_id='{}'",
            u.id, u.company_id
        )
    };
    let tq=format!("SELECT t.id,t.user_id,owner.full_name,t.period_start,t.period_end,t.total_net_hours FROM timesheets t JOIN users owner ON owner.id=t.user_id WHERE t.approval_status='Pending'{} ORDER BY t.submitted_at",scope);
    let lq=format!("SELECT lr.id,lr.user_id,owner.full_name,lt.name,lr.start_date,lr.end_date,lr.total_days FROM leave_requests lr JOIN users owner ON owner.id=lr.user_id JOIN leave_types lt ON lt.id=lr.leave_type_id WHERE lr.status='Pending'{} ORDER BY lr.submitted_at",scope);
    let oq=format!("SELECT tr.id,tr.user_id,owner.full_name,tr.request_type,tr.hours,tr.requested_date,tr.reason FROM toil_requests tr JOIN users owner ON owner.id=tr.user_id WHERE tr.status='Pending'{} ORDER BY tr.submitted_at",scope);
    let rq=format!("SELECT rw.id,rw.user_id,owner.full_name,rw.start_date,rw.end_date,rw.location,rw.arrangement FROM remote_working rw JOIN users owner ON owner.id=rw.user_id WHERE rw.status='Pending'{} ORDER BY rw.submitted_at",scope);
    let mut times = Vec::new();
    let mut leaves = Vec::new();
    let mut toils = Vec::new();
    let mut remotes = Vec::new();
    if is_company_admin(&u.role) {
        for r in sqlx::query(&tq).fetch_all(&s.shared).await? {
            times.push(json!({"id":r.get::<Uuid,_>("id"),"user_id":r.get::<Uuid,_>("user_id"),"staff":r.get::<String,_>("full_name"),"period_start":r.get::<NaiveDate,_>("period_start"),"period_end":r.get::<NaiveDate,_>("period_end"),"hours":r.get::<f64,_>("total_net_hours")}))
        }
        for r in sqlx::query(&lq).fetch_all(&s.shared).await? {
            leaves.push(json!({"id":r.get::<Uuid,_>("id"),"user_id":r.get::<Uuid,_>("user_id"),"staff":r.get::<String,_>("full_name"),"leave_type":r.get::<String,_>("name"),"start_date":r.get::<NaiveDate,_>("start_date"),"end_date":r.get::<NaiveDate,_>("end_date"),"days":r.get::<f64,_>("total_days")}))
        }
        for r in sqlx::query(&oq).fetch_all(&s.shared).await? {
            toils.push(json!({"id":r.get::<Uuid,_>("id"),"user_id":r.get::<Uuid,_>("user_id"),"staff":r.get::<String,_>("full_name"),"request_type":r.get::<String,_>("request_type"),"hours":r.get::<f64,_>("hours"),"requested_date":r.get::<NaiveDate,_>("requested_date"),"reason":r.get::<String,_>("reason")}))
        }
        for r in sqlx::query(&rq).fetch_all(&s.shared).await? {
            remotes.push(json!({"id":r.get::<Uuid,_>("id"),"user_id":r.get::<Uuid,_>("user_id"),"staff":r.get::<String,_>("full_name"),"start_date":r.get::<NaiveDate,_>("start_date"),"end_date":r.get::<NaiveDate,_>("end_date"),"location":r.get::<String,_>("location"),"arrangement":r.get::<String,_>("arrangement")}))
        }
    } else {
        for r in sqlx::query(&tq).bind(u.id).fetch_all(&s.shared).await? {
            times.push(json!({"id":r.get::<Uuid,_>("id"),"user_id":r.get::<Uuid,_>("user_id"),"staff":r.get::<String,_>("full_name"),"period_start":r.get::<NaiveDate,_>("period_start"),"period_end":r.get::<NaiveDate,_>("period_end"),"hours":r.get::<f64,_>("total_net_hours")}))
        }
        for r in sqlx::query(&lq).bind(u.id).fetch_all(&s.shared).await? {
            leaves.push(json!({"id":r.get::<Uuid,_>("id"),"user_id":r.get::<Uuid,_>("user_id"),"staff":r.get::<String,_>("full_name"),"leave_type":r.get::<String,_>("name"),"start_date":r.get::<NaiveDate,_>("start_date"),"end_date":r.get::<NaiveDate,_>("end_date"),"days":r.get::<f64,_>("total_days")}))
        }
        for r in sqlx::query(&oq).bind(u.id).fetch_all(&s.shared).await? {
            toils.push(json!({"id":r.get::<Uuid,_>("id"),"user_id":r.get::<Uuid,_>("user_id"),"staff":r.get::<String,_>("full_name"),"request_type":r.get::<String,_>("request_type"),"hours":r.get::<f64,_>("hours"),"requested_date":r.get::<NaiveDate,_>("requested_date"),"reason":r.get::<String,_>("reason")}))
        }
        for r in sqlx::query(&rq).bind(u.id).fetch_all(&s.shared).await? {
            remotes.push(json!({"id":r.get::<Uuid,_>("id"),"user_id":r.get::<Uuid,_>("user_id"),"staff":r.get::<String,_>("full_name"),"start_date":r.get::<NaiveDate,_>("start_date"),"end_date":r.get::<NaiveDate,_>("end_date"),"location":r.get::<String,_>("location"),"arrangement":r.get::<String,_>("arrangement")}))
        }
    }
    Ok(ok(
        json!({"timesheets":times,"leave_requests":leaves,"toil_requests":toils,"remote_work_requests":remotes}),
    ))
}

#[derive(Deserialize)]
struct ProfilePatch {
    full_name: Option<String>,
    job_title: Option<String>,
    department: Option<String>,
    phone: Option<String>,
    timezone: Option<String>,
}
async fn update_profile(
    State(s): State<AppState>,
    u: User,
    Json(p): Json<ProfilePatch>,
) -> ApiResult {
    if p.full_name.as_deref().is_some_and(|x| x.trim().is_empty()) {
        return Err(ApiError::bad("full_name cannot be blank."));
    }
    let r=sqlx::query("UPDATE users SET full_name=COALESCE($2,full_name),job_title=COALESCE($3,job_title),department=COALESCE($4,department),phone=COALESCE($5,phone),timezone=COALESCE($6,timezone),updated_at=now() WHERE id=$1 RETURNING id,email,full_name,job_title,department,phone,timezone").bind(u.id).bind(p.full_name).bind(p.job_title).bind(p.department).bind(p.phone).bind(p.timezone).fetch_one(&s.shared).await?;
    Ok(ok(
        json!({"id":r.get::<Uuid,_>("id"),"email":r.get::<String,_>("email"),"full_name":r.get::<String,_>("full_name"),"job_title":r.get::<String,_>("job_title"),"department":r.get::<String,_>("department"),"phone":r.get::<Option<String>,_>("phone"),"timezone":r.get::<String,_>("timezone")}),
    ))
}

#[derive(Deserialize)]
struct Correction {
    check_in: Option<DateTime<Utc>>,
    check_out: Option<DateTime<Utc>>,
    reason: String,
}
async fn attendance_correction(
    State(s): State<AppState>,
    u: User,
    Path(id): Path<Uuid>,
    Json(c): Json<Correction>,
) -> ApiResult {
    if !is_company_admin(&u.role) {
        return Err(ApiError::forbidden());
    }
    if c.reason.trim().is_empty() {
        return Err(ApiError::bad("A correction reason is required."));
    }
    let mut tx = s.shared.begin().await?;
    let old = sqlx::query(
        "SELECT user_id,company_id,check_in,check_out FROM attendance WHERE id=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| ApiError::not_found("Attendance record not found."))?;
    if old.get::<Uuid, _>("company_id") != u.company_id {
        return Err(ApiError::not_found("Attendance record not found."));
    }
    let old_json = json!({"check_in":old.get::<DateTime<Utc>,_>("check_in"),"check_out":old.get::<Option<DateTime<Utc>>,_>("check_out")});
    let r=sqlx::query("UPDATE attendance SET check_in=COALESCE($2,check_in),check_out=COALESCE($3,check_out),correction_reason=$4 WHERE id=$1 RETURNING check_in,check_out").bind(id).bind(c.check_in).bind(c.check_out).bind(&c.reason).fetch_one(&mut *tx).await?;
    let new_json = json!({"check_in":r.get::<DateTime<Utc>,_>("check_in"),"check_out":r.get::<Option<DateTime<Utc>>,_>("check_out")});
    sqlx::query("INSERT INTO audit_logs(company_id,actor_id,entity_name,entity_id,action,old_values,new_values,reason) VALUES($1,$2,'attendance',$3,'Correction',$4,$5,$6)").bind(u.company_id).bind(u.id).bind(id).bind(old_json).bind(new_json.clone()).bind(&c.reason).execute(&mut *tx).await?;
    notify(
        &mut tx,
        old.get("user_id"),
        "Attendance record corrected",
        &format!(
            "An administrator corrected an attendance record: {}",
            c.reason
        ),
    )
    .await?;
    tx.commit().await?;
    Ok(ok(
        json!({"id":id,"attendance":new_json,"corrected_by":u.id,"reason":c.reason}),
    ))
}

#[derive(Deserialize)]
struct AttachmentMeta {
    file_name: String,
    content_type: String,
    object_key: String,
}
async fn add_leave_attachment(
    State(s): State<AppState>,
    u: User,
    Path(id): Path<Uuid>,
    Json(a): Json<AttachmentMeta>,
) -> ApiResult {
    if a.file_name.trim().is_empty() || a.object_key.trim().is_empty() {
        return Err(ApiError::bad("file_name and object_key are required."));
    }
    let owner = sqlx::query("SELECT user_id,company_id FROM leave_requests WHERE id=$1")
        .bind(id)
        .fetch_optional(&s.shared)
        .await?
        .ok_or_else(|| ApiError::not_found("Leave request not found."))?;
    if owner.get::<Uuid, _>("company_id") != u.company_id
        || (owner.get::<Uuid, _>("user_id") != u.id && !is_company_admin(&u.role))
    {
        return Err(ApiError::forbidden());
    }
    let r=sqlx::query("INSERT INTO leave_attachments(company_id,leave_request_id,uploaded_by,object_key,file_name,content_type) VALUES($1,$2,$3,$4,$5,$6) RETURNING id,created_at").bind(u.company_id).bind(id).bind(u.id).bind(a.object_key).bind(a.file_name).bind(a.content_type).fetch_one(&s.shared).await?;
    Ok(ok(
        json!({"id":r.get::<Uuid,_>("id"),"created_at":r.get::<DateTime<Utc>,_>("created_at"),"storage":"external-object-reference"}),
    ))
}

async fn ensure_review_access(db: &PgPool, actor: &User, owner: Uuid) -> Result<(), ApiError> {
    if is_company_admin(&actor.role) {
        let same_company: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE id=$1 AND company_id=$2)")
                .bind(owner)
                .bind(actor.company_id)
                .fetch_one(db)
                .await?;
        return if same_company {
            Ok(())
        } else {
            Err(ApiError::forbidden())
        };
    }
    if actor.role != "Manager" {
        return Err(ApiError::forbidden());
    }
    let found: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM users WHERE id=$1 AND manager_id=$2 AND company_id=$3)",
    )
    .bind(owner)
    .bind(actor.id)
    .bind(actor.company_id)
    .fetch_one(db)
    .await?;
    if !found {
        Err(ApiError::forbidden())
    } else {
        Ok(())
    }
}
async fn setting_f64(
    db: &PgPool,
    company_id: Uuid,
    key: &str,
    default: f64,
) -> Result<f64, ApiError> {
    let v = sqlx::query_scalar::<_, Value>(
        "SELECT setting_value FROM company_settings WHERE company_id=$1 AND setting_key=$2",
    )
    .bind(company_id)
    .bind(key)
    .fetch_optional(db)
    .await?;
    Ok(v.and_then(|x| x.as_f64()).unwrap_or(default))
}
async fn notify(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    user: Uuid,
    title: &str,
    body: &str,
) -> Result<(), ApiError> {
    sqlx::query("INSERT INTO notifications(company_id,user_id,title,body) SELECT company_id,$1,$2,$3 FROM users WHERE id=$1")
        .bind(user)
        .bind(title)
        .bind(body)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
async fn audit(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    actor: Uuid,
    entity: &str,
    id: Uuid,
    action: &str,
    old: Option<Value>,
    new: Value,
) -> Result<(), ApiError> {
    sqlx::query("INSERT INTO audit_logs(company_id,actor_id,entity_name,entity_id,action,old_values,new_values) SELECT company_id,$1,$2,$3,$4,$5,$6 FROM users WHERE id=$1").bind(actor).bind(entity).bind(id).bind(action).bind(old).bind(new).execute(&mut **tx).await?;
    Ok(())
}

#[derive(Deserialize)]
struct CompanySignup {
    company_name: String,
    full_name: String,
    email: String,
    password: String,
}
async fn company_signup(State(s): State<AppState>, Json(body): Json<CompanySignup>) -> ApiResult {
    let company_name = body.company_name.trim();
    let full_name = body.full_name.trim();
    let email = normalize_email(&body.email);
    if company_name.len() < 2
        || full_name.is_empty()
        || !email.contains('@')
        || body.password.len() < 10
    {
        return Err(ApiError::bad(
            "Enter a company name, full name, valid email, and password of at least 10 characters.",
        ));
    }
    // global email uniqueness (D1)
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM login_directory WHERE email_normalized=$1)")
        .bind(&email).fetch_one(&s.control).await.unwrap_or(false);
    if exists { return Err(ApiError::conflict("EMAIL_IN_USE","An account with this email already exists.")); }
    let slug_base: String = company_name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let slug = format!(
        "{}-{}",
        slug_base
            .split('-')
            .filter(|x| !x.is_empty())
            .collect::<Vec<_>>()
            .join("-"),
        &Uuid::new_v4().simple().to_string()[..8]
    );
    let pw = hash(body.password, DEFAULT_COST).map_err(|e| ApiError::Internal(e.to_string()))?;
    let role: Uuid = sqlx::query_scalar("SELECT id FROM roles WHERE name='CompanyAdmin'")
        .fetch_one(&s.shared)
        .await?;
    let mut tx = s.shared.begin().await?;
    let company: Uuid = sqlx::query_scalar("INSERT INTO companies(name,slug,subscription_status,trial_ends_at) VALUES($1,$2,'trialing',now()+interval '14 days') RETURNING id")
        .bind(company_name).bind(slug).fetch_one(&mut *tx).await?;
    let admin: Uuid = sqlx::query_scalar("INSERT INTO users(company_id,role_id,email,password_hash,full_name,job_title) VALUES($1,$2,$3,$4,$5,'Company administrator') RETURNING id")
        .bind(company).bind(role).bind(&email).bind(pw).bind(full_name).fetch_one(&mut *tx).await?;
    sqlx::query("INSERT INTO subscriptions(company_id,seat_count,status,trial_ends_at) VALUES($1,5,'trialing',now()+interval '14 days')")
        .bind(company).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO company_settings(company_id,setting_key,setting_value,description) SELECT $1,setting_key,setting_value,description FROM company_settings WHERE company_id=(SELECT id FROM companies WHERE slug='daylight-demo') ON CONFLICT DO NOTHING")
        .bind(company).execute(&mut *tx).await?;
    tx.commit().await?;
    let _ = sqlx::query("INSERT INTO tenant_db_configs(company_id,status) VALUES($1,'shared') ON CONFLICT(company_id) DO NOTHING").bind(company).execute(&s.control).await;
    upsert_login_directory(&s.control, &email, company, admin, false).await?;
    Ok(ok(
        json!({"company_id":company,"admin_user_id":admin,"trial_ends_at":Utc::now()+Duration::days(14),"status":"trialing","seat_count":5}),
    ))
}

#[derive(Deserialize)]
struct LicenseIssue {
    seat_limit: i32,
    valid_days: Option<i64>,
}
async fn issue_license(
    State(s): State<AppState>,
    actor: User,
    Json(body): Json<LicenseIssue>,
) -> ApiResult {
    if actor.role != "PlatformOwner" {
        return Err(ApiError::forbidden());
    }
    if !(1..=100_000).contains(&body.seat_limit) {
        return Err(ApiError::bad("seat_limit must be between 1 and 100000."));
    }
    let key = format!("DL-{}", Uuid::new_v4().simple().to_string().to_uppercase());
    let expires = body
        .valid_days
        .filter(|d| *d > 0)
        .map(|days| Utc::now() + Duration::days(days));
    sqlx::query("INSERT INTO company_licenses(license_hash,seat_limit,expires_at,issued_by) VALUES(encode(digest($1,'sha256'),'hex'),$2,$3,$4)")
        .bind(&key).bind(body.seat_limit).bind(expires).bind(actor.id).execute(&s.shared).await?;
    Ok(ok(
        json!({"license_key":key,"seat_limit":body.seat_limit,"expires_at":expires}),
    ))
}
#[derive(Deserialize)]
struct LicenseRedeem {
    license_key: String,
}
async fn redeem_license(
    State(s): State<AppState>,
    actor: User,
    Json(body): Json<LicenseRedeem>,
) -> ApiResult {
    if !is_company_admin(&actor.role) {
        return Err(ApiError::forbidden());
    }
    let mut tx = s.shared.begin().await?;
    let row = sqlx::query("UPDATE company_licenses SET activated_company_id=$2,activated_at=COALESCE(activated_at,now()) WHERE license_hash=encode(digest($1,'sha256'),'hex') AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>now()) AND (activated_company_id IS NULL OR activated_company_id=$2) RETURNING seat_limit,expires_at")
        .bind(body.license_key.trim()).bind(actor.company_id).fetch_optional(&mut *tx).await?.ok_or_else(||ApiError::not_found("License was not found, has expired, or is already assigned to another company."))?;
    let seats: i32 = row.get("seat_limit");
    sqlx::query("UPDATE companies SET subscription_status='licensed',updated_at=now() WHERE id=$1")
        .bind(actor.company_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO subscriptions(company_id,seat_count,status) VALUES($1,$2,'active') ON CONFLICT(company_id) DO UPDATE SET seat_count=EXCLUDED.seat_count,status='active',provider_subscription_id=NULL,updated_at=now()")
        .bind(actor.company_id).bind(seats).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(ok(
        json!({"status":"licensed","seat_limit":seats,"expires_at":row.get::<Option<DateTime<Utc>>,_>("expires_at")}),
    ))
}

async fn create_checkout(State(s): State<AppState>, actor: User) -> ApiResult {
    if !is_company_admin(&actor.role) {
        return Err(ApiError::forbidden());
    }
    let secret = env::var("STRIPE_SECRET_KEY").map_err(|_| {
        ApiError::Internal(
            "Stripe billing is not configured. Set STRIPE_SECRET_KEY and STRIPE_PRICE_ID.".into(),
        )
    })?;
    let price = env::var("STRIPE_PRICE_ID").map_err(|_| {
        ApiError::Internal(
            "Stripe billing is not configured. Set STRIPE_SECRET_KEY and STRIPE_PRICE_ID.".into(),
        )
    })?;
    let email: String = sqlx::query_scalar("SELECT email FROM users WHERE id=$1 AND company_id=$2")
        .bind(actor.id)
        .bind(actor.company_id)
        .fetch_one(&s.shared)
        .await?;
    let seats: i32 = sqlx::query_scalar("SELECT COUNT(*)::int FROM users WHERE company_id=$1 AND role_id<>(SELECT id FROM roles WHERE name='PlatformOwner')").bind(actor.company_id).fetch_one(&s.shared).await?;
    let response = reqwest::Client::new()
        .post("https://api.stripe.com/v1/checkout/sessions")
        .basic_auth(secret, Some(""))
        .form(&[
            ("mode", "subscription".to_string()),
            (
                "success_url",
                "https://localhost/billing/success?session_id={CHECKOUT_SESSION_ID}".to_string(),
            ),
            ("cancel_url", "https://localhost/billing/cancel".to_string()),
            ("client_reference_id", actor.company_id.to_string()),
            ("customer_email", email),
            ("line_items[0][price]", price.clone()),
            ("line_items[0][quantity]", seats.max(1).to_string()),
            ("subscription_data[trial_period_days]", "14".to_string()),
        ])
        .send()
        .await
        .map_err(|e| ApiError::Internal(format!("Stripe request failed: {e}")))?;
    let status = response.status();
    let data: Value = response
        .json()
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    if !status.is_success() {
        return Err(ApiError::bad(
            data["error"]["message"]
                .as_str()
                .unwrap_or("Stripe could not create the checkout session."),
        ));
    }
    let url = data["url"].as_str().ok_or_else(|| {
        ApiError::Internal("Stripe response did not contain a checkout URL.".into())
    })?;
    let sid = data["id"].as_str().unwrap_or_default();
    sqlx::query("UPDATE subscriptions SET seat_count=$2,provider_price_id=$3,updated_at=now() WHERE company_id=$1")
        .bind(actor.company_id).bind(seats.max(1)).bind(&price).execute(&s.shared).await?;
    Ok(ok(json!({"url":url,"session_id":sid})))
}

async fn stripe_webhook(State(s): State<AppState>, headers: HeaderMap, body: Bytes) -> ApiResult {
    let secret = env::var("STRIPE_WEBHOOK_SECRET")
        .map_err(|_| ApiError::Internal("Stripe webhook is not configured.".into()))?;
    let signature = headers
        .get("stripe-signature")
        .and_then(|x| x.to_str().ok())
        .ok_or_else(ApiError::unauthorized)?;
    let mut timestamp = "";
    let mut signatures = Vec::new();
    for part in signature.split(',') {
        if let Some(v) = part.strip_prefix("t=") {
            timestamp = v;
        }
        if let Some(v) = part.strip_prefix("v1=") {
            signatures.push(v);
        }
    }
    let signed = format!(
        "{}.{}",
        timestamp,
        std::str::from_utf8(&body).map_err(|_| ApiError::bad("Invalid webhook body."))?
    );
    let valid = signatures.iter().any(|value| {
        let Ok(bytes) = hex::decode(value) else {
            return false;
        };
        let Ok(mut mac) = <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes()) else {
            return false;
        };
        mac.update(signed.as_bytes());
        mac.verify_slice(&bytes).is_ok()
    });
    if !valid {
        return Err(ApiError::unauthorized());
    }
    let event: Value =
        serde_json::from_slice(&body).map_err(|_| ApiError::bad("Invalid Stripe event JSON."))?;
    let event_id = event["id"]
        .as_str()
        .ok_or_else(|| ApiError::bad("Stripe event ID is missing."))?;
    let event_type = event["type"].as_str().unwrap_or_default();
    let object = &event["data"]["object"];
    let mut tx = s.shared.begin().await?;
    let inserted = sqlx::query(
        "INSERT INTO stripe_events(event_id) VALUES($1) ON CONFLICT DO NOTHING RETURNING event_id",
    )
    .bind(event_id)
    .fetch_optional(&mut *tx)
    .await?;
    if inserted.is_none() {
        tx.commit().await?;
        return Ok(ok(json!({"received":true,"duplicate":true})));
    }
    if event_type == "checkout.session.completed" {
        if let (Some(cid), Some(sid), Some(customer)) = (
            object["client_reference_id"].as_str(),
            object["subscription"].as_str(),
            object["customer"].as_str(),
        ) {
            let company = Uuid::parse_str(cid)
                .map_err(|_| ApiError::bad("Invalid company reference in checkout."))?;
            sqlx::query("UPDATE subscriptions SET provider_customer_id=$2,provider_subscription_id=$3,status='active',updated_at=now() WHERE company_id=$1").bind(company).bind(customer).bind(sid).execute(&mut *tx).await?;
            sqlx::query(
                "UPDATE companies SET subscription_status='active',updated_at=now() WHERE id=$1",
            )
            .bind(company)
            .execute(&mut *tx)
            .await?;
        }
    } else if event_type.starts_with("customer.subscription.") {
        if let (Some(sid), Some(status)) = (object["id"].as_str(), object["status"].as_str()) {
            let mapped = match status {
                "active" | "trialing" | "past_due" | "canceled" => status,
                _ => "incomplete",
            };
            sqlx::query("UPDATE subscriptions SET status=$2,current_period_end=to_timestamp(NULLIF($3,'')::bigint),updated_at=now() WHERE provider_subscription_id=$1").bind(sid).bind(mapped).bind(object["current_period_end"].as_i64().map(|x|x.to_string()).unwrap_or_default()).execute(&mut *tx).await?;
            sqlx::query("UPDATE companies SET subscription_status=$2,updated_at=now() WHERE id=(SELECT company_id FROM subscriptions WHERE provider_subscription_id=$1)").bind(sid).bind(mapped).execute(&mut *tx).await?;
        }
    }
    tx.commit().await?;
    Ok(ok(json!({"received":true})))
}

#[derive(Deserialize)]
struct NewMember {
    full_name: String,
    email: String,
    password: String,
    role: Option<String>,
    manager_id: Option<Uuid>,
}
async fn company_members(State(s): State<AppState>, actor: User) -> ApiResult {
    if !is_company_admin(&actor.role) && actor.role != "Manager" {
        return Err(ApiError::forbidden());
    }
    let rows = if is_company_admin(&actor.role) {
        sqlx::query("SELECT u.id,u.full_name,u.email,r.name AS role,u.manager_id FROM users u JOIN roles r ON r.id=u.role_id WHERE u.company_id=$1 AND r.name<>'PlatformOwner' ORDER BY u.full_name").bind(actor.company_id).fetch_all(&s.shared).await?
    } else {
        sqlx::query("SELECT u.id,u.full_name,u.email,r.name AS role,u.manager_id FROM users u JOIN roles r ON r.id=u.role_id WHERE u.company_id=$1 AND u.manager_id=$2 ORDER BY u.full_name").bind(actor.company_id).bind(actor.id).fetch_all(&s.shared).await?
    };
    Ok(ok(rows.into_iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"full_name":r.get::<String,_>("full_name"),"email":r.get::<String,_>("email"),"role":r.get::<String,_>("role"),"manager_id":r.get::<Option<Uuid>,_>("manager_id")})).collect::<Vec<_>>()))
}
async fn add_company_member(
    State(s): State<AppState>,
    actor: User,
    Json(body): Json<NewMember>,
) -> ApiResult {
    if !is_company_admin(&actor.role) {
        return Err(ApiError::forbidden());
    }
    let role_name = body.role.as_deref().unwrap_or("Staff");
    let email = normalize_email(&body.email);
    if !matches!(role_name, "Staff" | "Manager")
        || body.full_name.trim().is_empty()
        || !email.contains('@')
        || body.password.len() < 10
    {
        return Err(ApiError::bad("Provide a name, valid email, password of at least 10 characters, and role Staff or Manager."));
    }
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM login_directory WHERE email_normalized=$1)")
        .bind(&email).fetch_one(&s.control).await.unwrap_or(false);
    if exists { return Err(ApiError::conflict("EMAIL_IN_USE","An account with this email already exists.")); }
    if let Some(manager) = body.manager_id {
        let valid: bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE id=$1 AND company_id=$2 AND role_id=(SELECT id FROM roles WHERE name='Manager'))").bind(manager).bind(actor.company_id).fetch_one(&s.shared).await?;
        if !valid {
            return Err(ApiError::bad(
                "manager_id must identify a manager in this company.",
            ));
        }
    }
    let limit: i32=sqlx::query_scalar("SELECT COALESCE((SELECT seat_limit FROM company_licenses WHERE activated_company_id=$1 AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>now())),(SELECT seat_count FROM subscriptions WHERE company_id=$1),5)").bind(actor.company_id).fetch_one(&s.shared).await?;
    let used: i32=sqlx::query_scalar("SELECT COUNT(*)::int FROM users WHERE company_id=$1 AND role_id<>(SELECT id FROM roles WHERE name='PlatformOwner')").bind(actor.company_id).fetch_one(&s.shared).await?;
    if used >= limit {
        return Err(ApiError::conflict(
            "SEAT_LIMIT_REACHED",
            "This company has reached its current seat limit.",
        ));
    }
    let role: Uuid = sqlx::query_scalar("SELECT id FROM roles WHERE name=$1")
        .bind(role_name)
        .fetch_one(&s.shared)
        .await?;
    let pw = hash(body.password, DEFAULT_COST).map_err(|e| ApiError::Internal(e.to_string()))?;
    let id: Uuid=sqlx::query_scalar("INSERT INTO users(company_id,role_id,manager_id,email,password_hash,full_name) VALUES($1,$2,$3,$4,$5,$6) RETURNING id").bind(actor.company_id).bind(role).bind(body.manager_id).bind(&email).bind(pw).bind(body.full_name.trim()).fetch_one(&s.shared).await?;
    upsert_login_directory(&s.control, &email, actor.company_id, id, false).await?;
    Ok(ok(
        json!({"id":id,"full_name":body.full_name,"email":email,"role":role_name,"manager_id":body.manager_id}),
    ))
}
async fn company_summary(State(s): State<AppState>, actor: User) -> ApiResult {
    if !is_company_admin(&actor.role) {
        return Err(ApiError::forbidden());
    }
    let r=sqlx::query("SELECT c.id,c.name,c.subscription_status,c.trial_ends_at,COALESCE(s.seat_count,(SELECT l.seat_limit FROM company_licenses l WHERE l.activated_company_id=c.id AND l.revoked_at IS NULL AND (l.expires_at IS NULL OR l.expires_at>now()) LIMIT 1),5) AS seat_limit,(SELECT COUNT(*)::int FROM users u WHERE u.company_id=c.id AND u.role_id<>(SELECT id FROM roles WHERE name='PlatformOwner')) AS seats_used FROM companies c LEFT JOIN subscriptions s ON s.company_id=c.id WHERE c.id=$1")
        .bind(actor.company_id).fetch_one(&s.shared).await?;
    Ok(ok(
        json!({"id":r.get::<Uuid,_>("id"),"name":r.get::<String,_>("name"),"subscription_status":r.get::<String,_>("subscription_status"),"trial_ends_at":r.get::<Option<DateTime<Utc>>,_>("trial_ends_at"),"seat_limit":r.get::<i32,_>("seat_limit"),"seats_used":r.get::<i32,_>("seats_used")}),
    ))
}
async fn platform_companies(State(s): State<AppState>, actor: User) -> ApiResult {
    if actor.role != "PlatformOwner" {
        return Err(ApiError::forbidden());
    }
    let rows=sqlx::query("SELECT c.id,c.name,c.slug,c.status,c.subscription_status,c.trial_ends_at,c.created_at,(SELECT COUNT(*)::int FROM users u WHERE u.company_id=c.id AND u.role_id<>(SELECT id FROM roles WHERE name='PlatformOwner')) AS seats_used FROM companies c ORDER BY c.created_at DESC")
        .fetch_all(&s.shared).await?;
    Ok(ok(rows.into_iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"name":r.get::<String,_>("name"),"slug":r.get::<String,_>("slug"),"status":r.get::<String,_>("status"),"subscription_status":r.get::<String,_>("subscription_status"),"trial_ends_at":r.get::<Option<DateTime<Utc>>,_>("trial_ends_at"),"created_at":r.get::<DateTime<Utc>,_>("created_at"),"seats_used":r.get::<i32,_>("seats_used")})).collect::<Vec<_>>()))
}

#[derive(Deserialize)]
struct TenantDbRequest {
    database_url: String,
}
async fn get_company_database(State(s): State<AppState>, actor: User) -> ApiResult {
    if !is_company_admin(&actor.role) {
        return Err(ApiError::forbidden());
    }
    let row = sqlx::query("SELECT status,engine,display_host,display_database,display_username,last_tested_at,last_provisioned_at,last_migrated_at,cutover_at,last_error,updated_at FROM tenant_db_configs WHERE company_id=$1")
        .bind(actor.company_id).fetch_optional(&s.control).await?;
    if let Some(r) = row {
        Ok(ok(json!({
            "company_id": actor.company_id,
            "mode": r.get::<String,_>("status"),
            "engine": r.get::<String,_>("engine"),
            "host": r.get::<Option<String>,_>("display_host"),
            "database": r.get::<Option<String>,_>("display_database"),
            "username": r.get::<Option<String>,_>("display_username"),
            "last_tested_at": r.get::<Option<DateTime<Utc>>,_>("last_tested_at"),
            "last_provisioned_at": r.get::<Option<DateTime<Utc>>,_>("last_provisioned_at"),
            "last_migrated_at": r.get::<Option<DateTime<Utc>>,_>("last_migrated_at"),
            "cutover_at": r.get::<Option<DateTime<Utc>>,_>("cutover_at"),
            "last_error": r.get::<Option<String>,_>("last_error"),
            "updated_at": r.get::<DateTime<Utc>,_>("updated_at"),
            "external_supported": true,
            "note": "External tenant DB is optional (Postgres only). Provision/migrate/cutover flow is not yet enabled in this build; companies remain on shared DB."
        })))
    } else {
        Ok(ok(json!({"company_id":actor.company_id,"mode":"shared","engine":"postgres","external_supported":true,"note":"No external database configured."})))
    }
}
async fn test_company_database(State(s): State<AppState>, actor: User, Json(body): Json<TenantDbRequest>) -> ApiResult {
    if !is_company_admin(&actor.role) { return Err(ApiError::forbidden()); }
    let url = body.database_url.trim();
    if !(url.starts_with("postgres://") || url.starts_with("postgresql://")) {
        return Err(ApiError::bad("Only Postgres database URLs are supported (postgres:// or postgresql://)."));
    }
    let pool = PgPoolOptions::new().max_connections(1).acquire_timeout(StdDuration::from_secs(5)).connect(url).await
        .map_err(|e| ApiError::bad(format!("Could not connect to database: {}", e.to_string().chars().take(120).collect::<String>())))?;
    let _ok: i32 = sqlx::query_scalar("SELECT 1").fetch_one(&pool).await.map_err(|_| ApiError::bad("Connected, but test query failed."))?;
    let _ = sqlx::query("UPDATE tenant_db_configs SET last_tested_at=now(), last_error=NULL, updated_at=now() WHERE company_id=$1").bind(actor.company_id).execute(&s.control).await;
    Ok(ok(json!({"ok":true,"message":"Connection successful."})))
}
async fn save_company_database(State(s): State<AppState>, actor: User, Json(body): Json<TenantDbRequest>) -> ApiResult {
    if !is_company_admin(&actor.role) { return Err(ApiError::forbidden()); }
    let url = body.database_url.trim();
    if !(url.starts_with("postgres://") || url.starts_with("postgresql://")) {
        return Err(ApiError::bad("Only Postgres database URLs are supported."));
    }
    // basic connectivity check before saving
    let pool = PgPoolOptions::new().max_connections(1).acquire_timeout(StdDuration::from_secs(5)).connect(url).await
        .map_err(|e| ApiError::bad(format!("Could not connect to database: {}", e.to_string().chars().take(120).collect::<String>())))?;
    let _ok: i32 = sqlx::query_scalar("SELECT 1").fetch_one(&pool).await.map_err(|_| ApiError::bad("Connected, but test query failed."))?;
    let enc = encrypt_url(&s.enc_key, url)?;
    let (host, dbname, usern) = mask_db_url(url);
    sqlx::query("INSERT INTO tenant_db_configs(company_id,engine,status,encrypted_database_url,display_host,display_database,display_username,last_tested_at,last_error,updated_at) VALUES($1,'postgres','pending',$2,$3,$4,$5,now(),NULL,now()) ON CONFLICT(company_id) DO UPDATE SET engine='postgres',status='pending',encrypted_database_url=EXCLUDED.encrypted_database_url,display_host=EXCLUDED.display_host,display_database=EXCLUDED.display_database,display_username=EXCLUDED.display_username,last_tested_at=now(),last_error=NULL,updated_at=now()")
        .bind(actor.company_id).bind(enc).bind(host).bind(dbname).bind(usern).execute(&s.control).await?;
    s.invalidate_tenant_pool(actor.company_id).await;
    Ok(ok(json!({"saved":true,"mode":"pending","message":"Database URL saved (encrypted). Provisioning/migration/cutover is not yet enabled; company remains on shared database."})))
}
async fn delete_company_database(State(s): State<AppState>, actor: User) -> ApiResult {
    if !is_company_admin(&actor.role) { return Err(ApiError::forbidden()); }
    sqlx::query("INSERT INTO tenant_db_configs(company_id,engine,status,encrypted_database_url,display_host,display_database,display_username,last_error,updated_at) VALUES($1,'postgres','shared',NULL,NULL,NULL,NULL,NULL,now()) ON CONFLICT(company_id) DO UPDATE SET status='shared',encrypted_database_url=NULL,display_host=NULL,display_database=NULL,display_username=NULL,last_error=NULL,updated_at=now()")
        .bind(actor.company_id).execute(&s.control).await?;
    s.invalidate_tenant_pool(actor.company_id).await;
    Ok(ok(json!({"removed":true,"mode":"shared","message":"External database configuration removed. Company uses shared database."})))
}

#[derive(Deserialize)]
struct ConsentUpdate {
    opted_in: bool,
}
async fn app_usage_state(State(s): State<AppState>, actor: User) -> ApiResult {
    let opted: bool = sqlx::query_scalar(
        "SELECT COALESCE((SELECT opted_in FROM app_tracking_consents WHERE user_id=$1),false)",
    )
    .bind(actor.id)
    .fetch_one(&s.shared)
    .await?;
    let active: bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM attendance a WHERE a.user_id=$1 AND a.check_out IS NULL AND NOT EXISTS(SELECT 1 FROM breaks b WHERE b.attendance_id=a.id AND b.ended_at IS NULL))").bind(actor.id).fetch_one(&s.shared).await?;
    Ok(ok(
        json!({"opted_in":opted,"on_shift":active,"tracking":opted&&active}),
    ))
}
async fn set_app_usage_consent(
    State(s): State<AppState>,
    actor: User,
    Json(body): Json<ConsentUpdate>,
) -> ApiResult {
    sqlx::query("INSERT INTO app_tracking_consents(user_id,company_id,opted_in) VALUES($1,$2,$3) ON CONFLICT(user_id) DO UPDATE SET opted_in=EXCLUDED.opted_in,updated_at=now()")
        .bind(actor.id).bind(actor.company_id).bind(body.opted_in).execute(&s.shared).await?;
    Ok(ok(json!({"opted_in":body.opted_in})))
}
#[derive(Deserialize)]
struct UsageEvent {
    app_name: String,
    process_name: String,
    started_at: DateTime<Utc>,
    duration_seconds: i32,
}
async fn record_app_usage(
    State(s): State<AppState>,
    actor: User,
    Json(body): Json<UsageEvent>,
) -> ApiResult {
    if body.duration_seconds < 1
        || body.duration_seconds > 60
        || body.app_name.trim().is_empty()
        || body.process_name.trim().is_empty()
        || body.app_name.len() > 120
        || body.process_name.len() > 120
    {
        return Err(ApiError::bad(
            "Usage events require app/process names and a duration from 1 to 60 seconds.",
        ));
    }
    let eligible: bool=sqlx::query_scalar("SELECT COALESCE((SELECT opted_in FROM app_tracking_consents WHERE user_id=$1),false) AND EXISTS(SELECT 1 FROM attendance a WHERE a.user_id=$1 AND a.check_out IS NULL AND NOT EXISTS(SELECT 1 FROM breaks b WHERE b.attendance_id=a.id AND b.ended_at IS NULL))").bind(actor.id).fetch_one(&s.shared).await?;
    if !eligible {
        return Err(ApiError::forbidden());
    }
    sqlx::query("INSERT INTO app_usage_events(company_id,user_id,app_name,process_name,started_at,duration_seconds) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(actor.company_id).bind(actor.id).bind(body.app_name.trim()).bind(body.process_name.trim()).bind(body.started_at).bind(body.duration_seconds).execute(&s.shared).await?;
    Ok(ok(json!({"recorded":true})))
}
#[derive(Deserialize)]
struct UsageQuery {
    user_id: Option<Uuid>,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
}
async fn app_usage_report(
    State(s): State<AppState>,
    actor: User,
    Query(q): Query<UsageQuery>,
) -> ApiResult {
    let owner = q.user_id.unwrap_or(actor.id);
    if owner != actor.id {
        ensure_review_access(&s.shared, &actor, owner).await?;
    }
    let rows=sqlx::query("SELECT id,user_id,app_name,process_name,started_at,duration_seconds FROM app_usage_events WHERE company_id=$1 AND user_id=$2 AND ($3::date IS NULL OR started_at::date >= $3) AND ($4::date IS NULL OR started_at::date <= $4) ORDER BY started_at DESC LIMIT 2000")
        .bind(actor.company_id).bind(owner).bind(q.from).bind(q.to).fetch_all(&s.shared).await?;
    Ok(ok(rows.into_iter().map(|r|json!({"id":r.get::<Uuid,_>("id"),"user_id":r.get::<Uuid,_>("user_id"),"app_name":r.get::<String,_>("app_name"),"process_name":r.get::<String,_>("process_name"),"started_at":r.get::<DateTime<Utc>,_>("started_at"),"duration_seconds":r.get::<i32,_>("duration_seconds")})).collect::<Vec<_>>()))
}

async fn aggregate_and_expire_usage(db: &PgPool) -> Result<(), sqlx::Error> {
    let mut tx = db.begin().await?;
    sqlx::query("INSERT INTO app_usage_daily(company_id,user_id,usage_date,app_name,process_name,duration_seconds) SELECT company_id,user_id,started_at::date,app_name,process_name,SUM(duration_seconds)::bigint FROM app_usage_events WHERE started_at<now()-interval '90 days' GROUP BY company_id,user_id,started_at::date,app_name,process_name ON CONFLICT(company_id,user_id,usage_date,process_name) DO UPDATE SET duration_seconds=app_usage_daily.duration_seconds+EXCLUDED.duration_seconds")
        .execute(&mut *tx).await?;
    sqlx::query("DELETE FROM app_usage_events WHERE started_at<now()-interval '90 days'")
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

async fn seed(shared: &PgPool, control: &PgPool) -> Result<(), ApiError> {
    let db = shared;
    let password = env::var("DEMO_PASSWORD").unwrap_or_else(|_| "DemoPass123!".into());
    let ph = hash(&password, DEFAULT_COST).map_err(|e| ApiError::Internal(e.to_string()))?;
    let manager_role: Uuid = sqlx::query_scalar("SELECT id FROM roles WHERE name='Manager'")
        .fetch_one(db)
        .await?;
    let staff_role: Uuid = sqlx::query_scalar("SELECT id FROM roles WHERE name='Staff'")
        .fetch_one(db)
        .await?;
    let company_admin_role: Uuid =
        sqlx::query_scalar("SELECT id FROM roles WHERE name='CompanyAdmin'")
            .fetch_one(db)
            .await?;
    let owner_role: Uuid = sqlx::query_scalar("SELECT id FROM roles WHERE name='PlatformOwner'")
        .fetch_one(db)
        .await?;
    let demo_company: Uuid =
        sqlx::query_scalar("SELECT id FROM companies WHERE slug='daylight-demo'")
            .fetch_one(db)
            .await?;
    let beta_company: Uuid =
        sqlx::query_scalar("INSERT INTO companies(name,slug,subscription_status,status) VALUES($1,$2,'licensed','active') RETURNING id")
            .bind("HMSG Beta").bind("hmsg-beta").fetch_one(db).await?;
    sqlx::query("INSERT INTO subscriptions(company_id,seat_count,status) VALUES($1,100,'active') ON CONFLICT(company_id) DO UPDATE SET seat_count=EXCLUDED.seat_count,status='active',updated_at=now()")
        .bind(beta_company).execute(db).await?;
    let manager=sqlx::query("INSERT INTO users(company_id,role_id,email,password_hash,full_name,job_title,department,timezone) VALUES($1,$2,'alex.morgan@daylight.example',$3,'Alex Morgan','Team manager','Product & Design','Asia/Dhaka') ON CONFLICT(email) DO UPDATE SET company_id=EXCLUDED.company_id,full_name=EXCLUDED.full_name RETURNING id").bind(demo_company).bind(manager_role).bind(&ph).fetch_one(db).await?.get::<Uuid,_>("id");
    let staff=sqlx::query("INSERT INTO users(company_id,role_id,manager_id,email,password_hash,full_name,job_title,department,phone,timezone) VALUES($1,$2,$3,'jordan.davis@daylight.example',$4,'Jordan Davis','Product designer','Product & Design','+1 (555) 014-8290','Asia/Dhaka') ON CONFLICT(email) DO UPDATE SET company_id=EXCLUDED.company_id,manager_id=EXCLUDED.manager_id,full_name=EXCLUDED.full_name RETURNING id").bind(demo_company).bind(staff_role).bind(manager).bind(&ph).fetch_one(db).await?.get::<Uuid,_>("id");
    sqlx::query("INSERT INTO users(company_id,role_id,email,password_hash,full_name,job_title) VALUES($1,$2,$3,$4,'HMSG Beta Tester','Beta tester') ON CONFLICT(email) DO UPDATE SET company_id=EXCLUDED.company_id,role_id=EXCLUDED.role_id,password_hash=EXCLUDED.password_hash").bind(beta_company).bind(company_admin_role).bind("info@thehmsg.com").bind(&ph).execute(db).await?;
    let admin_password =
        env::var("PLATFORM_OWNER_PASSWORD").unwrap_or_else(|_| "DemoPass123!".into());
    let admin_hash =
        hash(&admin_password, DEFAULT_COST).map_err(|e| ApiError::Internal(e.to_string()))?;
    let admin_email =
        env::var("PLATFORM_OWNER_EMAIL").unwrap_or_else(|_| "owner@daylight.example".into());
    sqlx::query("INSERT INTO users(company_id,role_id,email,password_hash,full_name,job_title) VALUES($1,$2,$3,$4,'Daylight Platform Owner','Platform Owner') ON CONFLICT(email) DO UPDATE SET company_id=EXCLUDED.company_id,role_id=EXCLUDED.role_id,password_hash=EXCLUDED.password_hash")
        .bind(demo_company).bind(owner_role).bind(&admin_email).bind(admin_hash).execute(db).await?;
    let company_admin_hash =
        hash(&password, DEFAULT_COST).map_err(|e| ApiError::Internal(e.to_string()))?;
    let admin_company_user: Uuid = sqlx::query_scalar("INSERT INTO users(company_id,role_id,email,password_hash,full_name,job_title) VALUES($1,$2,'admin@daylight.example',$3,'Daylight Company Admin','Company administrator') ON CONFLICT(email) DO UPDATE SET company_id=EXCLUDED.company_id,role_id=EXCLUDED.role_id,password_hash=EXCLUDED.password_hash RETURNING id")
        .bind(demo_company).bind(company_admin_role).bind(company_admin_hash).fetch_one(db).await?;
    for (name, _role_id, email) in [
        ("Sam Taylor", "Staff", "sam.taylor@daylight.example"),
        ("Riley Chen", "Staff", "riley.chen@daylight.example"),
    ] {
        let _=sqlx::query("INSERT INTO users(company_id,role_id,manager_id,email,password_hash,full_name,job_title,department,timezone) VALUES($1,$2,$3,$4,$5,$6,'Team member','Product & Design','Asia/Dhaka') ON CONFLICT(email) DO NOTHING").bind(demo_company).bind(staff_role).bind(manager).bind(email).bind(&ph).bind(name).execute(db).await?;
    }
    let year = Utc::now().year();
    let types = sqlx::query("SELECT id,name FROM leave_types")
        .fetch_all(db)
        .await?;
    for r in types {
        let id: Uuid = r.get("id");
        let name: String = r.get("name");
        let entitlement = if name == "Annual leave" {
            setting_f64(db, demo_company, "annual_leave_entitlement_days", 25.0).await?
        } else if name == "Carer leave" {
            5.0
        } else {
            10.0
        };
        sqlx::query("INSERT INTO leave_balances(company_id,user_id,leave_type_id,year,entitlement) VALUES($1,$2,$3,$4,$5) ON CONFLICT(user_id,leave_type_id,year) DO NOTHING").bind(demo_company).bind(staff).bind(id).bind(year).bind(entitlement).execute(db).await?;
    }
    let has: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM toil_transactions WHERE user_id=$1)")
            .bind(staff)
            .fetch_one(db)
            .await?;
    if !has {
        sqlx::query("INSERT INTO toil_transactions(company_id,user_id,transaction_type,hours,reason,created_by) VALUES($1,$2,'Earned',8,'Approved additional hours',$2),($1,$2,'Used',-1.5,'Personal appointment',$2)").bind(demo_company).bind(staff).execute(db).await?;
    }
    // sync control routing/directory (best-effort)
    let _ = sqlx::query("INSERT INTO tenant_db_configs(company_id,status) SELECT id,'shared' FROM companies ON CONFLICT(company_id) DO NOTHING").execute(control).await;
    let rows = sqlx::query("SELECT u.id,u.company_id,lower(u.email) as email,(r.name='PlatformOwner') as is_po FROM users u JOIN roles r ON r.id=u.role_id").fetch_all(db).await?;
    for r in rows { let _ = upsert_login_directory(control, r.get::<String,_>("email").as_str(), r.get("company_id"), r.get("id"), r.get::<bool,_>("is_po")).await; }
    tracing::info!(
        demo_staff = "jordan.davis@daylight.example",
        demo_manager = "alex.morgan@daylight.example",
        demo_admin = "admin@daylight.example",
        "seed accounts are ready"
    );
    Ok(())
}

async fn health() -> Json<Value> {
    ok(json!({"status":"ok","service":"daylight-timesheet-api"}))
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(env::var("RUST_LOG").unwrap_or_else(|_| "info".into()))
        .init();
    let database_url = env::var("DATABASE_URL")?;
    let jwt_secret = env::var("JWT_SECRET").unwrap_or_else(|_| "insecure-local-development-secret-change-me".into());
    let enc_key_raw = env::var("TENANT_DB_ENCRYPTION_KEY")
        .map_err(|_| "TENANT_DB_ENCRYPTION_KEY is required (S1: encrypt tenant DB URLs at rest). Set it in .env/compose/deployment secrets.")?;
    if enc_key_raw.trim().is_empty() {
        return Err("TENANT_DB_ENCRYPTION_KEY must not be empty.".into());
    }
    let enc_key = derive_enc_key(&enc_key_raw)?;
    let control = PgPoolOptions::new()
        .max_connections(15)
        .acquire_timeout(StdDuration::from_secs(10))
        .connect(&database_url)
        .await?;
    // Single-DB deployment: both tenant and control-plane tables live in the same DB.
    // TENANT_MIGRATOR covers ./migrations (includes 0003_control.sql with login_directory
    // and tenant_db_configs). CONTROL_MIGRATOR (./migrations_control) is reserved for
    // future multi-DB deployments where the control plane has its own dedicated database.
    TENANT_MIGRATOR.run(&control).await?;
    let shared = control.clone();
    seed(&shared, &control).await?;
    let retention_state_db = shared.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(StdDuration::from_secs(24 * 60 * 60));
        loop {
            interval.tick().await;
            if let Err(error) = aggregate_and_expire_usage(&retention_state_db).await {
                tracing::error!(error=%error, "app usage retention job failed");
            }
        }
    });
    let state = AppState {
        control: control.clone(),
        shared,
        jwt_secret,
        enc_key,
        tenant_pools: Arc::new(RwLock::new(HashMap::new())),
    };
    let app = Router::new()
        .route("/health", get(health))
        .route("/v1/auth/login", post(login))
        .route("/v1/auth/me", get(me))
        .route("/v1/companies/signup", post(company_signup))
        .route(
            "/v1/company/members",
            get(company_members).post(add_company_member),
        )
        .route("/v1/company/summary", get(company_summary))
        .route("/v1/company/database", get(get_company_database).put(save_company_database).delete(delete_company_database))
        .route("/v1/company/database/test", post(test_company_database))
        .route("/v1/platform/companies", get(platform_companies))
        .route("/v1/licenses/issue", post(issue_license))
        .route("/v1/licenses/redeem", post(redeem_license))
        .route("/v1/billing/checkout", post(create_checkout))
        .route("/v1/billing/stripe-webhook", post(stripe_webhook))
        .route("/v1/app-usage/state", get(app_usage_state))
        .route("/v1/app-usage/consent", post(set_app_usage_consent))
        .route("/v1/app-usage/events", post(record_app_usage))
        .route("/v1/app-usage", get(app_usage_report))
        .route("/v1/profile", patch(update_profile))
        .route("/v1/attendance/active", get(active))
        .route("/v1/attendance/check-in", post(check_in))
        .route("/v1/attendance/check-out", post(check_out))
        .route("/v1/attendance/history", get(attendance_history))
        .route("/v1/attendance/breaks/start", post(break_start))
        .route("/v1/attendance/breaks/end", post(break_end))
        .route("/v1/attendance/:id/correction", post(attendance_correction))
        .route("/v1/timesheets", get(timesheets).post(create_timesheet))
        .route("/v1/timesheets/:id/submit", post(submit_timesheet))
        .route("/v1/timesheets/:id/decision", post(timesheet_decision))
        .route("/v1/leave/balances", get(leave_balances))
        .route("/v1/leave/requests", get(list_leave).post(create_leave))
        .route("/v1/leave/requests/:id/cancel", post(cancel_leave))
        .route("/v1/leave/requests/:id/decision", post(leave_decision))
        .route(
            "/v1/leave/requests/:id/attachments",
            post(add_leave_attachment),
        )
        .route("/v1/toil/balance", get(toil_balance))
        .route("/v1/toil/transactions", get(list_toil))
        .route("/v1/toil/requests", post(create_toil_request))
        .route("/v1/toil/requests/:id/decision", post(toil_decision))
        .route("/v1/remote-working", get(remote_list).post(create_remote))
        .route("/v1/remote-working/:id/decision", post(remote_decision))
        .route("/v1/approvals", get(approval_queue))
        .route("/v1/reports/attendance", get(reports))
        .route("/v1/admin/audit-logs", get(audit_logs))
        .route("/v1/notifications", get(notifications))
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(state);
    let addr: SocketAddr = env::var("API_BIND")
        .unwrap_or_else(|_| "0.0.0.0:8000".into())
        .parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr,"API listening");
    axum::serve(listener, app).await?;
    Ok(())
}



