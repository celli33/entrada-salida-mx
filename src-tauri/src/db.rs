use chrono::{Local, NaiveDateTime};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::Path;

pub type Res<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

/// Tipos de checada, en el orden natural del día.
pub const ENTRADA: &str = "entrada";
pub const SALIDA_COMIDA: &str = "salida_comida";
pub const REGRESO_COMIDA: &str = "regreso_comida";
pub const SALIDA: &str = "salida";
pub const KINDS: [&str; 4] = [ENTRADA, SALIDA_COMIDA, REGRESO_COMIDA, SALIDA];

pub const TS_FMT: &str = "%Y-%m-%d %H:%M:%S";

#[derive(Serialize, Clone)]
pub struct Worker {
    pub id: i64,
    pub employee_no: String,
    pub name: String,
    pub active: bool,
    pub created_at: String,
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
}

pub fn open(path: &Path) -> Res<Connection> {
    let conn = Connection::open(path).map_err(err)?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA journal_mode = WAL;
         CREATE TABLE IF NOT EXISTS workers (
             id           INTEGER PRIMARY KEY,
             employee_no  TEXT NOT NULL UNIQUE,
             name         TEXT NOT NULL,
             pin_hash     TEXT NOT NULL,
             active       INTEGER NOT NULL DEFAULT 1,
             created_at   TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS punches (
             id         INTEGER PRIMARY KEY,
             worker_id  INTEGER NOT NULL REFERENCES workers(id),
             kind       TEXT NOT NULL CHECK (kind IN ('entrada','salida_comida','regreso_comida','salida')),
             work_date  TEXT NOT NULL,
             ts         TEXT NOT NULL,
             manual     INTEGER NOT NULL DEFAULT 0,
             note       TEXT
         );
         CREATE INDEX IF NOT EXISTS idx_punches_worker_date ON punches(worker_id, work_date);
         CREATE INDEX IF NOT EXISTS idx_punches_date ON punches(work_date);
         CREATE TABLE IF NOT EXISTS settings (
             key   TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );",
    )
    .map_err(err)?;

    let has_admin: Option<String> = conn
        .query_row("SELECT value FROM settings WHERE key = 'admin_password'", [], |r| r.get(0))
        .optional()
        .map_err(err)?;
    if has_admin.is_none() {
        conn.execute(
            "INSERT INTO settings (key, value) VALUES ('admin_password', ?1)",
            params![hash_secret("admin")?],
        )
        .map_err(err)?;
    }
    Ok(conn)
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

// ---------- Administración ----------

pub fn check_admin(conn: &Connection, password: &str) -> Res<bool> {
    let stored: String = conn
        .query_row("SELECT value FROM settings WHERE key = 'admin_password'", [], |r| r.get(0))
        .map_err(err)?;
    Ok(verify_secret(password, &stored))
}

pub fn set_admin_password(conn: &Connection, password: &str) -> Res<()> {
    if password.trim().len() < 4 {
        return Err("La contraseña debe tener al menos 4 caracteres.".into());
    }
    conn.execute(
        "UPDATE settings SET value = ?1 WHERE key = 'admin_password'",
        params![hash_secret(password)?],
    )
    .map_err(err)?;
    Ok(())
}

pub fn admin_is_default(conn: &Connection) -> Res<bool> {
    check_admin(conn, "admin")
}

// ---------- Trabajadores ----------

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

pub fn list_workers(conn: &Connection, include_inactive: bool) -> Res<Vec<Worker>> {
    let sql = if include_inactive {
        "SELECT id, employee_no, name, active, created_at FROM workers ORDER BY active DESC, name"
    } else {
        "SELECT id, employee_no, name, active, created_at FROM workers WHERE active = 1 ORDER BY name"
    };
    let mut stmt = conn.prepare(sql).map_err(err)?;
    let rows = stmt
        .query_map([], |r| {
            Ok(Worker {
                id: r.get(0)?,
                employee_no: r.get(1)?,
                name: r.get(2)?,
                active: r.get::<_, i64>(3)? == 1,
                created_at: r.get(4)?,
            })
        })
        .map_err(err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(err)?;
    Ok(rows)
}

pub fn create_worker(conn: &Connection, employee_no: &str, name: &str, pin: &str) -> Res<i64> {
    let employee_no = employee_no.trim();
    let name = name.trim();
    if employee_no.is_empty() || name.is_empty() {
        return Err("Número de empleado y nombre son obligatorios.".into());
    }
    validate_pin(pin)?;
    conn.execute(
        "INSERT INTO workers (employee_no, name, pin_hash, active, created_at) VALUES (?1, ?2, ?3, 1, ?4)",
        params![employee_no, name, hash_secret(pin)?, Local::now().format(TS_FMT).to_string()],
    )
    .map_err(map_unique)?;
    Ok(conn.last_insert_rowid())
}

pub fn update_worker(
    conn: &Connection,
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
    conn.execute(
        "UPDATE workers SET employee_no = ?1, name = ?2, active = ?3 WHERE id = ?4",
        params![employee_no, name, active as i64, id],
    )
    .map_err(map_unique)?;
    if let Some(pin) = pin.filter(|p| !p.is_empty()) {
        validate_pin(pin)?;
        conn.execute(
            "UPDATE workers SET pin_hash = ?1 WHERE id = ?2",
            params![hash_secret(pin)?, id],
        )
        .map_err(err)?;
    }
    Ok(())
}

/// Busca un trabajador activo por número y valida su PIN.
pub fn authenticate_worker(conn: &Connection, employee_no: &str, pin: &str) -> Res<Worker> {
    let row: Option<(Worker, String)> = conn
        .query_row(
            "SELECT id, employee_no, name, active, created_at, pin_hash FROM workers WHERE employee_no = ?1",
            params![employee_no.trim()],
            |r| {
                Ok((
                    Worker {
                        id: r.get(0)?,
                        employee_no: r.get(1)?,
                        name: r.get(2)?,
                        active: r.get::<_, i64>(3)? == 1,
                        created_at: r.get(4)?,
                    },
                    r.get(5)?,
                ))
            },
        )
        .optional()
        .map_err(err)?;
    match row {
        Some((w, hash)) if w.active && verify_secret(pin, &hash) => Ok(w),
        _ => Err("Número de empleado o PIN incorrecto.".into()),
    }
}

// ---------- Checadas ----------

const PUNCH_SELECT: &str = "SELECT p.id, p.worker_id, w.employee_no, w.name, p.kind, p.work_date, p.ts, p.manual, p.note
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
    })
}

pub fn punches_for_day(conn: &Connection, worker_id: i64, work_date: &str) -> Res<Vec<Punch>> {
    let sql = format!("{PUNCH_SELECT} WHERE p.worker_id = ?1 AND p.work_date = ?2 ORDER BY p.ts");
    let mut stmt = conn.prepare(&sql).map_err(err)?;
    let rows = stmt
        .query_map(params![worker_id, work_date], map_punch)
        .map_err(err)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(err)?;
    Ok(rows)
}

pub fn list_punches(conn: &Connection, from: &str, to: &str, worker_id: Option<i64>) -> Res<Vec<Punch>> {
    let sql = format!(
        "{PUNCH_SELECT} WHERE p.work_date BETWEEN ?1 AND ?2 AND (?3 IS NULL OR p.worker_id = ?3)
         ORDER BY p.work_date, w.name, p.ts"
    );
    let mut stmt = conn.prepare(&sql).map_err(err)?;
    let rows = stmt
        .query_map(params![from, to, worker_id], map_punch)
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

pub fn kiosk_punch(conn: &Connection, worker: &Worker, kind: &str) -> Res<Punch> {
    let now = Local::now().naive_local();
    let work_date = now.format("%Y-%m-%d").to_string();
    let today = punches_for_day(conn, worker.id, &work_date)?;

    if !next_actions(&today).contains(&kind) {
        return Err("Esa checada no corresponde ahora. Vuelve a intentarlo.".into());
    }
    if let Some(last) = today.last() {
        if let Ok(last_ts) = NaiveDateTime::parse_from_str(&last.ts, TS_FMT) {
            if (now - last_ts).num_seconds() < 60 {
                return Err("Acabas de checar hace menos de un minuto.".into());
            }
        }
    }
    conn.execute(
        "INSERT INTO punches (worker_id, kind, work_date, ts, manual) VALUES (?1, ?2, ?3, ?4, 0)",
        params![worker.id, kind, work_date, now.format(TS_FMT).to_string()],
    )
    .map_err(err)?;
    let id = conn.last_insert_rowid();
    let sql = format!("{PUNCH_SELECT} WHERE p.id = ?1");
    conn.query_row(&sql, params![id], map_punch).map_err(err)
}

/// Checada capturada por el administrador (olvidos, correcciones).
pub fn add_manual_punch(conn: &Connection, worker_id: i64, kind: &str, ts: &str, note: Option<&str>) -> Res<()> {
    if !KINDS.contains(&kind) {
        return Err("Tipo de checada inválido.".into());
    }
    let ts = NaiveDateTime::parse_from_str(ts, "%Y-%m-%dT%H:%M")
        .or_else(|_| NaiveDateTime::parse_from_str(ts, TS_FMT))
        .map_err(|_| "Fecha y hora inválidas.".to_string())?;
    conn.execute(
        "INSERT INTO punches (worker_id, kind, work_date, ts, manual, note) VALUES (?1, ?2, ?3, ?4, 1, ?5)",
        params![
            worker_id,
            kind,
            ts.format("%Y-%m-%d").to_string(),
            ts.format(TS_FMT).to_string(),
            note.map(str::trim).filter(|s| !s.is_empty())
        ],
    )
    .map_err(err)?;
    Ok(())
}

pub fn delete_punch(conn: &Connection, id: i64) -> Res<()> {
    conn.execute("DELETE FROM punches WHERE id = ?1", params![id]).map_err(err)?;
    Ok(())
}
