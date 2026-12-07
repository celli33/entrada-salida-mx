# Checkin · Control de asistencia

App de escritorio (macOS y Windows) para registrar entrada, comida y salida de trabajadores.
Hecha con Tauri 2 (Rust y TypeScript) y SQLite. Genera reportes en Excel.

## Uso

- **Kiosco** (pantalla inicial): el trabajador escribe su número de empleado y su PIN, y elige la checada que le toca.
  La secuencia es Entrada → Salida a comer → Regreso de comida → Salida. La comida es opcional.
  En **Mis checadas** consulta sus registros de los últimos 31 días.
- **Administración** (botón ⚙): se entra con usuario y contraseña. La primera vez son `admin` / `admin`,
  y la app pide cambiar la contraseña.
  - *Trabajadores*: alta, edición, cambio de PIN, baja (guarda la fecha) y constancia de acuerdo para imprimir y firmar.
  - *Checadas*: consulta, checadas manuales con motivo obligatorio y anulación con motivo obligatorio.
  - *Reporte Excel*: rango de fechas y trabajador. Trae las hojas Detalle, Semanal (jornada máxima y horas extra
    al doble y al triple), Resumen, Bitácora y Verificación.
  - *Bitácora*: todo lo que se hizo, quién lo hizo y cuándo, con verificación de integridad.
  - *Administradores*: un usuario por persona, para saber quién hizo cada corrección.
  - *Ajustes*: razón social, jornada semanal, respaldos y contraseña.

## Registro electrónico de jornada (art. 132 fr. XXXIV LFT)

| Requisito | Cómo lo resuelve la app |
|---|---|
| Registro electrónico de inicio y fin por trabajador | Kiosco con número de empleado y PIN; la hora la pone el reloj del equipo |
| Inviolable | Las checadas no se borran ni se editan; los triggers de SQLite lo impiden. Las correcciones se hacen con anulación y checada manual, siempre con motivo |
| Trazable | Bitácora de solo inserción encadenada con SHA-256: quién, qué, cuándo y por qué |
| Detección de alteraciones | `Verificar integridad` recalcula la cadena y la cruza con las checadas. El reporte incluye la huella y el estado |
| Acuerdo con el trabajador (prueba plena) | Constancia imprimible y fecha de firma registrada |
| Conservación (art. 804) | Nunca se borran registros; la baja guarda la fecha. Respaldo diario automático (se conservan 90) |
| Entrega a la autoridad | Reporte Excel con hoja de Verificación y SHA-256 del archivo registrado en la bitácora |
| Jornada 2026–2030 | Calendario 48 → 40 h y tope de horas extra al doble; se puede ajustar en Ajustes |
| Reloj manipulado | Si el reloj del equipo retrocede, la checada se marca con alerta |

**Limitaciones:**
- La cadena hace evidente una edición directa al archivo, pero alguien con acceso al archivo y conocimientos técnicos podría
  reconstruirla por completo. Para protegerte, guarda la huella que viene en cada reporte entregado: una bitácora
  reescrita ya no coincidirá con ella.
- La STPS aún no publica las disposiciones técnicas definitivas (se esperan para el 1-ene-2027).
  Revisa esta tabla contra ellas cuando salgan, y consulta a tu asesor laboral.
- Un turno que cruza la medianoche se cuenta como dos días.

## Base de datos

Es un archivo SQLite (`checkin.db`) en la carpeta de datos de la app:
- macOS: `~/Library/Application Support/com.dinfatec.checkin/`
- Windows: `%APPDATA%\com.dinfatec.checkin\`

Para respaldarla, copia ese archivo con la app cerrada.

## Desarrollo

```bash
pnpm install
pnpm tauri dev                     # ejecutar en modo desarrollo
cd src-tauri && cargo test         # pruebas del backend y del reporte
```

## Generar instaladores

- **macOS** (en una Mac): `pnpm tauri build` genera el `.app` y el `.dmg` en `src-tauri/target/release/bundle/`.
- **Windows**: se compila en Windows (`pnpm tauri build` genera `.msi` y `.exe`).
- **Release automático**: el workflow `.github/workflows/build.yml` se dispara al hacer push de un tag `v*`.
  Compila en Windows y en macOS (universal) y publica un GitHub Release con los instaladores.
  La versión se toma de `src-tauri/tauri.conf.json`, así que el tag debe coincidir con ella (`v0.0.1` ↔ `0.0.1`).
