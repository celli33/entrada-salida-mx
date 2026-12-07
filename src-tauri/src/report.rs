use crate::db::{self, Punch, Res, Worker, ENTRADA, REGRESO_COMIDA, SALIDA, SALIDA_COMIDA, TS_FMT};
use chrono::{Datelike, NaiveDate, NaiveDateTime, Timelike, Weekday};
use rusqlite::Connection;
use rust_xlsxwriter::{Color, ExcelDateTime, Format, FormatAlign, FormatBorder, Formula, Workbook, Worksheet};
use std::collections::BTreeMap;
use std::path::Path;

/// Un día de un trabajador, ya resumido.
struct Day {
    date: NaiveDate,
    entrada: Option<NaiveDateTime>,
    salida_comida: Option<NaiveDateTime>,
    regreso_comida: Option<NaiveDateTime>,
    salida: Option<NaiveDateTime>,
    manual: bool,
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

    fn complete(&self) -> bool {
        self.issues().is_empty() && self.worked_minutes().is_some()
    }
}

fn build_days(punches: &[Punch]) -> BTreeMap<(i64, String), Day> {
    let mut days: BTreeMap<(i64, String), Day> = BTreeMap::new();
    for p in punches {
        let Ok(ts) = NaiveDateTime::parse_from_str(&p.ts, TS_FMT) else { continue };
        let Ok(date) = NaiveDate::parse_from_str(&p.work_date, "%Y-%m-%d") else { continue };
        let d = days.entry((p.worker_id, p.work_date.clone())).or_insert(Day {
            date,
            entrada: None,
            salida_comida: None,
            regreso_comida: None,
            salida: None,
            manual: false,
        });
        d.manual |= p.manual;
        // Si hay duplicados: primera entrada, última salida, primera salida/regreso de comida.
        let slot = match p.kind.as_str() {
            ENTRADA => &mut d.entrada,
            SALIDA_COMIDA => &mut d.salida_comida,
            REGRESO_COMIDA => &mut d.regreso_comida,
            SALIDA => {
                if d.salida.map_or(true, |s| ts > s) {
                    d.salida = Some(ts);
                }
                continue;
            }
            _ => continue,
        };
        if slot.map_or(true, |s| ts < s) {
            *slot = Some(ts);
        }
    }
    days
}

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
    ws.set_row_height(row, 30).map_err(x)?;
    Ok(())
}

pub fn export(
    conn: &Connection,
    from: &str,
    to: &str,
    worker_id: Option<i64>,
    path: &Path,
) -> Res<()> {
    let from_d = NaiveDate::parse_from_str(from, "%Y-%m-%d").map_err(|_| "Fecha inicial inválida.".to_string())?;
    let to_d = NaiveDate::parse_from_str(to, "%Y-%m-%d").map_err(|_| "Fecha final inválida.".to_string())?;
    if to_d < from_d {
        return Err("La fecha final es anterior a la inicial.".into());
    }

    let punches = db::list_punches(conn, from, to, worker_id)?;
    let workers: BTreeMap<i64, Worker> = db::list_workers(conn, true)?
        .into_iter()
        .filter(|w| worker_id.map_or(true, |id| w.id == id))
        .map(|w| (w.id, w))
        .collect();
    let days = build_days(&punches);
    let period = format!("Periodo: {} al {}", from_d.format("%d/%m/%Y"), to_d.format("%d/%m/%Y"));
    let f = formats();

    let mut wb = Workbook::new();

    // ---------- Hoja 1: Detalle diario ----------
    let ws = wb.add_worksheet().set_name("Detalle").map_err(x)?;
    ws.write_string_with_format(0, 0, "Detalle de asistencia", &f.title).map_err(x)?;
    ws.write_string(1, 0, &period).map_err(x)?;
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
        ("Observaciones", 36.0),
    ];
    let hr = 3;
    write_headers(ws, hr, &headers, &f)?;

    // Ordenar por fecha y luego por nombre.
    let mut ordered: Vec<(&(i64, String), &Day)> = days.iter().collect();
    ordered.sort_by(|a, b| {
        a.1.date.cmp(&b.1.date).then_with(|| {
            let na = workers.get(&a.0 .0).map(|w| w.name.as_str()).unwrap_or("");
            let nb = workers.get(&b.0 .0).map(|w| w.name.as_str()).unwrap_or("");
            na.cmp(nb)
        })
    });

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
        if d.manual {
            obs.push("Incluye checada manual");
        }
        let fmt = if d.issues().is_empty() { &f.text } else { &f.warn };
        ws.write_string_with_format(row, 10, obs.join(", "), fmt).map_err(x)?;
        row += 1;
    }
    if row == hr + 1 {
        ws.write_string(row, 0, "No hay checadas en el periodo seleccionado.").map_err(x)?;
    } else {
        ws.autofilter(hr, 0, row - 1, (headers.len() - 1) as u16).map_err(x)?;
    }
    ws.set_freeze_panes(hr + 1, 0).map_err(x)?;

    // ---------- Hoja 2: Resumen por trabajador ----------
    let ws = wb.add_worksheet().set_name("Resumen").map_err(x)?;
    ws.write_string_with_format(0, 0, "Resumen por trabajador", &f.title).map_err(x)?;
    ws.write_string(1, 0, &period).map_err(x)?;
    let headers = [
        ("No. empleado", 12.0),
        ("Nombre", 30.0),
        ("Días con registro", 11.0),
        ("Días completos", 11.0),
        ("Días incompletos", 11.0),
        ("Horas trabajadas", 12.0),
        ("Tiempo de comida", 12.0),
        ("Promedio diario", 12.0),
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

        ws.write_string_with_format(row, 0, &w.employee_no, &f.number).map_err(x)?;
        ws.write_string_with_format(row, 1, &w.name, &f.text).map_err(x)?;
        ws.write_number_with_format(row, 2, total_days, &f.number).map_err(x)?;
        ws.write_number_with_format(row, 3, complete, &f.number).map_err(x)?;
        ws.write_number_with_format(row, 4, total_days - complete, &f.number).map_err(x)?;
        ws.write_number_with_format(row, 5, as_day_fraction(worked), &f.duration).map_err(x)?;
        ws.write_number_with_format(row, 6, as_day_fraction(lunch), &f.duration).map_err(x)?;
        write_opt_duration(ws, row, 7, (days_with_hours > 0).then(|| worked / days_with_hours), &f)?;
        row += 1;
    }

    if row > first {
        let last = row; // fila de Excel (1-based) de la última fila de datos
        ws.write_string_with_format(row, 0, "", &f.total_label).map_err(x)?;
        ws.write_string_with_format(row, 1, "TOTAL", &f.total_label).map_err(x)?;
        for (col, letter, fmt) in [
            (2u16, "C", &f.total_number),
            (3, "D", &f.total_number),
            (4, "E", &f.total_number),
            (5, "F", &f.total_duration),
            (6, "G", &f.total_duration),
        ] {
            let formula = Formula::new(format!("=SUM({letter}{}:{letter}{last})", first + 1));
            ws.write_formula_with_format(row, col, formula, fmt).map_err(x)?;
        }
        ws.write_blank(row, 7, &f.total_duration).map_err(x)?;
    } else {
        ws.write_string(row, 0, "No hay trabajadores en el periodo seleccionado.").map_err(x)?;
    }
    ws.set_freeze_panes(hr + 1, 0).map_err(x)?;

    wb.save(path).map_err(x)?;
    Ok(())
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
    fn exports_xlsx_end_to_end() {
        let dir = std::env::temp_dir().join(format!("checkin-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let conn = db::open(&dir.join("t.db")).unwrap();
        let ana = db::create_worker(&conn, "001", "Ana López", "1234").unwrap();
        db::create_worker(&conn, "002", "Beto Ruiz", "5678").unwrap();
        for (k, ts) in [
            (ENTRADA, "2026-11-03T08:00"),
            (SALIDA_COMIDA, "2026-11-03T14:00"),
            (REGRESO_COMIDA, "2026-11-03T15:00"),
            (SALIDA, "2026-11-03T18:00"),
            (ENTRADA, "2026-11-04T08:10"),
        ] {
            db::add_manual_punch(&conn, ana, k, ts, None).unwrap();
        }
        assert!(db::authenticate_worker(&conn, "001", "0000").is_err());
        assert!(db::authenticate_worker(&conn, "001", "1234").is_ok());
        let out = dir.join("reporte.xlsx");
        export(&conn, "2026-11-01", "2026-11-30", None, &out).unwrap();
        assert!(std::fs::metadata(&out).unwrap().len() > 1000);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn flags_missing_exit() {
        let days = build_days(&[p(ENTRADA, "2026-11-03 08:00:00")]);
        let d = days.values().next().unwrap();
        assert_eq!(d.worked_minutes(), None);
        assert_eq!(d.issues(), vec!["Sin salida"]);
    }
}
