import { invoke } from "@tauri-apps/api/core";
import { save } from "@tauri-apps/plugin-dialog";
import { openPath, revealItemInDir } from "@tauri-apps/plugin-opener";

// ---------- Tipos ----------

type Kind = "entrada" | "salida_comida" | "regreso_comida" | "salida";

interface Worker {
  id: number;
  employee_no: string;
  name: string;
  active: boolean;
  created_at: string;
}

interface Punch {
  id: number;
  worker_id: number;
  employee_no: string;
  name: string;
  kind: Kind;
  work_date: string;
  ts: string;
  manual: boolean;
  note: string | null;
}

interface KioskStatus {
  worker: Worker;
  today: Punch[];
  next_actions: Kind[];
}

const KIND_LABEL: Record<Kind, string> = {
  entrada: "Entrada",
  salida_comida: "Salida a comer",
  regreso_comida: "Regreso de comida",
  salida: "Salida",
};

const KIND_ICON: Record<Kind, string> = {
  entrada: "→",
  salida_comida: "🍽",
  regreso_comida: "↩",
  salida: "←",
};

// ---------- Utilidades ----------

const $ = <T extends HTMLElement = HTMLElement>(sel: string, root: ParentNode = document) =>
  root.querySelector(sel) as T;

const app = $("#app");

function esc(s: unknown): string {
  return String(s ?? "").replace(/[&<>"']/g, (c) =>
    ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]!,
  );
}

const pad = (n: number) => String(n).padStart(2, "0");
const isoDate = (d: Date) => `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
const hhmm = (ts: string) => ts.slice(11, 16);
const fmtDate = (iso: string) => {
  const [y, m, d] = iso.split("-");
  return `${d}/${m}/${y}`;
};

function errMsg(e: unknown): string {
  return typeof e === "string" ? e : e instanceof Error ? e.message : JSON.stringify(e);
}

let toastTimer: number | undefined;
function toast(msg: string, kind: "ok" | "error" = "ok") {
  const t = $("#toast");
  t.textContent = msg;
  t.className = `show ${kind}`;
  clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => (t.className = ""), 3500);
}

function modal(html: string): { el: HTMLElement; close: () => void } {
  const root = $("#modal-root");
  root.innerHTML = `<div class="backdrop"><div class="modal">${html}</div></div>`;
  const el = $(".modal", root);
  const close = () => (root.innerHTML = "");
  $(".backdrop", root).addEventListener("mousedown", (e) => {
    if (e.target === e.currentTarget) close();
  });
  el.querySelectorAll("[data-close]").forEach((b) => b.addEventListener("click", close));
  (el.querySelector("input, select, button.primary") as HTMLElement | null)?.focus();
  return { el, close };
}

function confirmModal(title: string, body: string, okLabel = "Eliminar"): Promise<boolean> {
  return new Promise((resolve) => {
    const { el, close } = modal(`
      <h2>${esc(title)}</h2>
      <p>${esc(body)}</p>
      <div class="actions">
        <button class="ghost" data-cancel>Cancelar</button>
        <button class="danger" data-ok>${esc(okLabel)}</button>
      </div>`);
    $("[data-cancel]", el).onclick = () => (close(), resolve(false));
    $("[data-ok]", el).onclick = () => (close(), resolve(true));
  });
}

// ---------- Kiosco ----------

let clockTimer: number | undefined;
let idleTimer: number | undefined;

function stopTimers() {
  clearInterval(clockTimer);
  clearTimeout(idleTimer);
}

function renderKiosk() {
  stopTimers();
  app.innerHTML = `
    <div class="kiosk">
      <header class="kiosk-head">
        <div>
          <div class="clock" id="clock"></div>
          <div class="date" id="date"></div>
        </div>
        <button class="ghost small" id="admin-btn" title="Administración">⚙ Administración</button>
      </header>
      <main class="kiosk-body" id="kiosk-body"></main>
    </div>`;

  const tick = () => {
    const now = new Date();
    $("#clock").textContent = now.toLocaleTimeString("es-MX", { hour: "2-digit", minute: "2-digit", second: "2-digit" });
    const d = now.toLocaleDateString("es-MX", { weekday: "long", day: "numeric", month: "long", year: "numeric" });
    $("#date").textContent = d.charAt(0).toUpperCase() + d.slice(1);
  };
  tick();
  clockTimer = window.setInterval(tick, 1000);
  $("#admin-btn").onclick = openAdminLogin;
  kioskIdentifyStep();
}

function kioskIdentifyStep(error = "") {
  clearTimeout(idleTimer);
  const body = $("#kiosk-body");
  body.innerHTML = `
    <form class="card kiosk-card" id="id-form" autocomplete="off">
      <h1>Registro de asistencia</h1>
      <label>Número de empleado
        <input id="emp" inputmode="numeric" required autofocus />
      </label>
      <label>PIN
        <input id="pin" type="password" inputmode="numeric" maxlength="8" required />
      </label>
      <p class="error">${esc(error)}</p>
      <button class="primary big" type="submit">Continuar</button>
    </form>`;
  $<HTMLInputElement>("#emp").focus();
  $<HTMLFormElement>("#id-form").onsubmit = async (e) => {
    e.preventDefault();
    const employeeNo = $<HTMLInputElement>("#emp").value.trim();
    const pin = $<HTMLInputElement>("#pin").value;
    try {
      const status = await invoke<KioskStatus>("kiosk_identify", { employeeNo, pin });
      kioskActionStep(status, employeeNo, pin);
    } catch (err) {
      kioskIdentifyStep(errMsg(err));
    }
  };
}

function kioskActionStep(status: KioskStatus, employeeNo: string, pin: string) {
  const body = $("#kiosk-body");
  const timeline = (Object.keys(KIND_LABEL) as Kind[])
    .map((k) => {
      const p = status.today.find((x) => x.kind === k);
      return `<li class="${p ? "done" : ""}"><span>${KIND_LABEL[k]}</span><b>${p ? hhmm(p.ts) : "—"}</b></li>`;
    })
    .join("");

  const actions = status.next_actions.length
    ? status.next_actions
        .map(
          (k) =>
            `<button class="action ${k}" data-kind="${k}"><span class="icon">${KIND_ICON[k]}</span>${KIND_LABEL[k]}</button>`,
        )
        .join("")
    : `<p class="muted">Ya registraste tu salida de hoy. ¡Hasta mañana!</p>`;

  body.innerHTML = `
    <div class="card kiosk-card wide">
      <p class="muted">Hola,</p>
      <h1>${esc(status.worker.name)}</h1>
      <ul class="timeline">${timeline}</ul>
      <div class="action-row">${actions}</div>
      <button class="ghost" id="cancel">Cancelar</button>
    </div>`;

  $("#cancel").onclick = () => kioskIdentifyStep();
  body.querySelectorAll<HTMLButtonElement>("[data-kind]").forEach((btn) => {
    btn.onclick = async () => {
      body.querySelectorAll("button").forEach((b) => ((b as HTMLButtonElement).disabled = true));
      try {
        const p = await invoke<Punch>("kiosk_punch", { employeeNo, pin, kind: btn.dataset.kind });
        kioskDone(p);
      } catch (err) {
        kioskIdentifyStep(errMsg(err));
      }
    };
  });
  idleTimer = window.setTimeout(() => kioskIdentifyStep(), 20000);
}

function kioskDone(p: Punch) {
  clearTimeout(idleTimer);
  $("#kiosk-body").innerHTML = `
    <div class="card kiosk-card success">
      <div class="check">✓</div>
      <h1>${KIND_LABEL[p.kind]} registrada</h1>
      <p class="big-time">${hhmm(p.ts)}</p>
      <p>${esc(p.name)}</p>
    </div>`;
  idleTimer = window.setTimeout(() => kioskIdentifyStep(), 4000);
}

// ---------- Login de administrador ----------

function openAdminLogin() {
  const { el, close } = modal(`
    <h2>Administración</h2>
    <form id="login-form">
      <label>Contraseña<input type="password" id="admin-pass" required /></label>
      <p class="error" id="login-err"></p>
      <div class="actions">
        <button type="button" class="ghost" data-close>Cancelar</button>
        <button class="primary" type="submit">Entrar</button>
      </div>
    </form>`);
  $<HTMLInputElement>("#admin-pass", el).focus();
  $<HTMLFormElement>("#login-form", el).onsubmit = async (e) => {
    e.preventDefault();
    try {
      const r = await invoke<{ default_password: boolean }>("admin_login", {
        password: $<HTMLInputElement>("#admin-pass", el).value,
      });
      close();
      renderAdmin(r.default_password ? "ajustes" : "trabajadores");
      if (r.default_password) toast("Estás usando la contraseña por defecto. Cámbiala aquí.", "error");
    } catch (err) {
      $("#login-err", el).textContent = errMsg(err);
    }
  };
}

// ---------- Panel de administración ----------

type Tab = "trabajadores" | "checadas" | "reporte" | "ajustes";
const TABS: [Tab, string][] = [
  ["trabajadores", "Trabajadores"],
  ["checadas", "Checadas"],
  ["reporte", "Reporte Excel"],
  ["ajustes", "Ajustes"],
];

function renderAdmin(tab: Tab = "trabajadores") {
  stopTimers();
  app.innerHTML = `
    <div class="admin">
      <nav class="sidebar">
        <div class="brand">Checkin</div>
        ${TABS.map(([t, l]) => `<button class="tab ${t === tab ? "active" : ""}" data-tab="${t}">${l}</button>`).join("")}
        <div class="spacer"></div>
        <button class="ghost" id="exit-admin">← Volver al kiosco</button>
      </nav>
      <section class="content" id="content"></section>
    </div>`;
  app.querySelectorAll<HTMLButtonElement>("[data-tab]").forEach((b) => (b.onclick = () => renderAdmin(b.dataset.tab as Tab)));
  $("#exit-admin").onclick = async () => {
    await invoke("admin_logout");
    renderKiosk();
  };
  const content = $("#content");
  ({ trabajadores: viewWorkers, checadas: viewPunches, reporte: viewReport, ajustes: viewSettings })[tab](content);
}

// ----- Trabajadores -----

async function viewWorkers(c: HTMLElement) {
  c.innerHTML = `
    <h1>Trabajadores</h1>
    <form class="card form-row" id="new-worker" autocomplete="off">
      <label>No. empleado<input name="employeeNo" required /></label>
      <label class="grow">Nombre completo<input name="name" required /></label>
      <label>PIN (4–8 dígitos)<input name="pin" inputmode="numeric" pattern="\\d{4,8}" required /></label>
      <button class="primary" type="submit">+ Dar de alta</button>
    </form>
    <div class="toolbar">
      <label class="check"><input type="checkbox" id="show-inactive" /> Mostrar dados de baja</label>
    </div>
    <div class="card"><table id="workers-table"></table></div>`;

  const showInactive = $<HTMLInputElement>("#show-inactive");
  const load = async () => {
    try {
      const ws = await invoke<Worker[]>("list_workers", { includeInactive: showInactive.checked });
      $("#workers-table").innerHTML = `
        <thead><tr><th>No.</th><th>Nombre</th><th>Estado</th><th>Alta</th><th></th></tr></thead>
        <tbody>${
          ws.length
            ? ws
                .map(
                  (w) => `<tr class="${w.active ? "" : "inactive"}">
                    <td>${esc(w.employee_no)}</td><td>${esc(w.name)}</td>
                    <td><span class="badge ${w.active ? "ok" : "off"}">${w.active ? "Activo" : "Baja"}</span></td>
                    <td>${fmtDate(w.created_at.slice(0, 10))}</td>
                    <td class="right"><button class="ghost small" data-edit="${w.id}">Editar</button></td></tr>`,
                )
                .join("")
            : `<tr><td colspan="5" class="muted center">Aún no hay trabajadores. Da de alta el primero arriba.</td></tr>`
        }</tbody>`;
      c.querySelectorAll<HTMLButtonElement>("[data-edit]").forEach(
        (b) => (b.onclick = () => editWorker(ws.find((w) => w.id === Number(b.dataset.edit))!, load)),
      );
    } catch (err) {
      toast(errMsg(err), "error");
    }
  };
  showInactive.onchange = load;

  const form = $<HTMLFormElement>("#new-worker");
  form.onsubmit = async (e) => {
    e.preventDefault();
    const fd = new FormData(form);
    try {
      await invoke("create_worker", {
        employeeNo: fd.get("employeeNo"),
        name: fd.get("name"),
        pin: fd.get("pin"),
      });
      toast(`${fd.get("name")} dado de alta.`);
      form.reset();
      (form.elements.namedItem("employeeNo") as HTMLInputElement).focus();
      load();
    } catch (err) {
      toast(errMsg(err), "error");
    }
  };
  load();
}

function editWorker(w: Worker, onSaved: () => void) {
  const { el, close } = modal(`
    <h2>Editar trabajador</h2>
    <form id="edit-form" autocomplete="off">
      <label>No. empleado<input name="employeeNo" value="${esc(w.employee_no)}" required /></label>
      <label>Nombre completo<input name="name" value="${esc(w.name)}" required /></label>
      <label>Nuevo PIN <span class="muted">(déjalo vacío para no cambiarlo)</span>
        <input name="pin" inputmode="numeric" pattern="\\d{4,8}" />
      </label>
      <label class="check"><input type="checkbox" name="active" ${w.active ? "checked" : ""}/> Activo (puede checar)</label>
      <p class="error" id="edit-err"></p>
      <div class="actions">
        <button type="button" class="ghost" data-close>Cancelar</button>
        <button class="primary" type="submit">Guardar</button>
      </div>
    </form>`);
  const form = $<HTMLFormElement>("#edit-form", el);
  form.onsubmit = async (e) => {
    e.preventDefault();
    const fd = new FormData(form);
    try {
      await invoke("update_worker", {
        id: w.id,
        employeeNo: fd.get("employeeNo"),
        name: fd.get("name"),
        active: fd.get("active") === "on",
        pin: (fd.get("pin") as string) || null,
      });
      close();
      toast("Cambios guardados.");
      onSaved();
    } catch (err) {
      $("#edit-err", el).textContent = errMsg(err);
    }
  };
}

// ----- Checadas -----

async function workerOptions(includeAll: string | null, includeInactive = true): Promise<string> {
  const ws = await invoke<Worker[]>("list_workers", { includeInactive });
  return (
    (includeAll !== null ? `<option value="">${esc(includeAll)}</option>` : "") +
    ws.map((w) => `<option value="${w.id}">${esc(w.employee_no)} · ${esc(w.name)}${w.active ? "" : " (baja)"}</option>`).join("")
  );
}

async function viewPunches(c: HTMLElement) {
  const today = isoDate(new Date());
  c.innerHTML = `
    <h1>Checadas</h1>
    <div class="card form-row">
      <label>Desde<input type="date" id="p-from" value="${today}" /></label>
      <label>Hasta<input type="date" id="p-to" value="${today}" /></label>
      <label class="grow">Trabajador<select id="p-worker"></select></label>
      <button class="primary" id="p-add">+ Checada manual</button>
    </div>
    <div class="card"><table id="punch-table"></table></div>`;

  try {
    $("#p-worker").innerHTML = await workerOptions("Todos");
  } catch (err) {
    toast(errMsg(err), "error");
  }

  const load = async () => {
    try {
      const wid = $<HTMLSelectElement>("#p-worker").value;
      const ps = await invoke<Punch[]>("list_punches", {
        from: $<HTMLInputElement>("#p-from").value,
        to: $<HTMLInputElement>("#p-to").value,
        workerId: wid ? Number(wid) : null,
      });
      $("#punch-table").innerHTML = `
        <thead><tr><th>Fecha</th><th>Hora</th><th>No.</th><th>Nombre</th><th>Tipo</th><th>Nota</th><th></th></tr></thead>
        <tbody>${
          ps.length
            ? ps
                .map(
                  (p) => `<tr>
                  <td>${fmtDate(p.work_date)}</td><td>${hhmm(p.ts)}</td>
                  <td>${esc(p.employee_no)}</td><td>${esc(p.name)}</td>
                  <td><span class="badge ${p.kind}">${KIND_LABEL[p.kind]}</span>${p.manual ? ' <span class="badge off">manual</span>' : ""}</td>
                  <td class="muted">${esc(p.note)}</td>
                  <td class="right"><button class="ghost small danger-text" data-del="${p.id}">Eliminar</button></td></tr>`,
                )
                .join("")
            : `<tr><td colspan="7" class="muted center">Sin checadas en este rango.</td></tr>`
        }</tbody>`;
      c.querySelectorAll<HTMLButtonElement>("[data-del]").forEach((b) => {
        b.onclick = async () => {
          const p = ps.find((x) => x.id === Number(b.dataset.del))!;
          const ok = await confirmModal(
            "Eliminar checada",
            `¿Eliminar la ${KIND_LABEL[p.kind].toLowerCase()} de ${p.name} del ${fmtDate(p.work_date)} a las ${hhmm(p.ts)}?`,
          );
          if (!ok) return;
          try {
            await invoke("delete_punch", { id: p.id });
            toast("Checada eliminada.");
            load();
          } catch (err) {
            toast(errMsg(err), "error");
          }
        };
      });
    } catch (err) {
      toast(errMsg(err), "error");
    }
  };

  ["#p-from", "#p-to", "#p-worker"].forEach((s) => ($(s).onchange = load));
  $("#p-add").onclick = () => manualPunch(load);
  load();
}

async function manualPunch(onSaved: () => void) {
  const now = new Date();
  const local = `${isoDate(now)}T${pad(now.getHours())}:${pad(now.getMinutes())}`;
  const opts = await workerOptions(null, false);
  const { el, close } = modal(`
    <h2>Checada manual</h2>
    <p class="muted">Para olvidos o correcciones. Queda marcada como manual en el reporte.</p>
    <form id="manual-form">
      <label>Trabajador<select name="workerId" required>${opts}</select></label>
      <label>Tipo<select name="kind">${(Object.keys(KIND_LABEL) as Kind[])
        .map((k) => `<option value="${k}">${KIND_LABEL[k]}</option>`)
        .join("")}</select></label>
      <label>Fecha y hora<input type="datetime-local" name="ts" value="${local}" required /></label>
      <label>Nota <span class="muted">(opcional)</span><input name="note" placeholder="Ej. olvidó checar" /></label>
      <p class="error" id="manual-err"></p>
      <div class="actions">
        <button type="button" class="ghost" data-close>Cancelar</button>
        <button class="primary" type="submit">Guardar</button>
      </div>
    </form>`);
  const form = $<HTMLFormElement>("#manual-form", el);
  form.onsubmit = async (e) => {
    e.preventDefault();
    const fd = new FormData(form);
    try {
      await invoke("add_manual_punch", {
        workerId: Number(fd.get("workerId")),
        kind: fd.get("kind"),
        ts: fd.get("ts"),
        note: fd.get("note") || null,
      });
      close();
      toast("Checada registrada.");
      onSaved();
    } catch (err) {
      $("#manual-err", el).textContent = errMsg(err);
    }
  };
}

// ----- Reporte -----

function presetRange(preset: string): [string, string] {
  const now = new Date();
  const y = now.getFullYear();
  const m = now.getMonth();
  switch (preset) {
    case "semana": {
      const d = new Date(now);
      const dow = (d.getDay() + 6) % 7; // lunes = 0
      d.setDate(d.getDate() - dow);
      return [isoDate(d), isoDate(now)];
    }
    case "quincena":
      return now.getDate() <= 15
        ? [isoDate(new Date(y, m, 1)), isoDate(new Date(y, m, 15))]
        : [isoDate(new Date(y, m, 16)), isoDate(new Date(y, m + 1, 0))];
    case "mes":
      return [isoDate(new Date(y, m, 1)), isoDate(new Date(y, m + 1, 0))];
    case "mes-anterior":
      return [isoDate(new Date(y, m - 1, 1)), isoDate(new Date(y, m, 0))];
    case "anio":
      return [isoDate(new Date(y, 0, 1)), isoDate(now)];
    default:
      return [isoDate(now), isoDate(now)];
  }
}

async function viewReport(c: HTMLElement) {
  const [from, to] = presetRange("mes");
  c.innerHTML = `
    <h1>Reporte de asistencia</h1>
    <div class="card">
      <p class="muted">Rangos rápidos</p>
      <div class="chips">
        <button class="chip" data-preset="semana">Esta semana</button>
        <button class="chip" data-preset="quincena">Quincena actual</button>
        <button class="chip active" data-preset="mes">Este mes</button>
        <button class="chip" data-preset="mes-anterior">Mes anterior</button>
        <button class="chip" data-preset="anio">Año a la fecha</button>
      </div>
      <div class="form-row">
        <label>Desde<input type="date" id="r-from" value="${from}" /></label>
        <label>Hasta<input type="date" id="r-to" value="${to}" /></label>
        <label class="grow">Trabajador<select id="r-worker"></select></label>
      </div>
      <p class="muted small-text">El archivo trae dos hojas: <b>Detalle</b> (una fila por trabajador y día con entrada,
        comida, regreso, salida y horas trabajadas) y <b>Resumen</b> (totales por trabajador en el periodo).</p>
      <button class="primary big" id="r-go">Generar Excel</button>
      <div id="r-result"></div>
    </div>`;

  try {
    $("#r-worker").innerHTML = await workerOptions("Todos los trabajadores");
  } catch (err) {
    toast(errMsg(err), "error");
  }

  c.querySelectorAll<HTMLButtonElement>("[data-preset]").forEach((b) => {
    b.onclick = () => {
      const [f, t] = presetRange(b.dataset.preset!);
      $<HTMLInputElement>("#r-from").value = f;
      $<HTMLInputElement>("#r-to").value = t;
      c.querySelectorAll(".chip").forEach((x) => x.classList.toggle("active", x === b));
    };
  });
  ["#r-from", "#r-to"].forEach((s) => ($(s).oninput = () => c.querySelectorAll(".chip").forEach((x) => x.classList.remove("active"))));

  $("#r-go").onclick = async () => {
    const from = $<HTMLInputElement>("#r-from").value;
    const to = $<HTMLInputElement>("#r-to").value;
    const wid = $<HTMLSelectElement>("#r-worker").value;
    if (!from || !to) return toast("Elige las dos fechas.", "error");
    if (to < from) return toast("La fecha final es anterior a la inicial.", "error");

    const path = await save({
      title: "Guardar reporte",
      defaultPath: `asistencia_${from}_al_${to}.xlsx`,
      filters: [{ name: "Excel", extensions: ["xlsx"] }],
    });
    if (!path) return;
    try {
      const saved = await invoke<string>("export_report", { from, to, workerId: wid ? Number(wid) : null, path });
      $("#r-result").innerHTML = `
        <div class="result">
          <span>✓ Reporte guardado en <code>${esc(saved)}</code></span>
          <div>
            <button class="primary small" id="r-open">Abrir</button>
            <button class="ghost small" id="r-reveal">Mostrar en carpeta</button>
          </div>
        </div>`;
      $("#r-open").onclick = () => openPath(saved).catch((e) => toast(errMsg(e), "error"));
      $("#r-reveal").onclick = () => revealItemInDir(saved).catch((e) => toast(errMsg(e), "error"));
    } catch (err) {
      toast(errMsg(err), "error");
    }
  };
}

// ----- Ajustes -----

async function viewSettings(c: HTMLElement) {
  let dbPath = "";
  try {
    dbPath = await invoke<string>("db_location");
  } catch (err) {
    toast(errMsg(err), "error");
  }
  c.innerHTML = `
    <h1>Ajustes</h1>
    <form class="card narrow" id="pass-form">
      <h2>Contraseña de administrador</h2>
      <label>Contraseña actual<input type="password" name="current" required /></label>
      <label>Nueva contraseña<input type="password" name="next" minlength="4" required /></label>
      <label>Confirmar nueva contraseña<input type="password" name="confirm" minlength="4" required /></label>
      <button class="primary" type="submit">Cambiar contraseña</button>
    </form>
    <div class="card narrow">
      <h2>Base de datos</h2>
      <p class="muted">Todo se guarda en este archivo SQLite. Respáldalo con regularidad.</p>
      <code class="block">${esc(dbPath)}</code>
      <button class="ghost small" id="reveal-db">Mostrar en carpeta</button>
    </div>`;
  $("#reveal-db").onclick = () => revealItemInDir(dbPath).catch((e) => toast(errMsg(e), "error"));
  const form = $<HTMLFormElement>("#pass-form");
  form.onsubmit = async (e) => {
    e.preventDefault();
    const fd = new FormData(form);
    if (fd.get("next") !== fd.get("confirm")) return toast("Las contraseñas nuevas no coinciden.", "error");
    try {
      await invoke("admin_change_password", { current: fd.get("current"), newPassword: fd.get("next") });
      form.reset();
      toast("Contraseña actualizada.");
    } catch (err) {
      toast(errMsg(err), "error");
    }
  };
}

// ---------- Inicio ----------

window.addEventListener("DOMContentLoaded", renderKiosk);
