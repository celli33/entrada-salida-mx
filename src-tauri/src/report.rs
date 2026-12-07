use crate::db::{
    self, Integrity, Punch, Res, Worker, ENTRADA, REGRESO_COMIDA, SALIDA, SALIDA_COMIDA, TS_FMT,
};
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, Timelike, Weekday};
use rusqlite::Connection;
use rust_xlsxwriter::{Color, ExcelDateTime, Format, FormatAlign, FormatBorder, Formula, Workbook, Worksheet};
use std::collections::BTreeMap;
use std::path::Path;

// ---------- Parámetros legales ----------

/// Jornada semanal máxima y tope de horas extra pagadas al doble, según el calendario
/// de la reforma a la LFT publicada en el DOF el 1 de mayo de 2026 (transitorios).
pub fn default_limits(year: i32) -> (f64, f64) {
    match year {
        ..=2026 => (48.0, 9.0),
        2027 => (46.0, 9.0),
        2028 => (44.0, 10.0),
        2029 => (42.0, 11.0),
        _ => (40.0, 12.0),
    }
}

pub struct Options<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub worker_id: Option<i64>,
    pub company: &'a str,
    pub generated_by: &'a str,
    pub weekly_override: Option<f64>,
    pub double_cap_override: Option<f64>,
}

impl Options<'_> {
    fn limits(&self, year: i32) -> (f64, f64) {
        let (w, d) = default_limits(year);
        (self.weekly_override.unwrap_or(w), self.double_cap_override.unwrap_or(d))
    }
}

// ---------- Cálculo por día ----------

struct Day {
    date: NaiveDate,
    entrada: Option<NaiveDateTime>,
    salida_comida: Option<NaiveDateTime>,
    regreso_comida: Option<NaiveDateTime>,
    salida: Option<NaiveDateTime>,
    manual: bool,
    clock_anomaly: bool,
}

impl Day {
    fn lunch_minutes(&self) -> Option<i64> {
        match (self.salida_comida, self.regreso_comida) {
            (Some(a), Some(b)) if b > a => Some((b - a).num_minutes()),
            _ => None,
        }
    }

    fn worked_minutes(&self) -> Option<i64> {
        match (self.entrada, self.salida) {
            (Some(a), Some(b)) if b > a => Some((b - a).num_minutes() - self.lunch_minutes().unwrap_or(0)),
            _ => None,
        }
    }

    fn issues(&self) -> Vec<&'static str> {
        let mut v = Vec::new();
        if self.entrada.is_none() {
            v.push("Sin entrada");
        }
        if self.salida.is_none() {
            v.push("Sin salida");
        }
        if self.salida_comida.is_some() != self.regreso_comida.is_some() {
            v.push(if self.regreso_comida.is_none() { "Sin regreso de comida" } else { "Sin salida a comer" });
        }
        v
    }

    fn over_12h(&self) -> bool {
        self.worked_minutes().is_some_and(|m| m > 12 * 60)
    }

    fn complete(&self) -> bool {
        self.issues().is_empty() && self.worked_minutes().is_some()
    }
}

/// Solo usa checadas vigentes (no anuladas).
fn build_days(punches: &[Punch]) -> BTreeMap<(i64, String), Day> {
    let mut days: BTreeMap<(i64, String), Day> = BTreeMap::new();
    for p in punches.iter().filter(|p| !p.voided) {
        let Ok(ts) = NaiveDateTime::parse_from_str(&p.ts, TS_FMT) else { continue };
        let Ok(date) = NaiveDate::parse_from_str(&p.work_date, "%Y-%m-%d") else { continue };
        let d = days.entry((p.worker_id, p.work_date.clone())).or_insert(Day {
            date,
            entrada: None,
            salida_comida: None,
            regreso_comida: None,
            salida: None,
            manual: false,
            clock_anomaly: false,
        });
        d.manual |= p.manual;
        d.clock_anomaly |= p.clock_anomaly;
        // Si hay duplicados: primera entrada, última salida, primera salida/regreso de comida.
        let slot = match p.kind.as_str() {
            ENTRADA => &mut d.entrada,
            SALIDA_COMIDA => &mut d.salida_comida,
            REGRESO_COMIDA => &mut d.regreso_comida,
            SALIDA => {
                if d.salida.is_none_or(|s| ts > s) {
                    d.salida = Some(ts);
                }
                continue;
            }
            _ => continue,
        };
        if slot.is_none_or(|s| ts < s) {
            *slot = Some(ts);
        }
    }
    days
}

// ---------- Cálculo por semana ----------

struct Week {
    monday: NaiveDate,
    days_worked: usize,
    worked: i64,
    limit_hours: f64,
    extra: i64,
    double: i64,
    triple: i64,
    days_over_12: usize,
    partial: bool,
}

fn monday_of(d: NaiveDate) -> NaiveDate {
    d - Duration::days(d.weekday().num_days_from_monday() as i64)
}

fn build_weeks(days: &BTreeMap<(i64, String), Day>, opts: &Options, from: NaiveDate, to: NaiveDate) -> BTreeMap<(i64, NaiveDate), Week> {
    let mut weeks: BTreeMap<(i64, NaiveDate), Week> = BTreeMap::new();
    for ((wid, _), d) in days {
        let monday = monday_of(d.date);
        let (limit_hours, _) = opts.limits(monday.year());
        let w = weeks.entry((*wid, monday)).or_insert(Week {
            monday,
            days_worked: 0,
            worked: 0,
            limit_hours,
            extra: 0,
            double: 0,
            triple: 0,
            days_over_12: 0,
            partial: monday < from || monday + Duration::days(6) > to,
        });
        w.days_worked += 1;
        w.worked += d.worked_minutes().unwrap_or(0);
        w.days_over_12 += d.over_12h() as usize;
    }
    for w in weeks.values_mut() {
        let (_, cap) = opts.limits(w.monday.year());
        w.extra = (w.worked - (w.limit_hours * 60.0).round() as i64).max(0);
        w.double = w.extra.min((cap * 60.0).round() as i64);
        w.triple = w.extra - w.double;
    }
    weeks
}

// ---------- Excel ----------

fn dia_semana(d: NaiveDate) -> &'static str {
    match d.weekday() {
        Weekday::Mon => "Lunes",
        Weekday::Tue => "Martes",
        Weekday::Wed => "Miércoles",
        Weekday::Thu => "Jueves",
        Weekday::Fri => "Viernes",
        Weekday::Sat => "Sábado",
        Weekday::Sun => "Domingo",
    }
}

pub fn kind_label(kind: &str) -> &'static str {
    match kind {
        ENTRADA => "Entrada",
        SALIDA_COMIDA => "Salida a comer",
        REGRESO_COMIDA => "Regreso de comida",
        SALIDA => "Salida",
        _ => "?",
    }
}

fn x<E: std::fmt::Display>(e: E) -> String {
    format!("Error al generar Excel: {e}")
}

fn excel_date(d: NaiveDate) -> Res<ExcelDateTime> {
    ExcelDateTime::from_ymd(d.year() as u16, d.month() as u8, d.day() as u8).map_err(x)
}

fn excel_time(t: NaiveDateTime) -> Res<ExcelDateTime> {
    ExcelDateTime::from_hms(t.hour() as u16, t.minute() as u8, t.second() as f64).map_err(x)
}

/// Duración en minutos como fracción de día, para que Excel la sume con formato [h]:mm.
fn as_day_fraction(minutes: i64) -> f64 {
    minutes as f64 / 1440.0
}

struct Formats {
    title: Format,
    header: Format,
    text: Format,
    date: Format,
    time: Format,
    duration: Format,
    number: Format,
    warn: Format,
    label: Format,
    ok: Format,
    bad: Format,
    total_label: Format,
    total_duration: Format,
    total_number: Format,
}

fn formats() -> Formats {
    let header = Format::new()
        .set_bold()
        .set_font_color(Color::White)
        .set_background_color(Color::RGB(0x1F4E79))
        .set_align(FormatAlign::Center)
        .set_align(FormatAlign::VerticalCenter)
        .set_text_wrap()
        .set_border(FormatBorder::Thin);
    let cell = Format::new().set_border(FormatBorder::Thin);
    let total = Format::new()
        .set_bold()
        .set_background_color(Color::RGB(0xDDEBF7))
        .set_border(FormatBorder::Thin);
    Formats {
        title: Format::new().set_bold().set_font_size(14),
        header,
        text: cell.clone(),
        date: cell.clone().set_num_format("dd/mm/yyyy").set_align(FormatAlign::Center),
        time: cell.clone().set_num_format("hh:mm").set_align(FormatAlign::Center),
        duration: cell.clone().set_num_format("[h]:mm").set_align(FormatAlign::Center),
        number: cell.clone().set_align(FormatAlign::Center),
        warn: cell.set_font_color(Color::RGB(0xC00000)),
        label: Format::new().set_bold(),
        ok: Format::new().set_bold().set_font_color(Color::RGB(0x1E8E5A)),
        bad: Format::new().set_bold().set_font_color(Color::RGB(0xC00000)),
        total_label: total.clone(),
        total_duration: total.clone().set_num_format("[h]:mm").set_align(FormatAlign::Center),
        total_number: total.set_align(FormatAlign::Center),
    }
}

fn write_opt_time(ws: &mut Worksheet, row: u32, col: u16, t: Option<NaiveDateTime>, f: &Formats) -> Res<()> {
    match t {
        Some(t) => ws.write_datetime_with_format(row, col, &excel_time(t)?, &f.time).map_err(x)?,
        None => ws.write_blank(row, col, &f.time).map_err(x)?,
    };
    Ok(())
}

fn write_opt_duration(ws: &mut Worksheet, row: u32, col: u16, m: Option<i64>, f: &Formats) -> Res<()> {
    match m {
        Some(m) => ws.write_number_with_format(row, col, as_day_fraction(m), &f.duration).map_err(x)?,
        None => ws.write_blank(row, col, &f.duration).map_err(x)?,
    };
    Ok(())
}

fn write_headers(ws: &mut Worksheet, row: u32, headers: &[(&str, f64)], f: &Formats) -> Res<()> {
    for (i, (h, w)) in headers.iter().enumerate() {
        ws.write_string_with_format(row, i as u16, *h, &f.header).map_err(x)?;
        ws.set_column_width(i as u16, *w).map_err(x)?;
    }
    ws.set_row_height(row, 32).map_err(x)?;
    Ok(())
}

fn sheet_title(ws: &mut Worksheet, title: &str, subtitle: &str, f: &Formats) -> Res<()> {
    ws.write_string_with_format(0, 0, title, &f.title).map_err(x)?;
    ws.write_string(1, 0, subtitle).map_err(x)?;
    Ok(())
}

fn actor_label(actor: &str) -> String {
    match actor.split_once(':') {
        Some(("admin", u)) => format!("Admin {u}"),
        Some(("kiosco", n)) => format!("Kiosco (empleado {n})"),
        _ => actor.to_string(),
    }
}

pub fn export(conn: &Connection, opts: &Options, integrity: &Integrity, path: &Path) -> Res<()> {
    let from_d = NaiveDate::parse_from_str(opts.from, "%Y-%m-%d").map_err(|_| "Fecha inicial inválida.".to_string())?;
    let to_d = NaiveDate::parse_from_str(opts.to, "%Y-%m-%d").map_err(|_| "Fecha final inválida.".to_string())?;
    if to_d < from_d {
        return Err("La fecha final es anterior a la inicial.".into());
    }

    let all_punches = db::list_punches(conn, opts.from, opts.to, opts.worker_id, true)?;
    let workers: BTreeMap<i64, Worker> = db::list_workers(conn, true)?
        .into_iter()
        .filter(|w| opts.worker_id.is_none_or(|id| w.id == id))
        .map(|w| (w.id, w))
        .collect();
    let days = build_days(&all_punches);
    let weeks = build_weeks(&days, opts, from_d, to_d);
    let company = if opts.company.trim().is_empty() { "(empresa sin configurar)" } else { opts.company.trim() };
    let subtitle = format!(
        "{company} · Periodo: {} al {}",
        from_d.format("%d/%m/%Y"),
        to_d.format("%d/%m/%Y")
    );
    let f = formats();
    let hr = 3;
    let name_of = |id: &i64| workers.get(id).map(|w| w.name.as_str()).unwrap_or("");

    let mut wb = Workbook::new();

    // ---------- Hoja 1: Detalle diario ----------
    let ws = wb.add_worksheet().set_name("Detalle").map_err(x)?;
    sheet_title(ws, "Detalle de asistencia", &subtitle, &f)?;
    let headers = [
        ("Fecha", 12.0),
        ("Día", 11.0),
        ("No. empleado", 12.0),
        ("Nombre", 30.0),
        ("Entrada", 10.0),
        ("Salida a comer", 10.0),
        ("Regreso de comida", 10.0),
        ("Salida", 10.0),
        ("Tiempo de comida", 10.0),
        ("Horas trabajadas", 11.0),
        ("Observaciones", 44.0),
    ];
    write_headers(ws, hr, &headers, &f)?;

    let mut ordered: Vec<(&(i64, String), &Day)> = days.iter().collect();
    ordered.sort_by(|a, b| a.1.date.cmp(&b.1.date).then_with(|| name_of(&a.0 .0).cmp(name_of(&b.0 .0))));

    let mut row = hr + 1;
    for ((wid, _), d) in &ordered {
        let Some(w) = workers.get(wid) else { continue };
        ws.write_datetime_with_format(row, 0, &excel_date(d.date)?, &f.date).map_err(x)?;
        ws.write_string_with_format(row, 1, dia_semana(d.date), &f.text).map_err(x)?;
        ws.write_string_with_format(row, 2, &w.employee_no, &f.number).map_err(x)?;
        ws.write_string_with_format(row, 3, &w.name, &f.text).map_err(x)?;
        write_opt_time(ws, row, 4, d.entrada, &f)?;
        write_opt_time(ws, row, 5, d.salida_comida, &f)?;
        write_opt_time(ws, row, 6, d.regreso_comida, &f)?;
        write_opt_time(ws, row, 7, d.salida, &f)?;
        write_opt_duration(ws, row, 8, d.lunch_minutes(), &f)?;
        write_opt_duration(ws, row, 9, d.worked_minutes(), &f)?;
        let mut obs: Vec<&str> = d.issues();
        if d.over_12h() {
            obs.push("Más de 12 h en el día");
        }
        if d.clock_anomaly {
            obs.push("Reloj del equipo atrasado");
        }
        let warn = !obs.is_empty();
        if d.manual {
            obs.push("Incluye checada manual (ver Bitácora)");
        }
        ws.write_string_with_format(row, 10, obs.join(", "), if warn { &f.warn } else { &f.text }).map_err(x)?;
        row += 1;
    }
    if row == hr + 1 {
        ws.write_string(row, 0, "No hay checadas en el periodo seleccionado.").map_err(x)?;
    } else {
        ws.autofilter(hr, 0, row - 1, (headers.len() - 1) as u16).map_err(x)?;
    }
    ws.set_freeze_panes(hr + 1, 0).map_err(x)?;

    // ---------- Hoja 2: Semanal (jornada máxima y horas extra) ----------
    let ws = wb.add_worksheet().set_name("Semanal").map_err(x)?;
    sheet_title(ws, "Jornada semanal y horas extra", &subtitle, &f)?;
    let headers = [
        ("Semana (lunes)", 12.0),
        ("No. empleado", 12.0),
        ("Nombre", 30.0),
        ("Días trabajados", 10.0),
        ("Horas trabajadas", 11.0),
        ("Jornada máxima (h)", 11.0),
        ("Horas extra", 10.0),
        ("Extra al doble", 10.0),
        ("Extra al triple", 10.0),
        ("Observaciones", 48.0),
    ];
    write_headers(ws, hr, &headers, &f)?;
    let mut ordered_w: Vec<(&(i64, NaiveDate), &Week)> = weeks.iter().collect();
    ordered_w.sort_by(|a, b| a.1.monday.cmp(&b.1.monday).then_with(|| name_of(&a.0 .0).cmp(name_of(&b.0 .0))));
    let mut row = hr + 1;
    for ((wid, _), w) in &ordered_w {
        let Some(wk) = workers.get(wid) else { continue };
        ws.write_datetime_with_format(row, 0, &excel_date(w.monday)?, &f.date).map_err(x)?;
        ws.write_string_with_format(row, 1, &wk.employee_no, &f.number).map_err(x)?;
        ws.write_string_with_format(row, 2, &wk.name, &f.text).map_err(x)?;
        ws.write_number_with_format(row, 3, w.days_worked as f64, &f.number).map_err(x)?;
        write_opt_duration(ws, row, 4, Some(w.worked), &f)?;
        ws.write_number_with_format(row, 5, w.limit_hours, &f.number).map_err(x)?;
        write_opt_duration(ws, row, 6, Some(w.extra), &f)?;
        write_opt_duration(ws, row, 7, Some(w.double), &f)?;
        write_opt_duration(ws, row, 8, Some(w.triple), &f)?;
        let mut obs: Vec<String> = Vec::new();
        if w.triple > 0 {
            obs.push("Excede el tope de horas extra al doble".into());
        }
        if w.days_worked >= 7 {
            obs.push("Sin día de descanso".into());
        }
        if w.days_over_12 > 0 {
            obs.push(format!("{} día(s) con más de 12 h", w.days_over_12));
        }
        let warn = !obs.is_empty();
        if w.partial {
            obs.push("Semana parcial: solo cuenta días dentro del periodo".into());
        }
        ws.write_string_with_format(row, 9, obs.join(", "), if warn { &f.warn } else { &f.text }).map_err(x)?;
        row += 1;
    }
    if row == hr + 1 {
        ws.write_string(row, 0, "No hay checadas en el periodo seleccionado.").map_err(x)?;
    } else {
        ws.autofilter(hr, 0, row - 1, (headers.len() - 1) as u16).map_err(x)?;
    }
    ws.write_string(
        row + 1,
        0,
        "Horas extra = horas trabajadas en la semana por encima de la jornada máxima. Las primeras se pagan al doble hasta el tope semanal; el excedente, al triple. Es un cálculo de apoyo para nómina: valídalo con tu asesor.",
    )
    .map_err(x)?;
    ws.set_freeze_panes(hr + 1, 0).map_err(x)?;

    // ---------- Hoja 3: Resumen por trabajador ----------
    let ws = wb.add_worksheet().set_name("Resumen").map_err(x)?;
    sheet_title(ws, "Resumen por trabajador", &subtitle, &f)?;
    let headers = [
        ("No. empleado", 12.0),
        ("Nombre", 30.0),
        ("Días con registro", 11.0),
        ("Días completos", 11.0),
        ("Días incompletos", 11.0),
        ("Horas trabajadas", 12.0),
        ("Tiempo de comida", 12.0),
        ("Promedio diario", 12.0),
        ("Extra al doble", 11.0),
        ("Extra al triple", 11.0),
    ];
    write_headers(ws, hr, &headers, &f)?;

    let mut summary: Vec<&Worker> = workers
        .values()
        .filter(|w| w.active || days.keys().any(|(id, _)| *id == w.id))
        .collect();
    summary.sort_by(|a, b| a.name.cmp(&b.name));

    let first = hr + 1;
    let mut row = first;
    for w in &summary {
        let wd: Vec<&Day> = days.iter().filter(|((id, _), _)| *id == w.id).map(|(_, d)| d).collect();
        let total_days = wd.len() as f64;
        let complete = wd.iter().filter(|d| d.complete()).count() as f64;
        let worked: i64 = wd.iter().filter_map(|d| d.worked_minutes()).sum();
        let lunch: i64 = wd.iter().filter_map(|d| d.lunch_minutes()).sum();
        let days_with_hours = wd.iter().filter(|d| d.worked_minutes().is_some()).count() as i64;
        let (double, triple) = weeks
            .iter()
            .filter(|((id, _), _)| *id == w.id)
            .fold((0, 0), |(d, t), (_, wk)| (d + wk.double, t + wk.triple));

        ws.write_string_with_format(row, 0, &w.employee_no, &f.number).map_err(x)?;
        ws.write_string_with_format(row, 1, &w.name, &f.text).map_err(x)?;
        ws.write_number_with_format(row, 2, total_days, &f.number).map_err(x)?;
        ws.write_number_with_format(row, 3, complete, &f.number).map_err(x)?;
        ws.write_number_with_format(row, 4, total_days - complete, &f.number).map_err(x)?;
        write_opt_duration(ws, row, 5, Some(worked), &f)?;
        write_opt_duration(ws, row, 6, Some(lunch), &f)?;
        write_opt_duration(ws, row, 7, (days_with_hours > 0).then(|| worked / days_with_hours), &f)?;
        write_opt_duration(ws, row, 8, Some(double), &f)?;
        write_opt_duration(ws, row, 9, Some(triple), &f)?;
        row += 1;
    }

    if row > first {
        let last = row;
        ws.write_string_with_format(row, 0, "", &f.total_label).map_err(x)?;
        ws.write_string_with_format(row, 1, "TOTAL", &f.total_label).map_err(x)?;
        for (col, letter, fmt) in [
            (2u16, "C", &f.total_number),
            (3, "D", &f.total_number),
            (4, "E", &f.total_number),
            (5, "F", &f.total_duration),
            (6, "G", &f.total_duration),
            (8, "I", &f.total_duration),
            (9, "J", &f.total_duration),
        ] {
            let formula = Formula::new(format!("=SUM({letter}{}:{letter}{last})", first + 1));
            ws.write_formula_with_format(row, col, formula, fmt).map_err(x)?;
        }
        ws.write_blank(row, 7, &f.total_duration).map_err(x)?;
    } else {
        ws.write_string(row, 0, "No hay trabajadores en el periodo seleccionado.").map_err(x)?;
    }
    ws.set_freeze_panes(hr + 1, 0).map_err(x)?;

    // ---------- Hoja 4: Bitácora de correcciones ----------
    let ws = wb.add_worksheet().set_name("Bitácora").map_err(x)?;
    sheet_title(ws, "Checadas manuales, anuladas y con alerta de reloj", &subtitle, &f)?;
    let headers = [
        ("Fecha", 12.0),
        ("Hora", 9.0),
        ("No. empleado", 12.0),
        ("Nombre", 28.0),
        ("Tipo", 16.0),
        ("Estado", 10.0),
        ("Origen", 22.0),
        ("Motivo de captura", 30.0),
        ("Anulada por", 18.0),
        ("Motivo de anulación", 30.0),
        ("Alerta", 22.0),
    ];
    write_headers(ws, hr, &headers, &f)?;
    let mut row = hr + 1;
    for p in all_punches.iter().filter(|p| p.manual || p.voided || p.clock_anomaly) {
        let Ok(ts) = NaiveDateTime::parse_from_str(&p.ts, TS_FMT) else { continue };
        ws.write_datetime_with_format(row, 0, &excel_date(ts.date())?, &f.date).map_err(x)?;
        ws.write_datetime_with_format(row, 1, &excel_time(ts)?, &f.time).map_err(x)?;
        ws.write_string_with_format(row, 2, &p.employee_no, &f.number).map_err(x)?;
        ws.write_string_with_format(row, 3, &p.name, &f.text).map_err(x)?;
        ws.write_string_with_format(row, 4, kind_label(&p.kind), &f.text).map_err(x)?;
        ws.write_string_with_format(row, 5, if p.voided { "Anulada" } else { "Vigente" }, if p.voided { &f.warn } else { &f.text })
            .map_err(x)?;
        let origin = p.created_by.as_deref().map(actor_label).unwrap_or_default();
        let origin = if p.manual { format!("Manual · {origin}") } else { origin };
        ws.write_string_with_format(row, 6, origin, &f.text).map_err(x)?;
        ws.write_string_with_format(row, 7, p.note.as_deref().unwrap_or(""), &f.text).map_err(x)?;
        ws.write_string_with_format(row, 8, p.voided_by.as_deref().map(actor_label).unwrap_or_default(), &f.text)
            .map_err(x)?;
        ws.write_string_with_format(row, 9, p.void_reason.as_deref().unwrap_or(""), &f.text).map_err(x)?;
        ws.write_string_with_format(row, 10, if p.clock_anomaly { "Reloj del equipo atrasado" } else { "" }, &f.warn)
            .map_err(x)?;
        row += 1;
    }
    if row == hr + 1 {
        ws.write_string(row, 0, "Sin correcciones en el periodo: todas las checadas se registraron en el kiosco.").map_err(x)?;
    }
    ws.set_freeze_panes(hr + 1, 0).map_err(x)?;

    // ---------- Hoja 5: Verificación ----------
    let ws = wb.add_worksheet().set_name("Verificación").map_err(x)?;
    ws.set_column_width(0, 34).map_err(x)?;
    ws.set_column_width(1, 90).map_err(x)?;
    ws.write_string_with_format(0, 0, "Verificación del registro electrónico de jornada", &f.title).map_err(x)?;
    let worker_filter = match opts.worker_id.and_then(|id| workers.get(&id)) {
        Some(w) => format!("{} · {}", w.employee_no, w.name),
        None => "Todos".into(),
    };
    let (w_from, d_from) = opts.limits(from_d.year());
    let (w_to, d_to) = opts.limits(to_d.year());
    let limits = if (w_from, d_from) == (w_to, d_to) {
        format!("{w_from} h semanales · tope de {d_from} h extra al doble")
    } else {
        format!("{}: {w_from} h / {d_from} h extra · {}: {w_to} h / {d_to} h extra", from_d.year(), to_d.year())
    };
    let mut r = 2;
    let mut kv = |ws: &mut Worksheet, k: &str, v: &str, fmt: Option<&Format>| -> Res<()> {
        ws.write_string_with_format(r, 0, k, &f.label).map_err(x)?;
        match fmt {
            Some(fm) => ws.write_string_with_format(r, 1, v, fm).map_err(x)?,
            None => ws.write_string(r, 1, v).map_err(x)?,
        };
        r += 1;
        Ok(())
    };
    kv(ws, "Empresa", company, None)?;
    kv(ws, "Periodo", &format!("{} al {}", from_d.format("%d/%m/%Y"), to_d.format("%d/%m/%Y")), None)?;
    kv(ws, "Trabajador(es)", &worker_filter, None)?;
    kv(ws, "Generado", &db::local_now(), None)?;
    kv(ws, "Generado por", opts.generated_by, None)?;
    kv(ws, "Jornada máxima aplicada", &limits, None)?;
    kv(
        ws,
        "Integridad de la base de datos",
        if integrity.ok { "ÍNTEGRA: la cadena de la bitácora y las checadas coinciden" } else { "ALTERADA: se detectaron modificaciones fuera de la aplicación" },
        Some(if integrity.ok { &f.ok } else { &f.bad }),
    )?;
    kv(ws, "Eventos en bitácora", &integrity.events.to_string(), None)?;
    kv(ws, "Huella de integridad (SHA-256)", &integrity.last_hash, None)?;
    for p in &integrity.problems {
        kv(ws, "  Problema detectado", p, Some(&f.bad))?;
    }
    r += 1;
    for line in [
        "Registro electrónico de jornada conforme al art. 132, fracc. XXXIV de la Ley Federal del Trabajo.",
        "Las checadas no se borran ni se modifican: las correcciones se hacen anulando (con motivo) y capturando una checada manual (con motivo); ambas quedan en la hoja Bitácora.",
        "Cada evento se encadena con SHA-256 al anterior. La huella de arriba identifica el estado exacto de la bitácora al generar este reporte; guárdala para poder verificar después que no se alteró.",
        "Las horas se toman del reloj del equipo donde está instalada la aplicación. Si el reloj retrocede, las checadas afectadas se marcan con alerta.",
    ] {
        ws.write_string(r, 1, line).map_err(x)?;
        r += 1;
    }

    wb.save(path).map_err(x)?;
    Ok(())
}

// ---------- Constancia de acuerdo ----------

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

pub fn consent_html(company: &str, w: &Worker) -> String {
    let company = if company.trim().is_empty() { "________________________________".to_string() } else { esc(company.trim()) };
    let date = w
        .consent_at
        .as_deref()
        .and_then(|s| NaiveDateTime::parse_from_str(s, TS_FMT).ok())
        .map(|d| d.format("%d/%m/%Y").to_string())
        .unwrap_or_else(|| "____/____/________".into());
    format!(
        r#"<!doctype html>
<html lang="es"><head><meta charset="utf-8"><title>Constancia de acuerdo – {name}</title>
<style>
  body {{ font-family: Georgia, "Times New Roman", serif; max-width: 720px; margin: 40px auto; padding: 0 24px; line-height: 1.55; color: #111; }}
  h1 {{ font-size: 20px; text-align: center; margin-bottom: 4px; }}
  .sub {{ text-align: center; color: #555; margin-top: 0; }}
  ol li {{ margin-bottom: 8px; }}
  .firmas {{ display: flex; justify-content: space-between; gap: 40px; margin-top: 80px; }}
  .firma {{ flex: 1; border-top: 1px solid #111; text-align: center; padding-top: 6px; font-size: 14px; }}
  .print {{ position: fixed; top: 16px; right: 16px; padding: 8px 16px; font-size: 14px; }}
  @media print {{ .print {{ display: none; }} body {{ margin: 0 auto; }} }}
</style></head>
<body>
<button class="print" onclick="window.print()">Imprimir</button>
<h1>Constancia de acuerdo sobre el registro electrónico de la jornada laboral</h1>
<p class="sub">Artículo 132, fracción XXXIV, de la Ley Federal del Trabajo</p>
<p>En la fecha indicada al calce, <b>{company}</b> (la persona empleadora) y <b>{name}</b>, número de empleado <b>{no}</b>
(la persona trabajadora), acuerdan el método de registro de la jornada laboral en los siguientes términos:</p>
<ol>
  <li>La jornada se registra de forma electrónica en la aplicación <i>Checkin</i>, instalada en el equipo del centro de trabajo.</li>
  <li>La persona trabajadora se identifica con su número de empleado y un PIN personal y confidencial, que no debe compartir.
      Cada persona registra únicamente su propia jornada.</li>
  <li>Se registran la hora de entrada, la salida y el regreso del periodo de comida, cuando lo haya, y la hora de salida.
      La hora la toma automáticamente el reloj del equipo y la persona trabajadora no la puede modificar.</li>
  <li>Los registros no se borran ni se modifican. Si hay un olvido o un error, un administrador lo corrige anulando el registro
      con un motivo y capturando uno nuevo con motivo. Cada corrección queda en una bitácora con el nombre de quien la hizo,
      la fecha y el motivo.</li>
  <li>La persona trabajadora puede consultar sus registros en el equipo de checado y pedir una copia de su reporte en cualquier momento.</li>
  <li>Los registros se conservan durante la relación de trabajo y al menos un año después de que termine, y se ponen a
      disposición de la autoridad laboral cuando los solicite.</li>
  <li>El sistema no usa datos biométricos ni de geolocalización. Los datos personales se tratan conforme al aviso de privacidad de la empresa.</li>
</ol>
<p>Fecha del acuerdo: <b>{date}</b></p>
<div class="firmas">
  <div class="firma">{name}<br>Persona trabajadora</div>
  <div class="firma">Nombre y firma<br>Representante de la persona empleadora</div>
</div>
</body></html>"#,
        name = esc(&w.name),
        no = esc(&w.employee_no),
        company = company,
        date = date,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(kind: &str, ts: &str) -> Punch {
        Punch {
            id: 0,
            worker_id: 1,
            employee_no: "1".into(),
            name: "Ana".into(),
            kind: kind.into(),
            work_date: ts[..10].into(),
            ts: ts.into(),
            manual: false,
            note: None,
            created_at: None,
            created_by: None,
            clock_anomaly: false,
            voided: false,
            void_reason: None,
            voided_by: None,
            voided_at: None,
        }
    }

    fn opts() -> Options<'static> {
        Options {
            from: "2027-01-01",
            to: "2027-01-31",
            worker_id: None,
            company: "Dinfatec",
            generated_by: "Admin",
            weekly_override: None,
            double_cap_override: None,
        }
    }

    #[test]
    fn computes_hours_minus_lunch() {
        let days = build_days(&[
            p(ENTRADA, "2026-11-03 08:00:00"),
            p(SALIDA_COMIDA, "2026-11-03 14:00:00"),
            p(REGRESO_COMIDA, "2026-11-03 15:00:00"),
            p(SALIDA, "2026-11-03 18:30:00"),
        ]);
        let d = days.values().next().unwrap();
        assert_eq!(d.lunch_minutes(), Some(60));
        assert_eq!(d.worked_minutes(), Some(9 * 60 + 30));
        assert!(d.complete());
    }

    #[test]
    fn ignores_voided_punches() {
        let mut bad = p(SALIDA, "2026-11-03 23:00:00");
        bad.voided = true;
        let days = build_days(&[p(ENTRADA, "2026-11-03 08:00:00"), bad, p(SALIDA, "2026-11-03 16:00:00")]);
        assert_eq!(days.values().next().unwrap().worked_minutes(), Some(8 * 60));
    }

    #[test]
    fn flags_missing_exit() {
        let days = build_days(&[p(ENTRADA, "2026-11-03 08:00:00")]);
        let d = days.values().next().unwrap();
        assert_eq!(d.worked_minutes(), None);
        assert_eq!(d.issues(), vec!["Sin salida"]);
    }

    #[test]
    fn weekly_overtime_2027() {
        // Semana del lunes 4 al sábado 9 de enero de 2027: 6 días de 9 h = 54 h. Jornada 2027 = 46 h.
        let mut ps = Vec::new();
        for day in 4..=9 {
            ps.push(p(ENTRADA, &format!("2027-01-{day:02} 08:00:00")));
            ps.push(p(SALIDA, &format!("2027-01-{day:02} 17:00:00")));
        }
        let days = build_days(&ps);
        let from = NaiveDate::from_ymd_opt(2027, 1, 1).unwrap();
        let to = NaiveDate::from_ymd_opt(2027, 1, 31).unwrap();
        let weeks = build_weeks(&days, &opts(), from, to);
        let w = weeks.values().next().unwrap();
        assert_eq!(w.limit_hours, 46.0);
        assert_eq!(w.worked, 54 * 60);
        assert_eq!(w.extra, 8 * 60);
        assert_eq!(w.double, 8 * 60);
        assert_eq!(w.triple, 0);
        assert!(!w.partial);
    }

    #[test]
    fn overtime_beyond_cap_is_triple() {
        let mut o = opts();
        o.weekly_override = Some(40.0);
        o.double_cap_override = Some(9.0);
        let mut ps = Vec::new();
        for day in 4..=8 {
            // 5 días de 11 h = 55 h → 15 h extra: 9 dobles + 6 triples.
            ps.push(p(ENTRADA, &format!("2027-01-{day:02} 07:00:00")));
            ps.push(p(SALIDA, &format!("2027-01-{day:02} 18:00:00")));
        }
        let days = build_days(&ps);
        let weeks = build_weeks(
            &days,
            &o,
            NaiveDate::from_ymd_opt(2027, 1, 1).unwrap(),
            NaiveDate::from_ymd_opt(2027, 1, 31).unwrap(),
        );
        let w = weeks.values().next().unwrap();
        assert_eq!((w.extra, w.double, w.triple), (15 * 60, 9 * 60, 6 * 60));
    }

    #[test]
    fn exports_xlsx_end_to_end() {
        let dir = std::env::temp_dir().join(format!("checkin-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let conn = db::open(&dir.join("t.db")).unwrap();
        let ana = db::create_worker(&conn, "admin:admin", "001", "Ana López", "1234", true).unwrap();
        db::create_worker(&conn, "admin:admin", "002", "Beto Ruiz", "5678", false).unwrap();
        for (k, ts) in [
            (ENTRADA, "2026-11-03T08:00"),
            (SALIDA_COMIDA, "2026-11-03T14:00"),
            (REGRESO_COMIDA, "2026-11-03T15:00"),
            (SALIDA, "2026-11-03T18:00"),
            (ENTRADA, "2026-11-04T08:10"),
        ] {
            db::add_manual_punch(&conn, "admin:admin", ana, k, ts, "captura de prueba").unwrap();
        }
        let wrong = db::add_manual_punch(&conn, "admin:admin", ana, SALIDA, "2026-11-04T23:59", "captura de prueba").unwrap();
        db::void_punch(&conn, "admin:admin", wrong.id, "hora equivocada").unwrap();
        assert!(db::authenticate_worker(&conn, "001", "0000").is_err());
        assert!(db::authenticate_worker(&conn, "001", "1234").is_ok());

        let integrity = db::verify_integrity(&conn).unwrap();
        assert!(integrity.ok, "{:?}", integrity.problems);
        let out = dir.join("reporte.xlsx");
        let mut o = opts();
        o.from = "2026-11-01";
        o.to = "2026-11-30";
        export(&conn, &o, &integrity, &out).unwrap();
        assert!(std::fs::metadata(&out).unwrap().len() > 1000);

        let html = consent_html("Dinfatec", &db::get_worker(&conn, ana).unwrap());
        assert!(html.contains("Ana López") && html.contains("132"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
