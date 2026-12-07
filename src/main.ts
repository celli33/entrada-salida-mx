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
  consent_at: string | null;
  terminated_at: string | null;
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
  created_at: string | null;
  created_by: string | null;
  clock_anomaly: boolean;
  voided: boolean;
  void_reason: string | null;
  voided_by: string | null;
  voided_at: string | null;
}

interface Admin {
  id: number;
  username: string;
  name: string;
  active: boolean;
  created_at: string;
}

interface Integrity {
  ok: boolean;
  events: number;
  last_hash: string;
  problems: string[];
  checked_at: string;
}

interface AuditEntry {
  id: number;
  at: string;
  actor: string;
  action: string;
  entity: string;
  entity_id: number | null;
  details: string;
  hash: string;
}

interface KioskStatus {
  worker: Worker;
  today: Punch[];
  next_actions: Kind[];
}

interface Settings {
  company: string;
  weekly_override: number | null;
  double_cap_override: number | null;
  calendar: [number, number, number][];
  db_path: string;
  backups: { folder: string; last: string | null; count: number };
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
  const [y, m, d] = iso.slice(0, 10).split("-");
  return `${d}/${m}/${y}`;
};
const fmtUtc = (utc: string) =>
  new Date(utc).toLocaleString("es-MX", { day: "2-digit", month: "2-digit", year: "numeric", hour: "2-digit", minute: "2-digit" });
const daysAgo = (n: number) => {
  const d = new Date();
  d.setDate(d.getDate() - n);
  return isoDate(d);
};

function actorLabel(actor: string | null): string {
  if (!actor) return "";
  const [kind, who] = actor.split(":");
  if (kind === "admin") return who;
  if (kind === "kiosco") return `Kiosco (${who})`;
  return actor;
}

function errMsg(e: unknown): string {
  return typeof e === "string" ? e : e instanceof Error ? e.message : JSON.stringify(e);
}

let toastTimer: number | undefined;
function toast(msg: string, kind: "ok" | "error" = "ok") {
  const t = $("#toast");
  t.textContent = msg;
  t.className = `show ${kind}`;
  clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => (t.className = ""), 4000);
}

function modal(html: string, wide = false): { el: HTMLElement; close: () => void } {
  const root = $("#modal-root");
  root.innerHTML = `<div class="backdrop"><div class="modal ${wide ? "wide" : ""}">${html}</div></div>`;
  const el = $(".modal", root);
  const close = () => (root.innerHTML = "");
  $(".backdrop", root).addEventListener("mousedown", (e) => {
    if (e.target === e.currentTarget) close();
  });
  el.querySelectorAll("[data-close]").forEach((b) => b.addEventListener("click", close));
  (el.querySelector("input:not([type=checkbox]), select, textarea") as HTMLElement | null)?.focus();
  return { el, close };
}

/** Pide un motivo obligatorio. Devuelve null si se cancela. */
function reasonModal(title: string, body: string, okLabel: string): Promise<string | null> {
  return new Promise((resolve) => {
    const { el, close } = modal(`
      <h2>${esc(title)}</h2>
      <p>${esc(body)}</p>
      <form id="reason-form">
        <label>Motivo <span class="muted">(obligatorio, queda en la bitácora)</span>
          <textarea name="reason" rows="3" minlength="5" required></textarea>
        </label>
        <div class="actions">
          <button type="button" class="ghost" data-cancel>Cancelar</button>
          <button class="danger" type="submit">${esc(okLabel)}</button>
        </div>
      </form>`);
    $("[data-cancel]", el).onclick = () => (close(), resolve(null));
    $<HTMLFormElement>("#reason-form", el).onsubmit = (e) => {
      e.preventDefault();
      const r = (new FormData(e.target as HTMLFormElement).get("reason") as string).trim();
      close();
      resolve(r);
    };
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

function resetIdle(ms: number) {
  clearTimeout(idleTimer);
  idleTimer = window.setTimeout(() => {
    $("#modal-root").innerHTML = "";
    kioskIdentifyStep();
  }, ms);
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
      <div class="kiosk-foot">
        <button class="ghost" id="mine">Mis checadas</button>
        <button class="ghost" id="cancel">Cancelar</button>
      </div>
    </div>`;

  $("#cancel").onclick = () => kioskIdentifyStep();
  $("#mine").onclick = () => kioskMyPunches(employeeNo, pin);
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
  resetIdle(20000);
}

async function kioskMyPunches(employeeNo: string, pin: string) {
  try {
    const ps = await invoke<Punch[]>("kiosk_my_punches", { employeeNo, pin });
    const rows = ps.length
      ? ps
          .slice()
          .reverse()
          .map(
            (p) => `<tr class="${p.voided ? "voided" : ""}">
              <td>${fmtDate(p.work_date)}</td><td>${hhmm(p.ts)}</td>
              <td>${KIND_LABEL[p.kind]}</td>
              <td class="muted">${p.voided ? `Anulada: ${esc(p.void_reason)}` : p.manual ? `Manual: ${esc(p.note)}` : ""}</td></tr>`,
          )
          .join("")
      : `<tr><td colspan="4" class="muted center">Sin checadas en los últimos 31 días.</td></tr>`;
    modal(
      `<h2>Mis checadas · últimos 31 días</h2>
       <div class="table-scroll"><table>
         <thead><tr><th>Fecha</th><th>Hora</th><th>Tipo</th><th>Nota</th></tr></thead>
         <tbody>${rows}</tbody>
       </table></div>
       <p class="muted small-text">Si algo no coincide, avisa a tu supervisor. Puedes pedir una copia de tu reporte.</p>
       <div class="actions"><button class="primary" data-close>Cerrar</button></div>`,
      true,
    );
    resetIdle(60000);
  } catch (err) {
    kioskIdentifyStep(errMsg(err));
  }
}

function kioskDone(p: Punch) {
  $("#kiosk-body").innerHTML = `
    <div class="card kiosk-card success">
      <div class="success-icon">✓</div>
      <h1>${KIND_LABEL[p.kind]} registrada</h1>
      <p class="big-time">${hhmm(p.ts)}</p>
      <p>${esc(p.name)}</p>
    </div>`;
  resetIdle(4000);
}

// ---------- Sesión de administrador ----------

let currentAdmin: Admin | null = null;
let integrity: Integrity | null = null;

function openAdminLogin() {
  const { el, close } = modal(`
    <h2>Administración</h2>
    <form id="login-form" autocomplete="off">
      <label>Usuario<input id="admin-user" required /></label>
      <label>Contraseña<input type="password" id="admin-pass" required /></label>
      <p class="error" id="login-err"></p>
      <div class="actions">
        <button type="button" class="ghost" data-close>Cancelar</button>
        <button class="primary" type="submit">Entrar</button>
      </div>
    </form>`);
  $<HTMLInputElement>("#admin-user", el).focus();
  $<HTMLFormElement>("#login-form", el).onsubmit = async (e) => {
    e.preventDefault();
    try {
      const r = await invoke<{ admin: Admin; default_password: boolean; integrity: Integrity }>("admin_login", {
        username: $<HTMLInputElement>("#admin-user", el).value,
        password: $<HTMLInputElement>("#admin-pass", el).value,
      });
      close();
      currentAdmin = r.admin;
      integrity = r.integrity;
      if (r.default_password) {
        renderAdmin("ajustes");
        toast("Estás usando la contraseña inicial. Cámbiala antes de continuar.", "error");
      } else {
        renderAdmin(r.integrity.ok ? "trabajadores" : "bitacora");
      }
    } catch (err) {
      $("#login-err", el).textContent = errMsg(err);
    }
  };
}

// ---------- Panel de administración ----------

type Tab = "trabajadores" | "checadas" | "reporte" | "bitacora" | "administradores" | "ajustes";
const TABS: [Tab, string][] = [
  ["trabajadores", "Trabajadores"],
  ["checadas", "Checadas"],
  ["reporte", "Reporte Excel"],
  ["bitacora", "Bitácora"],
  ["administradores", "Administradores"],
  ["ajustes", "Ajustes"],
];

function integrityBanner(): string {
  if (!integrity || integrity.ok) return "";
  return `<div class="banner bad">
    <b>⚠ Se detectaron alteraciones en la base de datos.</b>
    Alguien modificó el archivo por fuera de la aplicación. Revisa el detalle en <a href="#" data-goto="bitacora">Bitácora</a>.
  </div>`;
}

function renderAdmin(tab: Tab = "trabajadores") {
  stopTimers();
  app.innerHTML = `
    <div class="admin">
      <nav class="sidebar">
        <div class="brand">Checkin</div>
        ${TABS.map(([t, l]) => `<button class="tab ${t === tab ? "active" : ""}" data-tab="${t}">${l}</button>`).join("")}
        <div class="spacer"></div>
        <div class="who">Sesión: <b>${esc(currentAdmin?.name)}</b><br><span class="muted">${esc(currentAdmin?.username)}</span></div>
        <button class="ghost" id="exit-admin">← Salir al kiosco</button>
      </nav>
      <section class="content"><div id="banner">${integrityBanner()}</div><div id="content"></div></section>
    </div>`;
  app.querySelectorAll<HTMLButtonElement>("[data-tab]").forEach((b) => (b.onclick = () => renderAdmin(b.dataset.tab as Tab)));
  app.querySelectorAll<HTMLElement>("[data-goto]").forEach(
    (a) => (a.onclick = (e) => (e.preventDefault(), renderAdmin(a.dataset.goto as Tab))),
  );
  $("#exit-admin").onclick = async () => {
    await invoke("admin_logout");
    currentAdmin = null;
    renderKiosk();
  };
  const views: Record<Tab, (c: HTMLElement) => void> = {
    trabajadores: viewWorkers,
    checadas: viewPunches,
    reporte: viewReport,
    bitacora: viewAudit,
    administradores: viewAdmins,
    ajustes: viewSettings,
  };
  views[tab]($("#content"));
}

// ----- Trabajadores -----

async function openConsent(id: number) {
  try {
    const path = await invoke<string>("consent_document", { id });
    await openPath(path);
  } catch (err) {
    toast(errMsg(err), "error");
  }
}

async function viewWorkers(c: HTMLElement) {
  c.innerHTML = `
    <h1>Trabajadores</h1>
    <form class="card" id="new-worker" autocomplete="off">
      <div class="form-row">
        <label>No. empleado<input name="employeeNo" required /></label>
        <label class="grow">Nombre completo<input name="name" required /></label>
        <label>PIN (4–8 dígitos)<input name="pin" inputmode="numeric" pattern="\\d{4,8}" required /></label>
      </div>
      <label class="check"><input type="checkbox" name="consent" />
        El trabajador firmó la constancia de acuerdo sobre el método de registro (art. 132 fr. XXXIV LFT)</label>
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
        <thead><tr><th>No.</th><th>Nombre</th><th>Estado</th><th>Alta</th><th>Acuerdo de registro</th><th></th></tr></thead>
        <tbody>${
          ws.length
            ? ws
                .map((w) => {
                  const retain = w.terminated_at
                    ? (() => {
                        const d = new Date(w.terminated_at + "T00:00:00");
                        d.setFullYear(d.getFullYear() + 1);
                        return `<div class="muted small-text">Baja ${fmtDate(w.terminated_at)} · conservar registros hasta ${fmtDate(isoDate(d))}</div>`;
                      })()
                    : "";
                  const consent = w.consent_at
                    ? `<span class="badge ok">Firmado ${fmtDate(w.consent_at)}</span>`
                    : `<span class="badge warn">Pendiente</span> <button class="link" data-consent="${w.id}">Registrar firma</button>`;
                  return `<tr class="${w.active ? "" : "inactive"}">
                    <td>${esc(w.employee_no)}</td><td>${esc(w.name)}${retain}</td>
                    <td><span class="badge ${w.active ? "ok" : "off"}">${w.active ? "Activo" : "Baja"}</span></td>
                    <td>${fmtDate(w.created_at)}</td>
                    <td>${consent}</td>
                    <td class="right nowrap">
                      <button class="ghost small" data-doc="${w.id}">Constancia</button>
                      <button class="ghost small" data-edit="${w.id}">Editar</button>
                    </td></tr>`;
                })
                .join("")
            : `<tr><td colspan="6" class="muted center">Aún no hay trabajadores. Da de alta el primero arriba.</td></tr>`
        }</tbody>`;
      c.querySelectorAll<HTMLButtonElement>("[data-edit]").forEach(
        (b) => (b.onclick = () => editWorker(ws.find((w) => w.id === Number(b.dataset.edit))!, load)),
      );
      c.querySelectorAll<HTMLButtonElement>("[data-doc]").forEach((b) => (b.onclick = () => openConsent(Number(b.dataset.doc))));
      c.querySelectorAll<HTMLButtonElement>("[data-consent]").forEach((b) => {
        b.onclick = async () => {
          try {
            await invoke("record_consent", { id: Number(b.dataset.consent) });
            toast("Firma del acuerdo registrada.");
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
  showInactive.onchange = load;

  const form = $<HTMLFormElement>("#new-worker");
  form.onsubmit = async (e) => {
    e.preventDefault();
    const fd = new FormData(form);
    try {
      const id = await invoke<number>("create_worker", {
        employeeNo: fd.get("employeeNo"),
        name: fd.get("name"),
        pin: fd.get("pin"),
        consent: fd.get("consent") === "on",
      });
      if (fd.get("consent") === "on") {
        toast(`${fd.get("name")} dado de alta.`);
      } else {
        toast(`${fd.get("name")} dado de alta. Imprime su constancia para que la firme.`);
        openConsent(id);
      }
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
      <p class="muted small-text">Al dar de baja se guarda la fecha. Sus registros se conservan (art. 804 LFT): nunca se borran.</p>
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
    <div class="toolbar">
      <label class="check"><input type="checkbox" id="p-voided" checked /> Mostrar anuladas</label>
    </div>
    <div class="card"><table id="punch-table"></table></div>
    <p class="muted small-text">Las checadas no se borran ni se editan. Para corregir, anula la equivocada (con motivo) y captura una manual.</p>`;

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
        includeVoided: $<HTMLInputElement>("#p-voided").checked,
      });
      $("#punch-table").innerHTML = `
        <thead><tr><th>Fecha</th><th>Hora</th><th>No.</th><th>Nombre</th><th>Tipo</th><th>Origen / nota</th><th></th></tr></thead>
        <tbody>${
          ps.length
            ? ps
                .map((p) => {
                  const tags = [
                    p.manual ? '<span class="badge off">manual</span>' : "",
                    p.clock_anomaly ? '<span class="badge warn" title="El reloj del equipo estaba atrasado respecto al último registro">reloj</span>' : "",
                    p.voided ? '<span class="badge bad">anulada</span>' : "",
                  ].join(" ");
                  const info = p.voided
                    ? `Anulada por ${esc(actorLabel(p.voided_by))}: ${esc(p.void_reason)}`
                    : `${esc(actorLabel(p.created_by))}${p.note ? ` · ${esc(p.note)}` : ""}`;
                  return `<tr class="${p.voided ? "voided" : ""}">
                    <td>${fmtDate(p.work_date)}</td><td>${hhmm(p.ts)}</td>
                    <td>${esc(p.employee_no)}</td><td>${esc(p.name)}</td>
                    <td><span class="badge ${p.kind}">${KIND_LABEL[p.kind]}</span> ${tags}</td>
                    <td class="muted small-text">${info}</td>
                    <td class="right">${p.voided ? "" : `<button class="ghost small danger-text" data-void="${p.id}">Anular</button>`}</td></tr>`;
                })
                .join("")
            : `<tr><td colspan="7" class="muted center">Sin checadas en este rango.</td></tr>`
        }</tbody>`;
      c.querySelectorAll<HTMLButtonElement>("[data-void]").forEach((b) => {
        b.onclick = async () => {
          const p = ps.find((x) => x.id === Number(b.dataset.void))!;
          const reason = await reasonModal(
            "Anular checada",
            `${KIND_LABEL[p.kind]} de ${p.name} del ${fmtDate(p.work_date)} a las ${hhmm(p.ts)}. La checada no se borra: queda marcada como anulada y deja de contar en los reportes.`,
            "Anular",
          );
          if (reason === null) return;
          try {
            await invoke("void_punch", { id: p.id, reason });
            toast("Checada anulada.");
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

  ["#p-from", "#p-to", "#p-worker", "#p-voided"].forEach((s) => ($(s).onchange = load));
  $("#p-add").onclick = () => manualPunch(load);
  load();
}

async function manualPunch(onSaved: () => void) {
  const now = new Date();
  const local = `${isoDate(now)}T${pad(now.getHours())}:${pad(now.getMinutes())}`;
  const opts = await workerOptions(null, false);
  const { el, close } = modal(`
    <h2>Checada manual</h2>
    <p class="muted">Para olvidos o correcciones. Queda marcada como manual, con tu usuario y el motivo.</p>
    <form id="manual-form">
      <label>Trabajador<select name="workerId" required>${opts}</select></label>
      <label>Tipo<select name="kind">${(Object.keys(KIND_LABEL) as Kind[])
        .map((k) => `<option value="${k}">${KIND_LABEL[k]}</option>`)
        .join("")}</select></label>
      <label>Fecha y hora<input type="datetime-local" name="ts" value="${local}" max="${local}" required /></label>
      <label>Motivo <span class="muted">(obligatorio)</span><input name="note" minlength="5" placeholder="Ej. olvidó checar la salida" required /></label>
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
        note: fd.get("note"),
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
      d.setDate(d.getDate() - ((d.getDay() + 6) % 7)); // lunes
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
      <p class="muted small-text">Hojas: <b>Detalle</b> (por día), <b>Semanal</b> (jornada máxima y horas extra dobles/triples),
        <b>Resumen</b> (por trabajador), <b>Bitácora</b> (checadas manuales y anuladas) y <b>Verificación</b> (estado de integridad y huella).</p>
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
      const r = await invoke<{ path: string; sha256: string; integrity_ok: boolean }>("export_report", {
        from,
        to,
        workerId: wid ? Number(wid) : null,
        path,
      });
      $("#r-result").innerHTML = `
        <div class="result ${r.integrity_ok ? "" : "bad"}">
          <div>
            <div>${r.integrity_ok ? "✓" : "⚠"} Reporte guardado en <code>${esc(r.path)}</code></div>
            <div class="muted small-text">SHA-256 del archivo: <code>${esc(r.sha256)}</code> (queda en la bitácora)</div>
            ${r.integrity_ok ? "" : '<div class="error">La base de datos tiene alteraciones: el reporte lo indica en la hoja Verificación.</div>'}
          </div>
          <div class="nowrap">
            <button class="primary small" id="r-open">Abrir</button>
            <button class="ghost small" id="r-reveal">Mostrar en carpeta</button>
          </div>
        </div>`;
      $("#r-open").onclick = () => openPath(r.path).catch((e) => toast(errMsg(e), "error"));
      $("#r-reveal").onclick = () => revealItemInDir(r.path).catch((e) => toast(errMsg(e), "error"));
    } catch (err) {
      toast(errMsg(err), "error");
    }
  };
}

// ----- Bitácora -----

const ACTION_LABEL: Record<string, string> = {
  "schema.init": "Inicialización",
  "admin.login": "Inicio de sesión",
  "admin.create": "Alta de administrador",
  "admin.update": "Edición de administrador",
  "admin.password": "Cambio de contraseña",
  "worker.create": "Alta de trabajador",
  "worker.update": "Edición de trabajador",
  "worker.consent": "Acuerdo firmado",
  "punch.create": "Checada",
  "punch.void": "Anulación",
  "settings.update": "Ajuste",
  "report.export": "Reporte exportado",
  "backup.manual": "Respaldo manual",
};

function describe(e: AuditEntry): string {
  let d: any = {};
  try {
    d = JSON.parse(e.details);
  } catch {
    return esc(e.details);
  }
  const ch = (label: string, v: any) =>
    v && typeof v === "object" && "before" in v && v.before !== v.after ? `${label}: ${esc(v.before)} → ${esc(v.after)}` : "";
  switch (e.action) {
    case "punch.create":
      return `${KIND_LABEL[d.kind as Kind] ?? d.kind} · empleado ${esc(d.employee_no)} · ${fmtDate(d.ts)} ${hhmm(d.ts)}${d.manual ? ` · manual: ${esc(d.note)}` : ""}${d.clock_anomaly ? " · ⚠ reloj" : ""}`;
    case "punch.void":
      return `${KIND_LABEL[d.kind as Kind] ?? d.kind} · empleado ${esc(d.employee_no)} · ${fmtDate(d.ts)} ${hhmm(d.ts)} · motivo: ${esc(d.reason)}`;
    case "worker.create":
      return `${esc(d.employee_no)} · ${esc(d.name)}${d.consent_at ? " · con acuerdo firmado" : ""}`;
    case "worker.update":
    case "admin.update":
      return (
        [
          ch("No.", d.employee_no),
          ch("Nombre", d.name),
          ch("Activo", d.active),
          d.pin_changed ? "PIN cambiado" : "",
          d.password_changed ? "contraseña restablecida" : "",
          d.username ? `usuario ${esc(d.username)}` : "",
        ]
          .filter(Boolean)
          .join(" · ") || "Sin cambios"
      );
    case "admin.create":
      return `${esc(d.username)} · ${esc(d.name)}`;
    case "settings.update":
      return `${esc(d.key)}: ${esc(d.before ?? "—")} → ${esc(d.after || "—")}`;
    case "report.export":
      return `${fmtDate(d.from)} al ${fmtDate(d.to)} · ${esc(d.file)} · SHA-256 ${esc(String(d.sha256).slice(0, 16))}…`;
    case "backup.manual":
      return esc(d.file);
    default:
      return "";
  }
}

function integrityCard(i: Integrity): string {
  return `<div class="card integrity ${i.ok ? "ok" : "bad"}">
    <h2>${i.ok ? "✓ Registro íntegro" : "⚠ Se detectaron alteraciones"}</h2>
    <p>${i.events} eventos verificados · ${fmtDate(i.checked_at)} ${hhmm(i.checked_at)}</p>
    <p class="small-text">Huella actual (SHA-256): <code>${esc(i.last_hash)}</code></p>
    ${i.problems.length ? `<ul class="problems">${i.problems.map((p) => `<li>${esc(p)}</li>`).join("")}</ul>` : ""}
    <p class="muted small-text">La huella cambia con cada evento. Cada reporte la incluye en su hoja Verificación: si la guardas, después puedes demostrar que la bitácora no se reescribió.</p>
  </div>`;
}

async function viewAudit(c: HTMLElement) {
  c.innerHTML = `
    <h1>Bitácora</h1>
    <div id="integrity">${integrity ? integrityCard(integrity) : ""}</div>
    <div class="card form-row">
      <label>Desde<input type="date" id="a-from" value="${daysAgo(7)}" /></label>
      <label>Hasta<input type="date" id="a-to" value="${isoDate(new Date())}" /></label>
      <div class="grow"></div>
      <button class="ghost" id="a-verify">Verificar integridad</button>
    </div>
    <div class="card"><table id="audit-table"></table></div>`;

  $("#a-verify").onclick = async () => {
    try {
      integrity = await invoke<Integrity>("verify_integrity");
      $("#integrity").innerHTML = integrityCard(integrity);
      $("#banner").innerHTML = integrityBanner();
      toast(integrity.ok ? "Verificación correcta." : "Se detectaron alteraciones.", integrity.ok ? "ok" : "error");
    } catch (err) {
      toast(errMsg(err), "error");
    }
  };

  const load = async () => {
    try {
      const rows = await invoke<AuditEntry[]>("list_audit", {
        from: $<HTMLInputElement>("#a-from").value,
        to: $<HTMLInputElement>("#a-to").value,
      });
      $("#audit-table").innerHTML = `
        <thead><tr><th>#</th><th>Fecha y hora</th><th>Usuario</th><th>Acción</th><th>Detalle</th></tr></thead>
        <tbody>${
          rows.length
            ? rows
                .map(
                  (e) => `<tr>
                  <td class="muted">${e.id}</td>
                  <td class="nowrap">${fmtUtc(e.at)}</td>
                  <td>${esc(actorLabel(e.actor))}</td>
                  <td><span class="badge action ${e.action.replace(".", "-")}">${esc(ACTION_LABEL[e.action] ?? e.action)}</span></td>
                  <td class="small-text">${describe(e)}</td></tr>`,
                )
                .join("")
            : `<tr><td colspan="5" class="muted center">Sin eventos en este rango.</td></tr>`
        }</tbody>`;
    } catch (err) {
      toast(errMsg(err), "error");
    }
  };
  ["#a-from", "#a-to"].forEach((s) => ($(s).onchange = load));
  load();
}

// ----- Administradores -----

async function viewAdmins(c: HTMLElement) {
  c.innerHTML = `
    <h1>Administradores</h1>
    <p class="muted">Cada persona que corrige checadas o genera reportes debe tener su propio usuario: así la bitácora indica quién hizo cada cambio.</p>
    <form class="card form-row" id="new-admin" autocomplete="off">
      <label>Usuario<input name="username" required /></label>
      <label class="grow">Nombre completo<input name="name" required /></label>
      <label>Contraseña (mín. 6)<input type="password" name="password" minlength="6" required /></label>
      <button class="primary" type="submit">+ Agregar</button>
    </form>
    <div class="card"><table id="admins-table"></table></div>`;

  const load = async () => {
    try {
      const as = await invoke<Admin[]>("list_admins");
      $("#admins-table").innerHTML = `
        <thead><tr><th>Usuario</th><th>Nombre</th><th>Estado</th><th>Alta</th><th></th></tr></thead>
        <tbody>${as
          .map(
            (a) => `<tr class="${a.active ? "" : "inactive"}">
              <td>${esc(a.username)}${a.id === currentAdmin?.id ? ' <span class="muted">(tú)</span>' : ""}</td>
              <td>${esc(a.name)}</td>
              <td><span class="badge ${a.active ? "ok" : "off"}">${a.active ? "Activo" : "Inactivo"}</span></td>
              <td>${fmtDate(a.created_at)}</td>
              <td class="right"><button class="ghost small" data-edit="${a.id}">Editar</button></td></tr>`,
          )
          .join("")}</tbody>`;
      c.querySelectorAll<HTMLButtonElement>("[data-edit]").forEach(
        (b) => (b.onclick = () => editAdmin(as.find((a) => a.id === Number(b.dataset.edit))!, load)),
      );
    } catch (err) {
      toast(errMsg(err), "error");
    }
  };

  const form = $<HTMLFormElement>("#new-admin");
  form.onsubmit = async (e) => {
    e.preventDefault();
    const fd = new FormData(form);
    try {
      await invoke("create_admin", { username: fd.get("username"), name: fd.get("name"), password: fd.get("password") });
      toast("Administrador agregado.");
      form.reset();
      load();
    } catch (err) {
      toast(errMsg(err), "error");
    }
  };
  load();
}

function editAdmin(a: Admin, onSaved: () => void) {
  const self = a.id === currentAdmin?.id;
  const { el, close } = modal(`
    <h2>Editar administrador · ${esc(a.username)}</h2>
    <form id="admin-form" autocomplete="off">
      <label>Nombre completo<input name="name" value="${esc(a.name)}" required /></label>
      ${
        self
          ? '<p class="muted small-text">Para cambiar tu propia contraseña ve a Ajustes.</p>'
          : `<label>Restablecer contraseña <span class="muted">(vacío = sin cambio)</span><input type="password" name="password" minlength="6" /></label>
             <label class="check"><input type="checkbox" name="active" ${a.active ? "checked" : ""}/> Activo</label>`
      }
      <p class="error" id="admin-err"></p>
      <div class="actions">
        <button type="button" class="ghost" data-close>Cancelar</button>
        <button class="primary" type="submit">Guardar</button>
      </div>
    </form>`);
  const form = $<HTMLFormElement>("#admin-form", el);
  form.onsubmit = async (e) => {
    e.preventDefault();
    const fd = new FormData(form);
    try {
      await invoke("update_admin", {
        id: a.id,
        name: fd.get("name"),
        active: self ? true : fd.get("active") === "on",
        password: (fd.get("password") as string) || null,
      });
      close();
      toast("Cambios guardados.");
      if (self && currentAdmin) currentAdmin.name = String(fd.get("name"));
      onSaved();
    } catch (err) {
      $("#admin-err", el).textContent = errMsg(err);
    }
  };
}

// ----- Ajustes -----

async function viewSettings(c: HTMLElement) {
  let s: Settings;
  try {
    s = await invoke<Settings>("get_settings");
  } catch (err) {
    toast(errMsg(err), "error");
    return;
  }
  const year = new Date().getFullYear();
  c.innerHTML = `
    <h1>Ajustes</h1>
    <div class="grid2">
      <form class="card" id="pass-form">
        <h2>Mi contraseña</h2>
        <label>Contraseña actual<input type="password" name="current" required /></label>
        <label>Nueva contraseña<input type="password" name="next" minlength="6" required /></label>
        <label>Confirmar nueva contraseña<input type="password" name="confirm" minlength="6" required /></label>
        <button class="primary" type="submit">Cambiar contraseña</button>
      </form>

      <form class="card" id="settings-form">
        <h2>Empresa y jornada</h2>
        <label>Razón social (aparece en reportes y constancias)<input name="company" value="${esc(s.company)}" /></label>
        <p class="muted small-text">Jornada semanal máxima según la reforma a la LFT (DOF 1-may-2026):</p>
        <table class="mini">
          <thead><tr><th>Año</th><th>Jornada máx.</th><th>Extra al doble (tope semanal)</th></tr></thead>
          <tbody>${s.calendar
            .map(([y, w, d]) => `<tr class="${y === year ? "current" : ""}"><td>${y}${y === 2030 ? "+" : ""}</td><td>${w} h</td><td>${d} h</td></tr>`)
            .join("")}</tbody>
        </table>
        <div class="form-row">
          <label>Jornada semanal (h)<input type="number" name="weekly" min="1" max="168" step="0.5" value="${s.weekly_override ?? ""}" placeholder="Según calendario" /></label>
          <label>Tope extra al doble (h)<input type="number" name="cap" min="0" max="168" step="0.5" value="${s.double_cap_override ?? ""}" placeholder="Según calendario" /></label>
        </div>
        <p class="muted small-text">Déjalos vacíos para usar el calendario. Úsalos si tu contrato o contrato colectivo fija una jornada menor.</p>
        <button class="primary" type="submit">Guardar</button>
      </form>

      <div class="card">
        <h2>Respaldos</h2>
        <p class="muted">Se hace un respaldo automático cada día y se conservan los últimos 90. Copia periódicamente la carpeta a otro disco o a la nube: si la computadora se pierde, los respaldos locales también.</p>
        <p>Último: <b>${s.backups.last ? esc(s.backups.last) : "ninguno todavía"}</b> · ${s.backups.count} en total</p>
        <div class="row-buttons">
          <button class="primary small" id="backup-now">Respaldar ahora en…</button>
          <button class="ghost small" id="reveal-backups">Abrir carpeta de respaldos</button>
        </div>
      </div>

      <div class="card">
        <h2>Base de datos</h2>
        <p class="muted">Archivo SQLite con todos los registros. No lo edites a mano: la app detecta cualquier modificación hecha por fuera.</p>
        <code class="block">${esc(s.db_path)}</code>
        <button class="ghost small" id="reveal-db">Mostrar en carpeta</button>
      </div>
    </div>`;

  $("#reveal-db").onclick = () => revealItemInDir(s.db_path).catch((e) => toast(errMsg(e), "error"));
  $("#reveal-backups").onclick = () => revealItemInDir(s.backups.folder).catch((e) => toast(errMsg(e), "error"));
  $("#backup-now").onclick = async () => {
    const path = await save({
      title: "Guardar respaldo",
      defaultPath: `checkin-respaldo-${isoDate(new Date())}.db`,
      filters: [{ name: "Base de datos", extensions: ["db"] }],
    });
    if (!path) return;
    try {
      const saved = await invoke<string>("backup_now", { path });
      toast(`Respaldo guardado en ${saved}`);
    } catch (err) {
      toast(errMsg(err), "error");
    }
  };

  const sf = $<HTMLFormElement>("#settings-form");
  sf.onsubmit = async (e) => {
    e.preventDefault();
    const fd = new FormData(sf);
    const num = (k: string) => {
      const v = String(fd.get(k) ?? "").trim();
      return v === "" ? null : Number(v);
    };
    try {
      await invoke("save_settings", { company: fd.get("company"), weeklyOverride: num("weekly"), doubleCapOverride: num("cap") });
      toast("Ajustes guardados.");
    } catch (err) {
      toast(errMsg(err), "error");
    }
  };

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
