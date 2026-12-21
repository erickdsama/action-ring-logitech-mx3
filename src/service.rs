//! Instalación para el usuario actual y control del programa de fondo.

use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};

/// Identificador de la aplicación ante el escritorio.
pub const APP_ID: &str = "org.actionsring.ActionsRing";
const UNIT: &str = "actions-ring.service";
/// Segundo plano: sin ventana, con icono en el panel.
pub const BACKGROUND: &str = "--background";

/// Carpeta privada de esta sesión para compartir el estado con la ventana.
fn state_file(name: &str) -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("actions-ring");
    fs::create_dir_all(&dir).ok()?;
    Some(dir.join(name))
}

/// Publica un dato del programa de fondo (app activa, estado del mouse).
pub fn write_state(name: &str, text: &str) {
    if let Some(path) = state_file(name) {
        let _ = fs::write(path, text);
    }
}

pub fn read_state(name: &str) -> Option<String> {
    fs::read_to_string(state_file(name)?).ok()
}

fn runtime_file(name: &str) -> Result<PathBuf> {
    let runtime =
        std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR no está definido")?;
    Ok(PathBuf::from(runtime).join(name))
}

/// Reserva una instancia única; `None` si ya hay otra. No altera el archivo.
fn try_lock(name: &str) -> Result<Option<File>> {
    let path = runtime_file(name)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    Ok(file.try_lock().is_ok().then_some(file))
}

/// Reserva para el programa de fondo; anota el PID para poder detenerlo.
pub fn lock_background() -> Result<Option<File>> {
    let Some(mut file) = try_lock("actions-ring.lock")? else {
        return Ok(None);
    };
    file.set_len(0)?;
    write!(file, "{}", std::process::id())?;
    Ok(Some(file))
}

pub fn lock_window() -> Result<Option<File>> {
    try_lock("actions-ring-window.lock")
}

pub fn is_running() -> bool {
    matches!(try_lock("actions-ring.lock"), Ok(None))
}

/// Ruta de este programa, también si el archivo fue reemplazado al actualizar.
pub fn own_path() -> Result<PathBuf> {
    let path = std::env::current_exe()?;
    Ok(
        match path.to_str().and_then(|p| p.strip_suffix(" (deleted)")) {
            Some(original) => PathBuf::from(original),
            None => path,
        },
    )
}

fn directory(variable: &str, fallback: &str) -> Result<PathBuf> {
    match std::env::var_os(variable).filter(|v| !v.is_empty()) {
        Some(dir) => Ok(dir.into()),
        None => Ok(
            PathBuf::from(std::env::var_os("HOME").context("HOME no está definido")?)
                .join(fallback),
        ),
    }
}

struct Paths {
    program: PathBuf,
    unit: PathBuf,
    launcher: PathBuf,
    /// Lo crea `systemctl enable`, también para el servicio de un paquete.
    enabled: PathBuf,
    /// Para sistemas sin systemd.
    autostart: PathBuf,
}

fn paths() -> Result<Paths> {
    let config = directory("XDG_CONFIG_HOME", ".config")?;
    Ok(Paths {
        program: directory("XDG_BIN_HOME", ".local/bin")?.join("actions-ring"),
        unit: config.join("systemd/user").join(UNIT),
        enabled: config
            .join("systemd/user/graphical-session.target.wants")
            .join(UNIT),
        autostart: config.join("autostart/actions-ring.desktop"),
        launcher: directory("XDG_DATA_HOME", ".local/share")?
            .join(format!("applications/{APP_ID}.desktop")),
    })
}

fn unit_text(program: &Path) -> String {
    // En las unidades de systemd, % inicia una variable.
    let program = program.display().to_string().replace('%', "%%");
    format!(
        "[Unit]
Description=Actions Ring para mouse Logitech MX
PartOf=graphical-session.target
After=graphical-session.target

[Service]
ExecStart=\"{program}\" {BACKGROUND}
Restart=on-failure
RestartSec=3
# Las apps abiertas desde el anillo siguen vivas si se reinicia el servicio.
KillMode=process

[Install]
WantedBy=graphical-session.target
"
    )
}

fn launcher_text(program: &Path) -> String {
    let program = program.display().to_string().replace('%', "%%");
    format!(
        "[Desktop Entry]
Type=Application
Name=Actions Ring
Comment=Anillo de acciones para mouse Logitech MX
Exec=\"{program}\"
Icon=input-mouse
Categories=Utility;Settings;
Keywords=anillo;acciones;logitech;mouse;ratón;mx master;atajos;gestos;
StartupWMClass={APP_ID}
"
    )
}

fn autostart_text(program: &Path) -> String {
    let program = program.display().to_string().replace('%', "%%");
    format!(
        "[Desktop Entry]
Type=Application
Name=Actions Ring
Exec=\"{program}\" {BACKGROUND}
Icon=input-mouse
NoDisplay=true
"
    )
}

/// Instalado desde un paquete (.deb, .rpm, AUR), que ya trae servicio y lanzador.
fn packaged(program: &Path) -> bool {
    program.starts_with("/usr/")
}

fn has_systemd() -> bool {
    Path::new("/run/systemd/system").exists()
}

fn systemctl(args: &[&str]) -> Result<()> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()?;
    if !output.status.success() {
        bail!(
            "systemctl {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// Arranca con la sesión, por systemd o por autostart.
pub fn is_installed() -> bool {
    paths().is_ok_and(|p| uses_systemd(&p) || p.autostart.exists())
}

fn uses_systemd(paths: &Paths) -> bool {
    paths.unit.exists() || paths.enabled.exists()
}

fn wait_until(running: bool) -> bool {
    let start = Instant::now();
    while is_running() != running {
        if start.elapsed() > Duration::from_secs(5) {
            return false;
        }
        thread::sleep(Duration::from_millis(100));
    }
    true
}

/// Arranca el programa de fondo si no está en marcha.
pub fn start() -> Result<()> {
    if is_running() {
        return Ok(());
    }
    if paths().is_ok_and(|p| uses_systemd(&p)) {
        systemctl(&["start", UNIT])?;
    } else {
        let mut child = Command::new(own_path()?)
            .arg(BACKGROUND)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()?;
        thread::spawn(move || child.wait());
    }
    if !wait_until(true) {
        bail!("no arrancó; para ver el motivo: actions-ring {BACKGROUND}");
    }
    Ok(())
}

pub fn stop() -> Result<()> {
    if paths().is_ok_and(|p| uses_systemd(&p)) {
        systemctl(&["stop", UNIT])?;
    }
    if !is_running() {
        return Ok(());
    }
    // No era el servicio: se detiene por su PID, tras confirmar que es él.
    let pid = fs::read_to_string(runtime_file("actions-ring.lock")?)?;
    let pid: i32 = pid
        .trim()
        .parse()
        .ok()
        .context("es una versión anterior; ciérrala con Ctrl+C en su terminal")?;
    if fs::read_to_string(format!("/proc/{pid}/comm"))?.trim() != "actions-ring" {
        bail!("no pude identificar el programa en marcha");
    }
    // SAFETY: kill no accede a memoria; el PID se acaba de comprobar.
    if unsafe { libc::kill(pid, libc::SIGTERM) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    if !wait_until(false) {
        bail!("no se detuvo a tiempo");
    }
    Ok(())
}

fn write_file(path: &Path, text: &str) -> Result<()> {
    fs::create_dir_all(path.parent().expect("la ruta tiene carpeta"))?;
    fs::write(path, text).with_context(|| format!("no se pudo escribir {}", path.display()))
}

fn install_files(paths: &Paths, source: &Path, systemd: bool) -> Result<()> {
    if source != paths.program {
        fs::create_dir_all(paths.program.parent().expect("la ruta tiene carpeta"))?;
        // Copiar y renombrar: el ejecutable puede estar en uso.
        let temporary = paths.program.with_extension("nuevo");
        fs::copy(source, &temporary)?;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o755))?;
        fs::rename(temporary, &paths.program)?;
    }
    if systemd {
        write_file(&paths.unit, &unit_text(&paths.program))?;
    } else {
        write_file(&paths.autostart, &autostart_text(&paths.program))?;
    }
    write_file(&paths.launcher, &launcher_text(&paths.program))
}

/// Actualiza el índice de aplicaciones de KDE, para que el buscador la encuentre
/// de inmediato. En otros escritorios no existe y no hace falta.
fn refresh_menu() {
    let _ = Command::new("kbuildsycoca6")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Instala o actualiza, y lo deja en marcha. Devuelve qué pasó.
pub fn install() -> Result<String> {
    let paths = paths()?;
    let program = own_path()?;
    let systemd = has_systemd();
    if !packaged(&program) {
        install_files(&paths, &program, systemd)?;
        refresh_menu();
    } else if !systemd {
        write_file(&paths.autostart, &autostart_text(&program))?;
    }
    if !systemd {
        start()?;
        return Ok("Instalado: arrancará con tu sesión.".into());
    }
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", UNIT])?;
    if let Err(e) = stop() {
        // systemd reintenta: tomará el relevo en cuanto se cierre la otra.
        systemctl(&["start", "--no-block", UNIT])?;
        return Ok(format!(
            "Instalado. Falta cerrar el que está abierto: {e:#}."
        ));
    }
    start()?;
    Ok("Instalado y en marcha. Arrancará con tu sesión.".into())
}

/// Quita el servicio, el lanzador y el programa; conserva la configuración.
pub fn uninstall() -> Result<String> {
    let paths = paths()?;
    if uses_systemd(&paths) {
        systemctl(&["disable", "--now", UNIT])?;
    } else {
        let _ = stop();
    }
    // Lo que instaló un paquete se quita con el gestor de paquetes.
    let mine = if packaged(&own_path()?) {
        vec![&paths.autostart]
    } else {
        vec![
            &paths.unit,
            &paths.launcher,
            &paths.program,
            &paths.autostart,
        ]
    };
    for path in mine {
        match fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("no se pudo quitar {}", path.display()));
            }
            _ => {}
        }
    }
    refresh_menu();
    systemctl(&["daemon-reload"])?;
    Ok("Desinstalado. Tu configuración se conserva.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_over_a_previous_version() {
        let dir = std::env::temp_dir().join(format!("actions-ring-install-{}", std::process::id()));
        let paths = Paths {
            program: dir.join("bin/actions-ring"),
            unit: dir.join("systemd/user/x.service"),
            launcher: dir.join("applications/x.desktop"),
            enabled: dir.join("wants/x.service"),
            autostart: dir.join("autostart/x.desktop"),
        };
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("compilado");
        for version in ["uno", "dos"] {
            fs::write(&source, version).unwrap();
            install_files(&paths, &source, true).unwrap();
            assert_eq!(fs::read_to_string(&paths.program).unwrap(), version);
        }
        assert_eq!(
            fs::metadata(&paths.program).unwrap().permissions().mode() & 0o777,
            0o755
        );
        // Reinstalar desde la copia instalada no la daña.
        install_files(&paths, &paths.program, true).unwrap();
        assert_eq!(fs::read_to_string(&paths.program).unwrap(), "dos");
        let exec = format!("ExecStart=\"{}\" --background", paths.program.display());
        assert!(fs::read_to_string(&paths.unit).unwrap().contains(&exec));
        // Sin systemd: autostart en lugar de servicio.
        install_files(&paths, &source, false).unwrap();
        let autostart = fs::read_to_string(&paths.autostart).unwrap();
        assert!(autostart.contains("--background"));
        assert!(packaged(Path::new("/usr/bin/actions-ring")) && !packaged(&paths.program));
        fs::remove_dir_all(dir).unwrap();
    }
}
