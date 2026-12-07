//! Capa de datos.
//!
//! Garantías de integridad (registro "inviolable y trazable"):
//! - Las checadas nunca se borran ni se modifican: se **anulan** con un motivo y se captura una nueva.
//! - Toda acción relevante se escribe en `audit_log`, una bitácora de solo inserción encadenada con
//!   SHA-256 (cada evento incluye el hash del anterior). `verify_integrity` recalcula la cadena y
//!   cruza cada checada contra su evento de creación/anulación, así que una edición directa al
//!   archivo SQLite queda en evidencia.
//! - Triggers de SQLite bloquean UPDATE/DELETE sobre la bitácora y sobre los datos de las checadas.

use chrono::{DateTime, Duration, Local, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub type Res<T> = Result<T, String>;

pub fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

/// Tipos de checada, en el orden natural del día.
pub const ENTRADA: &str = "entrada";
pub const SALIDA_COMIDA: &str = "salida_comida";
pub const REGRESO_COMIDA: &str = "regreso_comida";
pub const SALIDA: &str = "salida";
pub const KINDS: [&str; 4] = [ENTRADA, SALIDA_COMIDA, REGRESO_COMIDA, SALIDA];

pub const TS_FMT: &str = "%Y-%m-%d %H:%M:%S";
const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";
/// Tolerancia antes de considerar que el reloj del equipo retrocedió.
const CLOCK_TOLERANCE_SECS: i64 = 120;
const SCHEMA_VERSION: i64 = 1;

// ---------- Modelos ----------

#[derive(Serialize, Clone)]
pub struct Worker {
    pub id: i64,
    pub employee_no: String,
    pub name: String,
    pub active: bool,
    pub created_at: String,
    pub consent_at: Option<String>,
    pub terminated_at: Option<String>,
}

#[derive(Serialize, Clone)]
pub struct Punch {
    pub id: i64,
    pub worker_id: i64,
    pub employee_no: String,
    pub name: String,
    pub kind: String,
    pub work_date: String,
    pub ts: String,
    pub manual: bool,
    pub note: Option<String>,
    pub created_at: Option<String>,
    pub created_by: Option<String>,
    pub clock_anomaly: bool,
    pub voided: bool,
    pub void_reason: Option<String>,
    pub voided_by: Option<String>,
    pub voided_at: Option<String>,
}

#[derive(Serialize, Clone)]
pub struct Admin {
    pub id: i64,
    pub username: String,
    pub name: String,
    pub active: bool,
    pub created_at: String,
}

impl Admin {
    pub fn actor(&self) -> String {
        format!("admin:{}", self.username)
    }
}

#[derive(Serialize)]
pub struct AuditEntry {
    pub id: i64,
    pub at: String,
    pub actor: String,
    pub action: String,
    pub entity: String,
    pub entity_id: Option<i64>,
    pub details: String,
    pub hash: String,
}

#[derive(Serialize, Clone)]
pub struct Integrity {
    pub ok: bool,
    pub events: i64,
    pub last_hash: String,
    pub problems: Vec<String>,
    pub checked_at: String,
}

// ---------- Fechas ----------

pub fn utc_now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

pub fn local_now() -> String {
    Local::now().format(TS_FMT).to_string()
}

/// Inicio del día local `date` expresado en UTC (para filtrar la bitácora por fecha local).
fn local_day_start_utc(date: NaiveDate) -> String {
    let naive = date.and_hms_opt(0, 0, 0).unwrap();
    let local = Local
        .from_local_datetime(&naive)
        .earliest()
        .unwrap_or_else(|| Local.from_utc_datetime(&naive));
    local.with_timezone(&Utc).to_rfc3339_opts(SecondsFormat::Secs, true)
}

// ---------- Apertura y esquema ----------

/// Esquema completo. `PRAGMA user_version` guarda la versión para futuras migraciones.
const SCHEMA: &str = "
    CREATE TABLE workers (
        id             INTEGER PRIMARY KEY,
        employee_no    TEXT NOT NULL UNIQUE,
        name           TEXT NOT NULL,
        pin_hash       TEXT NOT NULL,
        active         INTEGER NOT NULL DEFAULT 1,
        created_at     TEXT NOT NULL,
        consent_at     TEXT,
        terminated_at  TEXT
    );
    CREATE TABLE punches (
        id             INTEGER PRIMARY KEY,
        worker_id      INTEGER NOT NULL REFERENCES workers(id),
        kind           TEXT NOT NULL CHECK (kind IN ('entrada','salida_comida','regreso_comida','salida')),
        work_date      TEXT NOT NULL,
        ts             TEXT NOT NULL,
        manual         INTEGER NOT NULL DEFAULT 0,
        note           TEXT,
        created_at     TEXT NOT NULL,
        created_by     TEXT NOT NULL,
        clock_anomaly  INTEGER NOT NULL DEFAULT 0,
        voided         INTEGER NOT NULL DEFAULT 0,
        void_reason    TEXT,
        voided_by      TEXT,
        voided_at      TEXT
    );
    CREATE INDEX idx_punches_worker_date ON punches(worker_id, work_date);
    CREATE INDEX idx_punches_date ON punches(work_date);
    CREATE TABLE settings (
        key    TEXT PRIMARY KEY,
        value  TEXT NOT NULL
    );
    CREATE TABLE admins (
        id          INTEGER PRIMARY KEY,
        username    TEXT NOT NULL UNIQUE COLLATE NOCASE,
        name        TEXT NOT NULL,
        pass_hash   TEXT NOT NULL,
        active      INTEGER NOT NULL DEFAULT 1,
        created_at  TEXT NOT NULL
    );
    CREATE TABLE audit_log (
        id         INTEGER PRIMARY KEY,
        at         TEXT NOT NULL,
        actor      TEXT NOT NULL,
        action     TEXT NOT NULL,
        entity     TEXT NOT NULL,
        entity_id  INTEGER,
        details    TEXT NOT NULL,
        prev_hash  TEXT NOT NULL,
        hash       TEXT NOT NULL
    );
    CREATE INDEX idx_audit_at ON audit_log(at);
    CREATE INDEX idx_audit_entity ON audit_log(entity, entity_id);

    CREATE TRIGGER audit_log_no_update BEFORE UPDATE ON audit_log
        BEGIN SELECT RAISE(ABORT, 'La bitácora es de solo lectura.'); END;
    CREATE TRIGGER audit_log_no_delete BEFORE DELETE ON audit_log
        BEGIN SELECT RAISE(ABORT, 'La bitácora es de solo lectura.'); END;
    CREATE TRIGGER punches_no_delete BEFORE DELETE ON punches
        BEGIN SELECT RAISE(ABORT, 'Las checadas no se borran: se anulan.'); END;
    CREATE TRIGGER punches_immutable
        BEFORE UPDATE OF worker_id, kind, work_date, ts, manual, note, created_at, created_by, clock_anomaly ON punches
        BEGIN SELECT RAISE(ABORT, 'Las checadas no se modifican: anúlala y captura una nueva.'); END;
    CREATE TRIGGER punches_void_once BEFORE UPDATE OF voided, void_reason, voided_by, voided_at ON punches
        WHEN OLD.voided = 1
        BEGIN SELECT RAISE(ABORT, 'La checada ya estaba anulada.'); END;
    CREATE TRIGGER workers_no_delete BEFORE DELETE ON workers
        BEGIN SELECT RAISE(ABORT, 'Los trabajadores no se borran: se dan de baja.'); END;
    CREATE TRIGGER admins_no_delete BEFORE DELETE ON admins
        BEGIN SELECT RAISE(ABORT, 'Los administradores no se borran: se desactivan.'); END;
";

pub fn open(path: &Path) -> Res<Connection> {
    let conn = Connection::open(path).map_err(err)?;
    conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;")
        .map_err(err)?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).map_err(err)?;
    match version {
        0 => init_schema(&conn)?,
        SCHEMA_VERSION => {}
        v => return Err(format!("La base de datos es de una versión no compatible ({v}). Actualiza la aplicación.")),
    }
    Ok(conn)
}

/// Crea la base desde cero con el administrador inicial `admin` / `admin`.
fn init_schema(conn: &Connection) -> Res<()> {
    let tx = conn.unchecked_transaction().map_err(err)?;
    tx.execute_batch(SCHEMA).map_err(err)?;
    tx.execute(
        "INSERT INTO admins (username, name, pass_hash, active, created_at) VALUES ('admin', 'Administrador', ?1, 1, ?2)",
        params![hash_secret("admin")?, local_now()],
    )
    .map_err(err)?;
    audit(&tx, "sistema", "schema.init", "sistema", None, &json!({ "version": SCHEMA_VERSION }))?;
    tx.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION};")).map_err(err)?;
    tx.commit().map_err(err)
}

// ---------- Hash de PIN / contraseña ----------

fn digest(salt: &str, secret: &str) -> String {
    let mut h = Sha256::new();
    h.update(salt.as_bytes());
    h.update(secret.as_bytes());
    hex::encode(h.finalize())
}

pub fn hash_secret(secret: &str) -> Res<String> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(err)?;
    let salt = hex::encode(salt);
    Ok(format!("{}${}", salt, digest(&salt, secret)))
}

pub fn verify_secret(secret: &str, stored: &str) -> bool {
    match stored.split_once('$') {
        Some((salt, hash)) => digest(salt, secret) == hash,
        None => false,
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

// ---------- Bitácora encadenada ----------

#[allow(clippy::too_many_arguments)]
fn chain_hash(
    prev: &str,
    id: i64,
    at: &str,
    actor: &str,
    action: &str,
    entity: &str,
    entity_id: Option<i64>,
    details: &str,
) -> String {
    let eid = entity_id.map(|v| v.to_string()).unwrap_or_default();
    let payload = [prev, &id.to_string(), at, actor, action, entity, &eid, details].join("\u{1f}");
    sha256_hex(payload.as_bytes())
}

/// Agrega un evento a la bitácora. Debe llamarse dentro de la misma transacción que el cambio.
pub fn audit(
    conn: &Connection,
    actor: &str,
    action: &str,
    entity: &str,
    entity_id: Option<i64>,
    details: &Value,
) -> Res<()> {
    let last: Option<(i64, String)> = conn
        .query_row("SELECT id, hash FROM audit_log ORDER BY id DESC LIMIT 1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()
        .map_err(err)?;
    let (id, prev) = match last {
        Some((id, hash)) => (id + 1, hash),
        None => (1, GENESIS.to_string()),
    };
    let at = utc_now();
    let details = details.to_string();
    let hash = chain_hash(&prev, id, &at, actor, action, entity, entity_id, &details);
    conn.execute(
        "INSERT INTO audit_log (id, at, actor, action, entity, entity_id, details, prev_hash, hash)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![id, at, actor, action, entity, entity_id, details, prev, hash],
    )
    .map_err(err)?;
    Ok(())
}

fn punch_details(p: &Punch) -> Value {
    json!({
        "worker_id": p.worker_id,
        "employee_no": p.employee_no,
        "kind": p.kind,
        "work_date": p.work_date,
        "ts": p.ts,
        "manual": p.manual,
        "note": p.note,
        "clock_anomaly": p.clock_anomaly,
        "created_by": p.created_by,
    })
}

pub fn verify_integrity(conn: &Connection) -> Res<Integrity> {
    let mut problems: Vec<String> = Vec::new();
    let push = |problems: &mut Vec<String>, msg: String| {
        if problems.len() < 100 {
            problems.push(msg);
        }
    };

    let mut creates: HashMap<i64, Value> = HashMap::new();
    let mut voids: HashSet<i64> = HashSet::new();
    let mut prev = GENESIS.to_string();
    let mut expected_id = 1i64;
    let mut events = 0i64;
    {
        let mut stmt = conn
            .prepare("SELECT id, at, actor, action, entity, entity_id, details, prev_hash, hash FROM audit_log ORDER BY id")
            .map_err(err)?;
        let mut rows = stmt.query([]).map_err(err)?;
        while let Some(r) = rows.next().map_err(err)? {
            let id: i64 = r.get(0).map_err(err)?;
            let at: String = r.get(1).map_err(err)?;
            let actor: String = r.get(2).map_err(err)?;
            let action: String = r.get(3).map_err(err)?;
            let entity: String = r.get(4).map_err(err)?;
            let entity_id: Option<i64> = r.get(5).map_err(err)?;
            let details: String = r.get(6).map_err(err)?;
            let prev_hash: String = r.get(7).map_err(err)?;
            let hash: String = r.get(8).map_err(err)?;
            events += 1;

            if id != expected_id {
                push(&mut problems, format!("Faltan eventos de la bitácora antes del #{id}."));
            }
            if prev_hash != prev {
                push(&mut problems, format!("El evento #{id} no continúa la cadena (se alteró o se borró el anterior)."));
            }
            if chain_hash(&prev_hash, id, &at, &actor, &action, &entity, entity_id, &details) != hash {
                push(&mut problems, format!("El evento #{id} fue modificado."));
            }
            prev = hash;
            expected_id = id + 1;

            match (action.as_str(), entity_id) {
                ("punch.create", Some(pid)) => {
                    creates.insert(pid, serde_json::from_str(&details).unwrap_or(Value::Null));
                }
                ("punch.void", Some(pid)) => {
                    voids.insert(pid);
                }
                _ => {}
            }
        }
    }

    let sql = format!("{PUNCH_SELECT} ORDER BY p.id");
    let mut stmt = conn.prepare(&sql).map_err(err)?;
    let punches = stmt
        .query_map([], map_punch)
        .map_err(err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(err)?;
    let mut seen = HashSet::new();
    for p in &punches {
        seen.insert(p.id);
        match creates.get(&p.id) {
            None => push(&mut problems, format!("La checada #{} no tiene registro en la bitácora (se insertó por fuera de la app).", p.id)),
            Some(d) => {
                let expected = punch_details(p);
                for field in ["worker_id", "kind", "work_date", "ts", "manual", "note", "clock_anomaly"] {
                    if d.get(field) != expected.get(field) {
                        push(&mut problems, format!("La checada #{} fue modificada ({field}).", p.id));
                    }
                }
            }
        }
        if p.voided != voids.contains(&p.id) {
            push(&mut problems, format!("El estado de anulación de la checada #{} no coincide con la bitácora.", p.id));
        }
    }
    let mut missing: Vec<i64> = creates.keys().filter(|id| !seen.contains(id)).copied().collect();
    missing.sort();
    for id in missing {
        push(&mut problems, format!("La checada #{id} fue borrada."));
    }

    Ok(Integrity {
        ok: problems.is_empty(),
        events,
        last_hash: prev,
        problems,
        checked_at: local_now(),
    })
}

pub fn list_audit(conn: &Connection, from: &str, to: &str) -> Res<Vec<AuditEntry>> {
    let f = NaiveDate::parse_from_str(from, "%Y-%m-%d").map_err(|_| "Fecha inicial inválida.".to_string())?;
    let t = NaiveDate::parse_from_str(to, "%Y-%m-%d").map_err(|_| "Fecha final inválida.".to_string())?;
    let mut stmt = conn
        .prepare(
            "SELECT id, at, actor, action, entity, entity_id, details, hash FROM audit_log
             WHERE at >= ?1 AND at < ?2 ORDER BY id DESC LIMIT 5000",
        )
        .map_err(err)?;
    let rows = stmt
        .query_map(
            params![local_day_start_utc(f), local_day_start_utc(t + Duration::days(1))],
            |r| {
                Ok(AuditEntry {
                    id: r.get(0)?,
                    at: r.get(1)?,
                    actor: r.get(2)?,
                    action: r.get(3)?,
                    entity: r.get(4)?,
                    entity_id: r.get(5)?,
                    details: r.get(6)?,
                    hash: r.get(7)?,
                })
            },
        )
        .map_err(err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(err)?;
    Ok(rows)
}

/// true si el reloj del equipo está por detrás del último evento registrado (alguien lo atrasó).
fn clock_went_back(conn: &Connection) -> Res<bool> {
    let last: Option<String> = conn
        .query_row("SELECT at FROM audit_log ORDER BY id DESC LIMIT 1", [], |r| r.get(0))
        .optional()
        .map_err(err)?;
    Ok(match last.and_then(|s| DateTime::parse_from_rfc3339(&s).ok()) {
        Some(last) => Utc::now() < last.with_timezone(&Utc) - Duration::seconds(CLOCK_TOLERANCE_SECS),
        None => false,
    })
}

// ---------- Ajustes ----------

pub fn get_setting(conn: &Connection, key: &str) -> Res<Option<String>> {
    conn.query_row("SELECT value FROM settings WHERE key = ?1", params![key], |r| r.get(0))
        .optional()
        .map_err(err)
}

pub fn set_setting(conn: &Connection, actor: &str, key: &str, value: &str) -> Res<()> {
    let old = get_setting(conn, key)?;
    if old.as_deref() == Some(value) {
        return Ok(());
    }
    let tx = conn.unchecked_transaction().map_err(err)?;
    tx.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )
    .map_err(err)?;
    audit(&tx, actor, "settings.update", "settings", None, &json!({ "key": key, "before": old, "after": value }))?;
    tx.commit().map_err(err)
}

// ---------- Administradores ----------

fn map_admin(r: &rusqlite::Row) -> rusqlite::Result<Admin> {
    Ok(Admin {
        id: r.get(0)?,
        username: r.get(1)?,
        name: r.get(2)?,
        active: r.get::<_, i64>(3)? == 1,
        created_at: r.get(4)?,
    })
}

fn validate_password(p: &str) -> Res<()> {
    if p.chars().count() < 6 {
        return Err("La contraseña debe tener al menos 6 caracteres.".into());
    }
    Ok(())
}

pub fn admin_login(conn: &Connection, username: &str, password: &str) -> Res<Admin> {
    let row: Option<(Admin, String)> = conn
        .query_row(
            "SELECT id, username, name, active, created_at, pass_hash FROM admins WHERE username = ?1",
            params![username.trim()],
            |r| Ok((map_admin(r)?, r.get(5)?)),
        )
        .optional()
        .map_err(err)?;
    match row {
        Some((a, hash)) if a.active && verify_secret(password, &hash) => {
            audit(conn, &a.actor(), "admin.login", "admin", Some(a.id), &json!({}))?;
            Ok(a)
        }
        _ => Err("Usuario o contraseña incorrectos.".into()),
    }
}

pub fn admin_has_default_password(conn: &Connection, id: i64) -> Res<bool> {
    let hash: String = conn
        .query_row("SELECT pass_hash FROM admins WHERE id = ?1", params![id], |r| r.get(0))
        .map_err(err)?;
    Ok(verify_secret("admin", &hash))
}

pub fn list_admins(conn: &Connection) -> Res<Vec<Admin>> {
    let mut stmt = conn
        .prepare("SELECT id, username, name, active, created_at FROM admins ORDER BY active DESC, name")
        .map_err(err)?;
    let rows = stmt
        .query_map([], map_admin)
        .map_err(err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(err)?;
    Ok(rows)
}

pub fn create_admin(conn: &Connection, actor: &str, username: &str, name: &str, password: &str) -> Res<i64> {
    let username = username.trim();
    let name = name.trim();
    if username.is_empty() || name.is_empty() {
        return Err("Usuario y nombre son obligatorios.".into());
    }
    validate_password(password)?;
    let tx = conn.unchecked_transaction().map_err(err)?;
    tx.execute(
        "INSERT INTO admins (username, name, pass_hash, active, created_at) VALUES (?1, ?2, ?3, 1, ?4)",
        params![username, name, hash_secret(password)?, local_now()],
    )
    .map_err(|e| {
        if e.to_string().contains("UNIQUE") {
            "Ya existe un administrador con ese usuario.".to_string()
        } else {
            e.to_string()
        }
    })?;
    let id = tx.last_insert_rowid();
    audit(&tx, actor, "admin.create", "admin", Some(id), &json!({ "username": username, "name": name }))?;
    tx.commit().map_err(err)?;
    Ok(id)
}

pub fn update_admin(
    conn: &Connection,
    current: &Admin,
    id: i64,
    name: &str,
    active: bool,
    password: Option<&str>,
) -> Res<()> {
    let name = name.trim();
    if name.is_empty() {
        return Err("El nombre es obligatorio.".into());
    }
    if id == current.id && !active {
        return Err("No puedes desactivar tu propio usuario.".into());
    }
    let password = password.filter(|p| !p.is_empty());
    if let Some(p) = password {
        validate_password(p)?;
    }
    let tx = conn.unchecked_transaction().map_err(err)?;
    let before: Admin = tx
        .query_row("SELECT id, username, name, active, created_at FROM admins WHERE id = ?1", params![id], map_admin)
        .map_err(err)?;
    tx.execute("UPDATE admins SET name = ?1, active = ?2 WHERE id = ?3", params![name, active as i64, id])
        .map_err(err)?;
    if let Some(p) = password {
        tx.execute("UPDATE admins SET pass_hash = ?1 WHERE id = ?2", params![hash_secret(p)?, id])
            .map_err(err)?;
    }
    let remaining: i64 = tx
        .query_row("SELECT COUNT(*) FROM admins WHERE active = 1", [], |r| r.get(0))
        .map_err(err)?;
    if remaining == 0 {
        return Err("Debe quedar al menos un administrador activo.".into());
    }
    audit(
        &tx,
        &current.actor(),
        "admin.update",
        "admin",
        Some(id),
        &json!({
            "username": before.username,
            "name": { "before": before.name, "after": name },
            "active": { "before": before.active, "after": active },
            "password_changed": password.is_some(),
        }),
    )?;
    tx.commit().map_err(err)
}

pub fn change_own_password(conn: &Connection, admin: &Admin, current: &str, new_password: &str) -> Res<()> {
    let hash: String = conn
        .query_row("SELECT pass_hash FROM admins WHERE id = ?1", params![admin.id], |r| r.get(0))
        .map_err(err)?;
    if !verify_secret(current, &hash) {
        return Err("La contraseña actual no es correcta.".into());
    }
    validate_password(new_password)?;
    if new_password == "admin" {
        return Err("Elige una contraseña distinta a la inicial.".into());
    }
    let tx = conn.unchecked_transaction().map_err(err)?;
    tx.execute("UPDATE admins SET pass_hash = ?1 WHERE id = ?2", params![hash_secret(new_password)?, admin.id])
        .map_err(err)?;
    audit(&tx, &admin.actor(), "admin.password", "admin", Some(admin.id), &json!({}))?;
    tx.commit().map_err(err)
}

// ---------- Trabajadores ----------

const WORKER_SELECT: &str =
    "SELECT id, employee_no, name, active, created_at, consent_at, terminated_at FROM workers";

fn map_worker(r: &rusqlite::Row) -> rusqlite::Result<Worker> {
    Ok(Worker {
        id: r.get(0)?,
        employee_no: r.get(1)?,
        name: r.get(2)?,
        active: r.get::<_, i64>(3)? == 1,
        created_at: r.get(4)?,
        consent_at: r.get(5)?,
        terminated_at: r.get(6)?,
    })
}

fn validate_pin(pin: &str) -> Res<()> {
    if pin.len() < 4 || pin.len() > 8 || !pin.chars().all(|c| c.is_ascii_digit()) {
        return Err("El PIN debe tener de 4 a 8 dígitos.".into());
    }
    Ok(())
}

fn map_unique(e: rusqlite::Error) -> String {
    let s = e.to_string();
    if s.contains("UNIQUE") {
        "Ya existe un trabajador con ese número de empleado.".into()
    } else {
        s
    }
}

pub fn get_worker(conn: &Connection, id: i64) -> Res<Worker> {
    conn.query_row(&format!("{WORKER_SELECT} WHERE id = ?1"), params![id], map_worker)
        .map_err(err)
}

pub fn list_workers(conn: &Connection, include_inactive: bool) -> Res<Vec<Worker>> {
    let sql = if include_inactive {
        format!("{WORKER_SELECT} ORDER BY active DESC, name")
    } else {
        format!("{WORKER_SELECT} WHERE active = 1 ORDER BY name")
    };
    let mut stmt = conn.prepare(&sql).map_err(err)?;
    let rows = stmt
        .query_map([], map_worker)
        .map_err(err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(err)?;
    Ok(rows)
}

pub fn create_worker(
    conn: &Connection,
    actor: &str,
    employee_no: &str,
    name: &str,
    pin: &str,
    consent: bool,
) -> Res<i64> {
    let employee_no = employee_no.trim();
    let name = name.trim();
    if employee_no.is_empty() || name.is_empty() {
        return Err("Número de empleado y nombre son obligatorios.".into());
    }
    validate_pin(pin)?;
    let now = local_now();
    let consent_at = consent.then(|| now.clone());
    let tx = conn.unchecked_transaction().map_err(err)?;
    tx.execute(
        "INSERT INTO workers (employee_no, name, pin_hash, active, created_at, consent_at) VALUES (?1, ?2, ?3, 1, ?4, ?5)",
        params![employee_no, name, hash_secret(pin)?, now, consent_at],
    )
    .map_err(map_unique)?;
    let id = tx.last_insert_rowid();
    audit(
        &tx,
        actor,
        "worker.create",
        "worker",
        Some(id),
        &json!({ "employee_no": employee_no, "name": name, "consent_at": consent_at }),
    )?;
    tx.commit().map_err(err)?;
    Ok(id)
}

pub fn update_worker(
    conn: &Connection,
    actor: &str,
    id: i64,
    employee_no: &str,
    name: &str,
    active: bool,
    pin: Option<&str>,
) -> Res<()> {
    let employee_no = employee_no.trim();
    let name = name.trim();
    if employee_no.is_empty() || name.is_empty() {
        return Err("Número de empleado y nombre son obligatorios.".into());
    }
    let pin = pin.filter(|p| !p.is_empty());
    if let Some(p) = pin {
        validate_pin(p)?;
    }
    let tx = conn.unchecked_transaction().map_err(err)?;
    let before = get_worker(&tx, id)?;
    let terminated_at = match (before.active, active) {
        (true, false) => Some(Local::now().format("%Y-%m-%d").to_string()),
        (false, true) => None,
        _ => before.terminated_at.clone(),
    };
    tx.execute(
        "UPDATE workers SET employee_no = ?1, name = ?2, active = ?3, terminated_at = ?4 WHERE id = ?5",
        params![employee_no, name, active as i64, terminated_at, id],
    )
    .map_err(map_unique)?;
    if let Some(p) = pin {
        tx.execute("UPDATE workers SET pin_hash = ?1 WHERE id = ?2", params![hash_secret(p)?, id])
            .map_err(err)?;
    }
    audit(
        &tx,
        actor,
        "worker.update",
        "worker",
        Some(id),
        &json!({
            "employee_no": { "before": before.employee_no, "after": employee_no },
            "name": { "before": before.name, "after": name },
            "active": { "before": before.active, "after": active },
            "terminated_at": terminated_at,
            "pin_changed": pin.is_some(),
        }),
    )?;
    tx.commit().map_err(err)
}

pub fn record_consent(conn: &Connection, actor: &str, id: i64) -> Res<String> {
    let now = local_now();
    let tx = conn.unchecked_transaction().map_err(err)?;
    let changed = tx
        .execute("UPDATE workers SET consent_at = ?1 WHERE id = ?2 AND consent_at IS NULL", params![now, id])
        .map_err(err)?;
    if changed == 0 {
        return Err("El acuerdo de este trabajador ya estaba registrado.".into());
    }
    audit(&tx, actor, "worker.consent", "worker", Some(id), &json!({ "consent_at": now }))?;
    tx.commit().map_err(err)?;
    Ok(now)
}

/// Busca un trabajador activo por número y valida su PIN.
pub fn authenticate_worker(conn: &Connection, employee_no: &str, pin: &str) -> Res<Worker> {
    let row: Option<(Worker, String)> = conn
        .query_row(
            "SELECT id, employee_no, name, active, created_at, consent_at, terminated_at, pin_hash
             FROM workers WHERE employee_no = ?1",
            params![employee_no.trim()],
            |r| Ok((map_worker(r)?, r.get(7)?)),
        )
        .optional()
        .map_err(err)?;
    match row {
        Some((w, hash)) if w.active && verify_secret(pin, &hash) => Ok(w),
        _ => Err("Número de empleado o PIN incorrecto.".into()),
    }
}

// ---------- Checadas ----------

const PUNCH_SELECT: &str = "SELECT p.id, p.worker_id, w.employee_no, w.name, p.kind, p.work_date, p.ts, p.manual, p.note,
            p.created_at, p.created_by, p.clock_anomaly, p.voided, p.void_reason, p.voided_by, p.voided_at
     FROM punches p JOIN workers w ON w.id = p.worker_id";

fn map_punch(r: &rusqlite::Row) -> rusqlite::Result<Punch> {
    Ok(Punch {
        id: r.get(0)?,
        worker_id: r.get(1)?,
        employee_no: r.get(2)?,
        name: r.get(3)?,
        kind: r.get(4)?,
        work_date: r.get(5)?,
        ts: r.get(6)?,
        manual: r.get::<_, i64>(7)? == 1,
        note: r.get(8)?,
        created_at: r.get(9)?,
        created_by: r.get(10)?,
        clock_anomaly: r.get::<_, i64>(11)? == 1,
        voided: r.get::<_, i64>(12)? == 1,
        void_reason: r.get(13)?,
        voided_by: r.get(14)?,
        voided_at: r.get(15)?,
    })
}

fn get_punch(conn: &Connection, id: i64) -> Res<Punch> {
    conn.query_row(&format!("{PUNCH_SELECT} WHERE p.id = ?1"), params![id], map_punch)
        .map_err(err)
}

/// Checadas vigentes (no anuladas) de un trabajador en un día.
pub fn punches_for_day(conn: &Connection, worker_id: i64, work_date: &str) -> Res<Vec<Punch>> {
    let sql = format!("{PUNCH_SELECT} WHERE p.worker_id = ?1 AND p.work_date = ?2 AND p.voided = 0 ORDER BY p.ts");
    let mut stmt = conn.prepare(&sql).map_err(err)?;
    let rows = stmt
        .query_map(params![worker_id, work_date], map_punch)
        .map_err(err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(err)?;
    Ok(rows)
}

pub fn list_punches(
    conn: &Connection,
    from: &str,
    to: &str,
    worker_id: Option<i64>,
    include_voided: bool,
) -> Res<Vec<Punch>> {
    let sql = format!(
        "{PUNCH_SELECT} WHERE p.work_date BETWEEN ?1 AND ?2 AND (?3 IS NULL OR p.worker_id = ?3)
           AND (?4 = 1 OR p.voided = 0)
         ORDER BY p.work_date, w.name, p.ts"
    );
    let mut stmt = conn.prepare(&sql).map_err(err)?;
    let rows = stmt
        .query_map(params![from, to, worker_id, include_voided as i64], map_punch)
        .map_err(err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(err)?;
    Ok(rows)
}

/// Qué checadas puede hacer el trabajador según lo último que registró hoy.
pub fn next_actions(today: &[Punch]) -> Vec<&'static str> {
    match today.last().map(|p| p.kind.as_str()) {
        None => vec![ENTRADA],
        Some(ENTRADA) => vec![SALIDA_COMIDA, SALIDA],
        Some(SALIDA_COMIDA) => vec![REGRESO_COMIDA],
        Some(REGRESO_COMIDA) => vec![SALIDA],
        _ => vec![],
    }
}

#[allow(clippy::too_many_arguments)]
fn insert_punch(
    conn: &Connection,
    actor: &str,
    worker_id: i64,
    kind: &str,
    ts: NaiveDateTime,
    manual: bool,
    note: Option<&str>,
) -> Res<Punch> {
    let tx = conn.unchecked_transaction().map_err(err)?;
    let anomaly = clock_went_back(&tx)?;
    tx.execute(
        "INSERT INTO punches (worker_id, kind, work_date, ts, manual, note, created_at, created_by, clock_anomaly)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            worker_id,
            kind,
            ts.format("%Y-%m-%d").to_string(),
            ts.format(TS_FMT).to_string(),
            manual as i64,
            note,
            utc_now(),
            actor,
            anomaly as i64
        ],
    )
    .map_err(err)?;
    let p = get_punch(&tx, tx.last_insert_rowid())?;
    audit(&tx, actor, "punch.create", "punch", Some(p.id), &punch_details(&p))?;
    tx.commit().map_err(err)?;
    Ok(p)
}

pub fn kiosk_punch(conn: &Connection, worker: &Worker, kind: &str) -> Res<Punch> {
    let now = Local::now().naive_local();
    let today = punches_for_day(conn, worker.id, &now.format("%Y-%m-%d").to_string())?;
    if !next_actions(&today).contains(&kind) {
        return Err("Esa checada no corresponde ahora. Vuelve a intentarlo.".into());
    }
    if let Some(last) = today.last()
        && let Ok(last_ts) = NaiveDateTime::parse_from_str(&last.ts, TS_FMT)
            && (now - last_ts).num_seconds() < 60 {
                return Err("Acabas de checar hace menos de un minuto.".into());
            }
    insert_punch(conn, &format!("kiosco:{}", worker.employee_no), worker.id, kind, now, false, None)
}

/// Checada capturada por un administrador (olvidos, correcciones). El motivo es obligatorio.
pub fn add_manual_punch(
    conn: &Connection,
    actor: &str,
    worker_id: i64,
    kind: &str,
    ts: &str,
    note: &str,
) -> Res<Punch> {
    if !KINDS.contains(&kind) {
        return Err("Tipo de checada inválido.".into());
    }
    let note = note.trim();
    if note.chars().count() < 5 {
        return Err("Escribe el motivo de la checada manual (mínimo 5 caracteres).".into());
    }
    let ts = NaiveDateTime::parse_from_str(ts, "%Y-%m-%dT%H:%M")
        .or_else(|_| NaiveDateTime::parse_from_str(ts, TS_FMT))
        .map_err(|_| "Fecha y hora inválidas.".to_string())?;
    if ts > Local::now().naive_local() + Duration::minutes(1) {
        return Err("No se pueden capturar checadas en el futuro.".into());
    }
    insert_punch(conn, actor, worker_id, kind, ts, true, Some(note))
}

/// Anula una checada. No se borra: queda visible, excluida de los cálculos y con su motivo.
pub fn void_punch(conn: &Connection, actor: &str, id: i64, reason: &str) -> Res<()> {
    let reason = reason.trim();
    if reason.chars().count() < 5 {
        return Err("Escribe el motivo de la anulación (mínimo 5 caracteres).".into());
    }
    let tx = conn.unchecked_transaction().map_err(err)?;
    let changed = tx
        .execute(
            "UPDATE punches SET voided = 1, void_reason = ?1, voided_by = ?2, voided_at = ?3 WHERE id = ?4 AND voided = 0",
            params![reason, actor, utc_now(), id],
        )
        .map_err(err)?;
    if changed == 0 {
        return Err("La checada no existe o ya estaba anulada.".into());
    }
    let p = get_punch(&tx, id)?;
    audit(
        &tx,
        actor,
        "punch.void",
        "punch",
        Some(id),
        &json!({ "reason": reason, "employee_no": p.employee_no, "kind": p.kind, "ts": p.ts }),
    )?;
    tx.commit().map_err(err)
}

pub fn log_event(conn: &Connection, actor: &str, action: &str, entity: &str, details: &Value) -> Res<()> {
    audit(conn, actor, action, entity, None, details)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db(tag: &str) -> (std::path::PathBuf, Connection) {
        let dir = std::env::temp_dir().join(format!("checkin-db-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let conn = open(&dir.join("t.db")).unwrap();
        (dir, conn)
    }

    #[test]
    fn chain_detects_tampering() {
        let (dir, conn) = temp_db("tamper");
        let w = create_worker(&conn, "admin:admin", "001", "Ana", "1234", true).unwrap();
        add_manual_punch(&conn, "admin:admin", w, ENTRADA, "2026-11-03T08:00", "olvidó checar").unwrap();
        let p = add_manual_punch(&conn, "admin:admin", w, SALIDA, "2026-11-03T17:00", "olvidó checar").unwrap();
        assert!(verify_integrity(&conn).unwrap().ok);

        // La app no permite borrar ni editar.
        assert!(conn.execute("DELETE FROM punches WHERE id = ?1", params![p.id]).is_err());
        assert!(conn.execute("UPDATE punches SET ts = '2026-11-03 20:00:00' WHERE id = ?1", params![p.id]).is_err());
        assert!(conn.execute("DELETE FROM audit_log", []).is_err());

        // Alguien con acceso al archivo quita los triggers y altera la hora de salida.
        conn.execute_batch("DROP TRIGGER punches_immutable;").unwrap();
        conn.execute("UPDATE punches SET ts = '2026-11-03 20:00:00' WHERE id = ?1", params![p.id]).unwrap();
        let r = verify_integrity(&conn).unwrap();
        assert!(!r.ok);
        assert!(r.problems.iter().any(|m| m.contains("fue modificada")), "{:?}", r.problems);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn void_keeps_record_and_chain() {
        let (dir, conn) = temp_db("void");
        let w = create_worker(&conn, "admin:admin", "001", "Ana", "1234", false).unwrap();
        let p = add_manual_punch(&conn, "admin:admin", w, ENTRADA, "2026-11-03T08:00", "olvidó checar").unwrap();
        assert!(void_punch(&conn, "admin:admin", p.id, "x").is_err());
        void_punch(&conn, "admin:admin", p.id, "hora equivocada").unwrap();
        assert!(void_punch(&conn, "admin:admin", p.id, "otra vez nada").is_err());
        let all = list_punches(&conn, "2026-11-01", "2026-11-30", None, true).unwrap();
        assert_eq!(all.len(), 1);
        assert!(all[0].voided);
        assert!(list_punches(&conn, "2026-11-01", "2026-11-30", None, false).unwrap().is_empty());
        assert!(verify_integrity(&conn).unwrap().ok);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
