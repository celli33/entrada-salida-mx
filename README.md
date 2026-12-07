# Checkin · Control de asistencia

App de escritorio (macOS y Windows) para registrar entrada, comida y salida de trabajadores.
Hecha con Tauri 2 (Rust y TypeScript) y SQLite. Genera reportes en Excel.

## Uso

- **Kiosco** (pantalla inicial): el trabajador escribe su número de empleado y su PIN, y elige la checada que le toca.
  La secuencia del día es: Entrada → Salida a comer → Regreso de comida → Salida. La comida es opcional:
  después de la entrada se puede checar directamente la salida.
- **Administración** (botón ⚙): la contraseña inicial es `admin`. La app pide cambiarla la primera vez.
  - *Trabajadores*: dar de alta, editar, cambiar el PIN y dar de baja.
  - *Checadas*: consultar por rango de fechas y trabajador, capturar checadas manuales para olvidos y eliminar las equivocadas.
  - *Reporte Excel*: elegir un rango (atajos para semana, quincena, mes, mes anterior y año) y, si se quiere, un trabajador.
    El archivo trae la hoja **Detalle** (una fila por trabajador y día) y la hoja **Resumen** (totales por trabajador).
  - *Ajustes*: cambiar la contraseña y ver dónde está la base de datos.

**Horas trabajadas** = (salida − entrada) − (regreso − salida a comer).
Los días sin salida, o con la comida a medias, aparecen como incompletos en el reporte.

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
- **Windows**: hay que compilar en Windows. En una PC con Windows (Rust, Node, pnpm y las Build Tools de Visual Studio)
  se ejecuta `pnpm tauri build`, que genera los instaladores `.msi` y `.exe`.
  La otra opción es subir el proyecto a GitHub y ejecutar el workflow **Build instaladores**
  (`.github/workflows/build.yml`), que genera los instaladores de Windows y Mac como artifacts.
