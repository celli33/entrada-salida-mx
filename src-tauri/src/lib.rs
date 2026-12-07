mod db;
mod report;

use chrono::{Duration, Local, NaiveDate};
use db::{Admin, AuditEntry, Integrity, Punch, Res, Worker};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::{Manager, State};

const BACKUP_KEEP_DAYS: usize = 90;

struct AppState {
    conn: Mutex<Connection>,
    data_dir: PathBuf,
    db_path: PathBuf,
    admin: Mutex<Option<Admin>>,
}

impl AppState {
    fn conn(&self) -> Res<std::sync::MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| "La base de datos está ocupada.".to_string())
    }

    fn admin(&self) -> Res<Admin> {
        self.admin
            .lock()
            .map_err(|e| e.to_string())?
            .clone()
            .ok_or_else(|| "Se requiere iniciar sesión como administrador.".to_string())
    }

    fn backups_dir(&self) -> PathBuf {
        self.data_dir.join("respaldos")
    }
}

// ---------- Respaldos ----------

fn backup_to(conn: &Connection, dest: &Path) -> Res<()> {
    if dest.exists() {
        std::fs::remove_file(dest).map_err(db::err)?;
    }
    conn.execute("VACUUM INTO ?1", [dest.to_string_lossy()]).map_err(db::err)?;
    Ok(())
}

/// Respaldo diario automático en la carpeta de datos; conserva los últimos BACKUP_KEEP_DAYS.
fn daily_backup(state: &AppState) -> Res<Option<PathBuf>> {
    let dir = state.backups_dir();
    std::fs::create_dir_all(&dir).map_err(db::err)?;
    let dest = dir.join(format!("checkin-{}.db", Local::now().format("%Y-%m-%d")));
    if dest.exists() {
        return Ok(None);
    }
    backup_to(&*state.conn()?, &dest)?;

    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(db::err)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("checkin-") && n.ends_with(".db"))
        })
        .collect();
    files.sort();
    if files.len() > BACKUP_KEEP_DAYS {
        for old in &files[..files.len() - BACKUP_KEEP_DAYS] {
            let _ = std::fs::remove_file(old);
        }
    }
    Ok(Some(dest))
}

#[derive(Serialize)]
struct BackupInfo {
    folder: String,
    last: Option<String>,
    count: usize,
}

// ---------- Kiosco ----------

#[derive(Serialize)]
struct KioskStatus {
    worker: Worker,
    today: Vec<Punch>,
    next_actions: Vec<&'static str>,
}

fn today() -> String {
    Local::now().format("%Y-%m-%d").to_string()
}

#[tauri::command]
fn kiosk_identify(state: State<AppState>, employee_no: String, pin: String) -> Res<KioskStatus> {
    let conn = state.conn()?;
    let worker = db::authenticate_worker(&conn, &employee_no, &pin)?;
    let today = db::punches_for_day(&conn, worker.id, &today())?;
    let next_actions = db::next_actions(&today);
    Ok(KioskStatus { worker, today, next_actions })
}

#[tauri::command]
fn kiosk_punch(state: State<AppState>, employee_no: String, pin: String, kind: String) -> Res<Punch> {
    let conn = state.conn()?;
    let worker = db::authenticate_worker(&conn, &employee_no, &pin)?;
    db::kiosk_punch(&conn, &worker, &kind)
}

/// El trabajador consulta sus propias checadas de los últimos 31 días.
#[tauri::command]
fn kiosk_my_punches(state: State<AppState>, employee_no: String, pin: String) -> Res<Vec<Punch>> {
    let conn = state.conn()?;
    let worker = db::authenticate_worker(&conn, &employee_no, &pin)?;
    let to = Local::now().date_naive();
    let from = to - Duration::days(31);
    db::list_punches(
        &conn,
        &from.format("%Y-%m-%d").to_string(),
        &to.format("%Y-%m-%d").to_string(),
        Some(worker.id),
        true,
    )
}

// ---------- Sesión ----------

#[derive(Serialize)]
struct LoginResult {
    admin: Admin,
    default_password: bool,
    integrity: Integrity,
}

#[tauri::command]
fn admin_login(state: State<AppState>, username: String, password: String) -> Res<LoginResult> {
    let result = {
        let conn = state.conn()?;
        let admin = db::admin_login(&conn, &username, &password)?;
        let default_password = db::admin_has_default_password(&conn, admin.id)?;
        let integrity = db::verify_integrity(&conn)?;
        *state.admin.lock().map_err(|e| e.to_string())? = Some(admin.clone());
        LoginResult { admin, default_password, integrity }
    };
    Ok(result)
}

#[tauri::command]
fn admin_logout(state: State<AppState>) -> Res<()> {
    *state.admin.lock().map_err(|e| e.to_string())? = None;
    let _ = daily_backup(&state);
    Ok(())
}

#[tauri::command]
fn admin_change_password(state: State<AppState>, current: String, new_password: String) -> Res<()> {
    let admin = state.admin()?;
    db::change_own_password(&*state.conn()?, &admin, &current, &new_password)
}

#[tauri::command]
fn list_admins(state: State<AppState>) -> Res<Vec<Admin>> {
    state.admin()?;
    db::list_admins(&*state.conn()?)
}

#[tauri::command]
fn create_admin(state: State<AppState>, username: String, name: String, password: String) -> Res<i64> {
    let admin = state.admin()?;
    db::create_admin(&*state.conn()?, &admin.actor(), &username, &name, &password)
}

#[tauri::command]
fn update_admin(
    state: State<AppState>,
    id: i64,
    name: String,
    active: bool,
    password: Option<String>,
) -> Res<()> {
    let admin = state.admin()?;
    db::update_admin(&*state.conn()?, &admin, id, &name, active, password.as_deref())
}

// ---------- Trabajadores ----------

#[tauri::command]
fn list_workers(state: State<AppState>, include_inactive: bool) -> Res<Vec<Worker>> {
    state.admin()?;
    db::list_workers(&*state.conn()?, include_inactive)
}

#[tauri::command]
fn create_worker(
    state: State<AppState>,
    employee_no: String,
    name: String,
    pin: String,
    consent: bool,
) -> Res<i64> {
    let admin = state.admin()?;
    db::create_worker(&*state.conn()?, &admin.actor(), &employee_no, &name, &pin, consent)
}

#[tauri::command]
fn update_worker(
    state: State<AppState>,
    id: i64,
    employee_no: String,
    name: String,
    active: bool,
    pin: Option<String>,
) -> Res<()> {
    let admin = state.admin()?;
    db::update_worker(&*state.conn()?, &admin.actor(), id, &employee_no, &name, active, pin.as_deref())
}

#[tauri::command]
fn record_consent(state: State<AppState>, id: i64) -> Res<String> {
    let admin = state.admin()?;
    db::record_consent(&*state.conn()?, &admin.actor(), id)
}

/// Genera la constancia de acuerdo como HTML imprimible y devuelve su ruta.
#[tauri::command]
fn consent_document(state: State<AppState>, id: i64) -> Res<String> {
    state.admin()?;
    let conn = state.conn()?;
    let worker = db::get_worker(&conn, id)?;
    let company = db::get_setting(&conn, "company")?.unwrap_or_default();
    let dir = state.data_dir.join("constancias");
    std::fs::create_dir_all(&dir).map_err(db::err)?;
    let safe_no: String = worker
        .employee_no
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let path = dir.join(format!("constancia-{safe_no}.html"));
    std::fs::write(&path, report::consent_html(&company, &worker)).map_err(db::err)?;
    Ok(path.display().to_string())
}

// ---------- Checadas ----------

#[tauri::command]
fn list_punches(
    state: State<AppState>,
    from: String,
    to: String,
    worker_id: Option<i64>,
    include_voided: bool,
) -> Res<Vec<Punch>> {
    state.admin()?;
    db::list_punches(&*state.conn()?, &from, &to, worker_id, include_voided)
}

#[tauri::command]
fn add_manual_punch(
    state: State<AppState>,
    worker_id: i64,
    kind: String,
    ts: String,
    note: String,
) -> Res<Punch> {
    let admin = state.admin()?;
    db::add_manual_punch(&*state.conn()?, &admin.actor(), worker_id, &kind, &ts, &note)
}

#[tauri::command]
fn void_punch(state: State<AppState>, id: i64, reason: String) -> Res<()> {
    let admin = state.admin()?;
    db::void_punch(&*state.conn()?, &admin.actor(), id, &reason)
}

// ---------- Bitácora e integridad ----------

#[tauri::command]
fn list_audit(state: State<AppState>, from: String, to: String) -> Res<Vec<AuditEntry>> {
    state.admin()?;
    db::list_audit(&*state.conn()?, &from, &to)
}

#[tauri::command]
fn verify_integrity(state: State<AppState>) -> Res<Integrity> {
    state.admin()?;
    db::verify_integrity(&*state.conn()?)
}

// ---------- Ajustes ----------

#[derive(Serialize)]
struct Settings {
    company: String,
    weekly_override: Option<f64>,
    double_cap_override: Option<f64>,
    calendar: Vec<(i32, f64, f64)>,
    db_path: String,
    backups: BackupInfo,
}

fn parse_hours(v: Option<String>) -> Option<f64> {
    v.and_then(|s| s.trim().parse::<f64>().ok()).filter(|h| *h > 0.0)
}

#[tauri::command]
fn get_settings(state: State<AppState>) -> Res<Settings> {
    state.admin()?;
    let conn = state.conn()?;
    let dir = state.backups_dir();
    let mut backups: Vec<String> = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().to_str().map(String::from))
                .filter(|n| n.starts_with("checkin-") && n.ends_with(".db"))
                .collect()
        })
        .unwrap_or_default();
    backups.sort();
    Ok(Settings {
        company: db::get_setting(&conn, "company")?.unwrap_or_default(),
        weekly_override: parse_hours(db::get_setting(&conn, "weekly_override")?),
        double_cap_override: parse_hours(db::get_setting(&conn, "double_cap_override")?),
        calendar: (2026..=2030)
            .map(|y| {
                let (w, d) = report::default_limits(y);
                (y, w, d)
            })
            .collect(),
        db_path: state.db_path.display().to_string(),
        backups: BackupInfo {
            folder: dir.display().to_string(),
            last: backups.last().cloned(),
            count: backups.len(),
        },
    })
}

#[tauri::command]
fn save_settings(
    state: State<AppState>,
    company: String,
    weekly_override: Option<f64>,
    double_cap_override: Option<f64>,
) -> Res<()> {
    let admin = state.admin()?;
    for v in [weekly_override, double_cap_override].into_iter().flatten() {
        if !(0.0..=168.0).contains(&v) {
            return Err("Las horas deben estar entre 0 y 168.".into());
        }
    }
    let conn = state.conn()?;
    let actor = admin.actor();
    db::set_setting(&conn, &actor, "company", company.trim())?;
    db::set_setting(&conn, &actor, "weekly_override", &weekly_override.map(|v| v.to_string()).unwrap_or_default())?;
    db::set_setting(
        &conn,
        &actor,
        "double_cap_override",
        &double_cap_override.map(|v| v.to_string()).unwrap_or_default(),
    )?;
    Ok(())
}

#[tauri::command]
fn backup_now(state: State<AppState>, path: String) -> Res<String> {
    let admin = state.admin()?;
    let mut path = PathBuf::from(path);
    if path.extension().is_none_or(|e| !e.eq_ignore_ascii_case("db")) {
        path.set_extension("db");
    }
    let conn = state.conn()?;
    backup_to(&conn, &path)?;
    db::log_event(&conn, &admin.actor(), "backup.manual", "sistema", &json!({ "file": path.file_name().map(|n| n.to_string_lossy()) }))?;
    Ok(path.display().to_string())
}

// ---------- Reporte ----------

#[derive(Serialize)]
struct ExportResult {
    path: String,
    sha256: String,
    integrity_ok: bool,
}

#[tauri::command]
fn export_report(
    state: State<AppState>,
    from: String,
    to: String,
    worker_id: Option<i64>,
    path: String,
) -> Res<ExportResult> {
    let admin = state.admin()?;
    NaiveDate::parse_from_str(&from, "%Y-%m-%d").map_err(|_| "Fecha inicial inválida.".to_string())?;
    NaiveDate::parse_from_str(&to, "%Y-%m-%d").map_err(|_| "Fecha final inválida.".to_string())?;
    let mut path = PathBuf::from(path);
    if path.extension().is_none_or(|e| !e.eq_ignore_ascii_case("xlsx")) {
        path.set_extension("xlsx");
    }
    let conn = state.conn()?;
    let company = db::get_setting(&conn, "company")?.unwrap_or_default();
    let integrity = db::verify_integrity(&conn)?;
    let generated_by = format!("{} ({})", admin.name, admin.username);
    let opts = report::Options {
        from: &from,
        to: &to,
        worker_id,
        company: &company,
        generated_by: &generated_by,
        weekly_override: parse_hours(db::get_setting(&conn, "weekly_override")?),
        double_cap_override: parse_hours(db::get_setting(&conn, "double_cap_override")?),
    };
    report::export(&conn, &opts, &integrity, &path)?;
    let sha256 = db::sha256_hex(&std::fs::read(&path).map_err(db::err)?);
    db::log_event(
        &conn,
        &admin.actor(),
        "report.export",
        "reporte",
        &json!({
            "from": from, "to": to, "worker_id": worker_id,
            "file": path.file_name().map(|n| n.to_string_lossy()),
            "sha256": sha256, "chain_hash": integrity.last_hash, "integrity_ok": integrity.ok,
        }),
    )?;
    Ok(ExportResult { path: path.display().to_string(), sha256, integrity_ok: integrity.ok })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            let db_path = data_dir.join("checkin.db");
            let conn = db::open(&db_path)?;
            app.manage(AppState {
                conn: Mutex::new(conn),
                data_dir,
                db_path,
                admin: Mutex::new(None),
            });

            // Respaldo diario: al iniciar y luego cada hora (la app puede quedarse abierta días en modo kiosco).
            let handle = app.handle().clone();
            std::thread::spawn(move || loop {
                if let Err(e) = daily_backup(&handle.state::<AppState>()) {
                    eprintln!("Error en respaldo automático: {e}");
                }
                std::thread::sleep(std::time::Duration::from_secs(3600));
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            kiosk_identify,
            kiosk_punch,
            kiosk_my_punches,
            admin_login,
            admin_logout,
            admin_change_password,
            list_admins,
            create_admin,
            update_admin,
            list_workers,
            create_worker,
            update_worker,
            record_consent,
            consent_document,
            list_punches,
            add_manual_punch,
            void_punch,
            list_audit,
            verify_integrity,
            get_settings,
            save_settings,
            backup_now,
            export_report,
        ])
        .run(tauri::generate_context!())
        .expect("error al iniciar la aplicación");
}
