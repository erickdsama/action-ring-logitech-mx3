# Actions Ring para Linux

Menú circular en el cursor para mouse Logitech MX, al estilo del *Actions Ring*
de Logi Options+, que solo existe para Windows y macOS. Al presionar el botón de
gestos (el del pulgar) aparece un anillo de acciones junto al cursor, y cambia
según la app que estés usando.

<p align="center"><img src="docs/anillo.png" width="300" alt="El anillo, con ocho acciones"></p>

- **Mantén** el botón, mueve hacia una burbuja y **suelta**: se ejecuta.
- **Clic corto**: el anillo queda abierto; clic izquierdo elige.
- Soltar en el centro, clic derecho u otra pulsación del botón: cancela.

Cada acción puede ser un atajo de teclado, una orden multimedia, un comando, una
página web o una acción global de KDE. Todo se configura en una ventana:

![Ventana de configuración](docs/ventana.png)

## Compatibilidad

Necesita **Wayland** y un escritorio con *layer-shell*, el protocolo con el que
se dibuja sobre las demás ventanas.

| Escritorio | Anillo | Anillo por app | Atajos de teclado |
|---|---|---|---|
| KDE Plasma 6 | ✅ probado | ✅ con KWin | ✅ portal del escritorio (pide permiso una vez) |
| Sway | ✅ | ✅ probado | ✅ probado, teclado virtual |
| Hyprland, niri, Wayfire, labwc, river | debería funcionar | si ofrecen `wlr-foreign-toplevel` | si ofrecen `virtual-keyboard` |
| GNOME | ❌ no ofrece layer-shell | | |
| Sesiones X11 | ❌ | | |

"Probado" significa: KDE Plasma 6.3 con un MX Master 3 real, y Sway 1.x en un
entorno de pruebas sin pantalla (detección de la app activa y envío de atajos;
el anillo en sí no se ha visto en Sway). Cualquier mouse Logitech con HID++ 2.0
y botones reprogramables debería servir: `actions-ring --probe` lo dice.

## Instalar

Descarga el paquete de tu distribución de la [última versión](https://github.com/erickdsama/action-ring-logitech-mx3/releases/latest)
(x86_64 o aarch64; requiere glibc 2.35 o posterior):

| Distribución | Cómo |
|---|---|
| Debian, Ubuntu y derivadas | `sudo apt install ./actions-ring_*.deb` |
| Fedora, openSUSE | `sudo dnf install ./actions-ring-*.rpm` |
| Arch y derivadas | `makepkg -si` con [`packaging/aur/PKGBUILD`](packaging/aur/PKGBUILD) |
| Cualquier otra | descomprime el `.tar.gz` y sigue «Sin paquete» |

Después abre **Actions Ring** desde el menú de aplicaciones y pulsa
**Instalar**: así arranca con tu sesión (con systemd, o con autostart donde no
lo hay). Aparece un icono en el panel para configurar, pausar o salir.

### Sin paquete

    ./actions-ring --install

Copia el programa a `~/.local/bin`, crea el servicio de usuario y el lanzador.
Todo queda en tu usuario; repite el comando para actualizar y quítalo con
`actions-ring --uninstall` (la configuración se conserva). Falta solo el
permiso del mouse, que sí requiere administrador:

### Permisos

Los paquetes ya traen la regla. Si instalas sin paquete y el icono del panel
dice «sin permiso para leer», instala la regla udev incluida:

    sudo install -m644 packaging/70-actions-ring.rules /etc/udev/rules.d/
    sudo udevadm control --reload && sudo udevadm trigger

Da acceso a los dispositivos Logitech solo al usuario con la sesión abierta. Si
tienes Solaar instalado, su regla ya basta.

### Desde el código

    cargo build --release
    ./target/release/actions-ring --install

Necesita Rust 1.89 o posterior. No hacen falta bibliotecas de desarrollo: todo
lo gráfico se carga al ejecutarse.

## Configuración

Abre la ventana desde el menú o el icono del panel. Los cambios se aplican la
siguiente vez que abras el anillo. El archivo es
`~/.config/actions-ring/config.toml`; se puede editar a mano (las opciones están
explicadas dentro), pero al guardar desde la ventana se pierden los comentarios
y la última versión manual queda en `config.toml.manual`.

- **Anillo por app**: cada perfil reemplaza al anillo general mientras una de
  sus apps está activa. «Detectar app» en la ventana, o
  `actions-ring --window`, dice cómo identificar la que tengas delante.
- **Atajos**: en KDE se envían por el portal del escritorio, que pide permiso la
  primera vez; en Sway, Hyprland y similares, por teclado virtual.
- **Multimedia** (`media`): reproducir, pausar, siguiente o anterior en
  cualquier reproductor (MPRIS).
- La configuración de fábrica depende del escritorio: en KDE usa sus acciones
  globales; en los demás, `wpctl` (PipeWire) para el volumen y `grim`/`slurp`
  para capturas.

## Diagnóstico

- Registro: `journalctl --user -u actions-ring -f`
- Botones del mouse: `actions-ring --probe`
- Atajos fuera de KDE: `actions-ring --send-keys ctrl+t` lo envía a la ventana activa
- El botón se captura de forma temporal: si el programa muere de golpe, apaga y
  enciende el mouse para recuperar su función normal.

## Desarrollo

    cargo test

Cada cambio en `main` y cada *pull request* pasan formato, lint y pruebas
(`.github/workflows/ci.yml`). Para publicar una versión, sube la versión en
`Cargo.toml` y crea la etiqueta: `git tag v0.2.0 && git push --tags`. El flujo
`release.yml` construye para x86_64 y aarch64, prueba la instalación en Debian,
Ubuntu, Fedora y Arch, y publica los paquetes. También se puede ejecutar a mano
desde la pestaña *Actions* para construir los paquetes sin publicar.

## Licencia

[MIT](LICENSE)
