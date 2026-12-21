//! Sigue la app activa. Wayland no la revela a otros programas, así que un
//! script de KWin nos avisa por D-Bus. Solo se envía el identificador de la
//! app, nunca el título de la ventana.

use std::{fs, path::PathBuf};

use anyhow::{Context, Result, bail};
use zbus::blocking::{Connection, Proxy};

const PATH: &str = "/ActionsRing";

/// Identificadores de la app activa; vacíos si no hay ninguna.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppId {
    pub class: String,
    pub desktop: String,
}

struct Receiver<F>(F);

#[zbus::interface(name = "org.actionsring.Focus")]
impl<F: Fn(AppId) + Send + Sync + 'static> Receiver<F> {
    fn activated(&self, class: String, desktop: String) {
        (self.0)(AppId { class, desktop });
    }
}

/// Mientras exista, KWin nos avisa de cada cambio de ventana.
pub struct Watcher {
    connection: Connection,
    plugin: &'static str,
}

fn scripting(connection: &Connection) -> zbus::Result<Proxy<'static>> {
    Proxy::new(
        connection,
        "org.kde.KWin",
        "/Scripting",
        "org.kde.kwin.Scripting",
    )
}

/// Ejecuta un script en KWin; si quedó uno viejo con ese nombre, lo reemplaza.
fn run_script(connection: &Connection, plugin: &str, source: &str) -> Result<()> {
    let runtime =
        std::env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR no está definido")?;
    let file = PathBuf::from(runtime).join(format!("{plugin}.js"));
    fs::write(&file, source)?;
    let kwin = scripting(connection)?;
    let _: bool = kwin
        .call("unloadScript", &(plugin,))
        .context("KWin no está disponible")?;
    let id: i32 = kwin.call("loadScript", &(file.to_string_lossy().as_ref(), plugin))?;
    if id < 0 {
        bail!("KWin no aceptó el script");
    }
    let script = Proxy::new(
        connection,
        "org.kde.KWin",
        format!("/Scripting/Script{id}"),
        "org.kde.kwin.Script",
    )?;
    let result = script.call::<_, _, ()>("run", &());
    let _ = fs::remove_file(file);
    Ok(result?)
}

/// Trae al frente la ventana de la app indicada.
pub fn activate(app: &str) -> Result<()> {
    const PLUGIN: &str = "actions-ring-activate";
    let connection = Connection::session()?;
    let source = format!(
        "for (const w of workspace.windowList()) if (w.desktopFileName == {app:?}) workspace.activeWindow = w;"
    );
    run_script(&connection, PLUGIN, &source)?;
    let _: bool = scripting(&connection)?.call("unloadScript", &(PLUGIN,))?;
    Ok(())
}

impl Watcher {
    /// `plugin` nombra el script en KWin; si quedó uno viejo, lo reemplaza.
    pub fn start(
        plugin: &'static str,
        notify: impl Fn(AppId) + Send + Sync + 'static,
    ) -> Result<Self> {
        let connection = Connection::session()?;
        connection.object_server().at(PATH, Receiver(notify))?;
        let me = connection
            .unique_name()
            .context("sin nombre en D-Bus")?
            .to_string();

        run_script(
            &connection,
            plugin,
            &include_str!("focus.js").replace("@SERVICE@", &me),
        )?;
        Ok(Watcher { connection, plugin })
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        let _ = scripting(&self.connection)
            .and_then(|kwin| kwin.call::<_, _, bool>("unloadScript", &(self.plugin,)));
    }
}
