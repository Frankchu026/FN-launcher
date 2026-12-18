# FN Launcher

<img width="1377" height="818" alt="{07BE42F4-2F9A-496B-B947-695D181EC36B}" src="https://github.com/user-attachments/assets/f1da0d0e-4c09-4aa4-aed0-31ecc5d235b8" />



**Desarrollador: Frankchu026**

Lanzador ligero de Fortnite escrito en Rust. La interfaz es completamente nativa (egui/eframe): no hay HTML ni WebView2 en la ventana principal. WebView2 se usa **únicamente** en la ventana de inicio de sesión de Epic, que se abre como proceso independiente y se cierra en cuanto se obtiene la sesión. No se muestra ninguna ventana de consola en ningún momento.

## Funciones

- Inicio de sesión con Epic: se abre solo la ventana de login y la sesión se detecta automáticamente, sin copiar códigos.
- Instalar Fortnite eligiendo carpeta e idioma, con asistente nativo.
- Progreso de descarga con porcentaje, velocidad, disco, ETA y opciones de pausar/reanudar/cancelar.
- Actualizar, reparar archivos y desinstalar.
- Abrir la carpeta del juego y los registros.
- Ajustes: idioma, hilos de descarga, descarga sin HTTPS, omisión de comprobación de versión y argumentos de lanzamiento.
- Un solo usuario por instalación: **Salir** cierra la sesión actual.

## Cómo funciona

El binario de Legendary se incluye dentro del ejecutable (`assets/bin/legendary.exe`) y se extrae automáticamente a `%APPDATA%\FNLauncher\bin`. La configuración de Legendary se aisla del resto del sistema mediante `LEGENDARY_CONFIG_PATH`. La sesión, la configuración y los registros se guardan en `%APPDATA%\FNLauncher` y no se eliminan al desinstalar.

Fortnite y Epic Games son marcas de Epic Games, Inc. Este proyecto no está afiliado a Epic Games.

## Compilar e instalar

1. Instala Rust desde <https://rustup.rs>.
2. Coloca el arte de fondo en `assets/bg.jpg` (y opcionalmente `assets/logo.png`).
3. En PowerShell:
   - `.\build.ps1` genera `dist\FN-Launcher-Setup.exe` (instala Inno Setup con winget si no está disponible).
   - `cargo build --release` genera solo `target\release\fn-launcher.exe`.

El instalador no pide administrador: instala en `%LOCALAPPDATA%\Programs`, crea el acceso en el menú Inicio, acceso directo opcional en el escritorio y desinstalador.

## Licencia

GPL-3.0-only. Consulta `LICENSE` y `NOTICE` para los detalles. Si distribuyes el ejecutable o el instalador, publica también el código fuente correspondiente.

