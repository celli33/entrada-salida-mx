mod db;
mod report;

use chrono::Local;
use db::{Punch, Res, Worker};
use rusqlite::Connection;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::{Manager, State};

struct AppState {
    conn: Mutex<Connection>,
    db_path: PathBuf,
    admin_unlocked: Mutex<bool>,
}

impl AppState {
    fn conn(&self) -> Res<std::sync::MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| "La base de datos está ocupada.".to_string())
    }

    fn require_admin(&self) -> Res<()> {
        if *self.admin_unlocked.lock().map_err(|e| e.to_string())? {
            Ok(())
        } else {
            Err("Se requiere iniciar sesión como administrador.".into())
        }
    }
}

// ---------- Kiosco ----------

#[derive(Serialize)]
struct KioskStatus {
    worker: Worker,
    today: Vec<Punch>,
    next_actions: Vec<&'static str>,
}

#[tauri::command]
fn kiosk_identify(state: State<AppState>, employee_no: String, pin: String) -> Res<KioskStatus> {
    let conn = state.conn()?;
    let worker = db::authenticate_worker(&conn, &employee_no, &pin)?;
    let today = db::punches_for_day(&conn, worker.id, &Local::now().format("%Y-%m-%d").to_string())?;
    let next_actions = db::next_actions(&today);
    Ok(KioskStatus { worker, today, next_actions })
}

#[tauri::command]
fn kiosk_punch(state: State<AppState>, employee_no: String, pin: String, kind: String) -> Res<Punch> {
    let conn = state.conn()?;
    let worker = db::authenticate_worker(&conn, &employee_no, &pin)?;
    db::kiosk_punch(&conn, &worker, &kind)
}

// ---------- Sesión de administrador ----------

#[derive(Serialize)]
struct LoginResult {
    default_password: bool,
}

#[tauri::command]
fn admin_login(state: State<AppState>, password: String) -> Res<LoginResult> {
    let conn = state.conn()?;
    if !db::check_admin(&conn, &password)? {
        return Err("Contraseña incorrecta.".into());
    }
    *state.admin_unlocked.lock().map_err(|e| e.to_string())? = true;
    Ok(LoginResult { default_password: db::admin_is_default(&conn)? })
}

#[tauri::command]
fn admin_logout(state: State<AppState>) -> Res<()> {
    *state.admin_unlocked.lock().map_err(|e| e.to_string())? = false;
    Ok(())
}

#[tauri::command]
fn admin_change_password(state: State<AppState>, current: String, new_password: String) -> Res<()> {
    state.require_admin()?;
    let conn = state.conn()?;
    if !db::check_admin(&conn, &current)? {
        return Err("La contraseña actual no es correcta.".into());
    }
    db::set_admin_password(&conn, &new_password)
}

#[tauri::command]
fn db_location(state: State<AppState>) -> Res<String> {
    state.require_admin()?;
    Ok(state.db_path.display().to_string())
}

// ---------- Trabajadores ----------

#[tauri::command]
fn list_workers(state: State<AppState>, include_inactive: bool) -> Res<Vec<Worker>> {
    state.require_admin()?;
    db::list_workers(&*state.conn()?, include_inactive)
}

#[tauri::command]
fn create_worker(state: State<AppState>, employee_no: String, name: String, pin: String) -> Res<i64> {
    state.require_admin()?;
    db::create_worker(&*state.conn()?, &employee_no, &name, &pin)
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
    state.require_admin()?;
    db::update_worker(&*state.conn()?, id, &employee_no, &name, active, pin.as_deref())
}

// ---------- Checadas ----------

#[tauri::command]
fn list_punches(state: State<AppState>, from: String, to: String, worker_id: Option<i64>) -> Res<Vec<Punch>> {
    state.require_admin()?;
    db::list_punches(&*state.conn()?, &from, &to, worker_id)
}

#[tauri::command]
fn add_manual_punch(
    state: State<AppState>,
    worker_id: i64,
    kind: String,
    ts: String,
    note: Option<String>,
) -> Res<()> {
    state.require_admin()?;
    db::add_manual_punch(&*state.conn()?, worker_id, &kind, &ts, note.as_deref())
}

#[tauri::command]
fn delete_punch(state: State<AppState>, id: i64) -> Res<()> {
    state.require_admin()?;
    db::delete_punch(&*state.conn()?, id)
}

// ---------- Reporte ----------

#[tauri::command]
fn export_report(
    state: State<AppState>,
    from: String,
    to: String,
    worker_id: Option<i64>,
    path: String,
) -> Res<String> {
    state.require_admin()?;
    let mut path = PathBuf::from(path);
    if path.extension().map_or(true, |e| !e.eq_ignore_ascii_case("xlsx")) {
        path.set_extension("xlsx");
    }
    report::export(&*state.conn()?, &from, &to, worker_id, &path)?;
    Ok(path.display().to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            let db_path = dir.join("checkin.db");
            let conn = db::open(&db_path)?;
            app.manage(AppState {
                conn: Mutex::new(conn),
                db_path,
                admin_unlocked: Mutex::new(false),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            kiosk_identify,
            kiosk_punch,
            admin_login,
            admin_logout,
            admin_change_password,
            db_location,
            list_workers,
            create_worker,
            update_worker,
            list_punches,
            add_manual_punch,
            delete_punch,
            export_report,
        ])
        .run(tauri::generate_context!())
        .expect("error al iniciar la aplicación");
}
