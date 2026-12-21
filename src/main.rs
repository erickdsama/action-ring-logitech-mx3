use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use actions_ring::{
    config, focus, gui, hid,
    overlay::{self, Message},
    render,
    service::{self, BACKGROUND},
    tray,
};
use anyhow::{Context, Result, bail};
use signal_hook::{
    consts::{SIGINT, SIGTERM, SIGUSR1},
    iterator::Signals,
};
use smithay_client_toolkit::reexports::calloop::channel;

const HELP: &str = "\
Uso: actions-ring [opción]

  (sin opción)        lo pone en marcha si hace falta y abre la configuración
  --background        solo el anillo y el icono del panel, sin ventana
  --install           lo instala para tu usuario y lo arranca con la sesión
  --uninstall         lo quita; conserva la configuración
  --probe             lista los botones del mouse sin cambiar nada
  --window            a los 3 segundos dice qué app está activa y su perfil
                      (con el anillo en marcha)
  --send-keys ATAJO   envía un atajo a la ventana activa (prueba; no en KDE)
  --render ARCHIVO [PERFIL]
                      guarda en PNG cómo se ve el anillo
  --help              muestra esta ayuda

Con el programa en marcha, `pkill -USR1 -x actions-ring` abre o cierra el anillo.";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => {
            if let Err(e) = service::start() {
                eprintln!("El anillo no está en marcha: {e:#}");
            }
            gui::run(None)
        }
        [BACKGROUND] => serve(),
        ["--install"] => service::install().map(|text| println!("{text}")),
        ["--uninstall"] => service::uninstall().map(|text| println!("{text}")),
        // Para revisar el aspecto de la ventana.
        ["--screenshot", path, ref profile @ ..] => {
            gui::run(Some((path.into(), profile.first().map(|p| p.to_string()))))
        }
        ["--probe"] => hid::probe(),
        ["--window"] => show_window(),
        ["--send-keys", text] => actions_ring::vkbd::send_once(text),
        ["--render", path, ref profile @ ..] if profile.len() <= 1 => {
            let config = config::load()?;
            let mut renderer = match profile.first() {
                None => render::Renderer::new("", &config.actions),
                Some(name) => {
                    let profile = config.profiles.iter().find(|p| p.name == *name);
                    let profile = profile.with_context(|| format!("no hay un perfil «{name}»"))?;
                    render::Renderer::new(&profile.name, &profile.actions)
                }
            };
            renderer.draw(Some(0), 240)?.save_png(path)?;
            Ok(())
        }
        ["--help" | "-h"] => {
            println!("{HELP}");
            Ok(())
        }
        _ => bail!("opción no reconocida\n\n{HELP}"),
    }
}

fn show_window() -> Result<()> {
    let config = config::load()?;
    if !service::is_running() {
        bail!("el anillo no está en marcha; es él quien sigue la app activa");
    }
    println!("Pon delante la ventana que te interesa…");
    thread::sleep(Duration::from_secs(3));
    let id = service::read_state("active").unwrap_or_default();
    let app = focus::AppId {
        class: id.clone(),
        desktop: String::new(),
    };
    let profile = config
        .profile_for(&app)
        .map_or("(general)", |i| &config.profiles[i].name);
    println!("app: {id:?}  perfil: {profile}");
    Ok(())
}

fn serve() -> Result<()> {
    let Some(_lock) = service::lock_background()? else {
        bail!("actions-ring ya se está ejecutando")
    };

    let config = config::load()?;
    let (tx, messages) = channel::channel();
    let stop = Arc::new(AtomicBool::new(false));

    let mut signals = Signals::new([SIGINT, SIGTERM, SIGUSR1])?;
    let signal_tx = tx.clone();
    thread::spawn(move || {
        for signal in signals.forever() {
            let message = if signal == SIGUSR1 {
                Message::Toggle
            } else {
                Message::Quit
            };
            let _ = signal_tx.send(message);
        }
    });

    let focus_tx = tx.clone();
    // En KDE, KWin informa de la app activa; en otros, el protocolo de Wayland.
    let watcher = focus::Watcher::start("actions-ring", move |app| {
        let _ = focus_tx.send(Message::Focus(app));
    })
    .ok();

    let paused = Arc::new(AtomicBool::new(false));
    let tray = tray::show(tx.clone(), paused.clone())
        .inspect_err(|e| eprintln!("Sin icono en el panel: {e:#}"))
        .ok()
        .map(Arc::new);
    let report = {
        let tray = tray.clone();
        move |status: &str| {
            service::write_state("status", status);
            if let Some(tray) = &tray {
                tray.update(|icon| icon.status = status.to_owned());
            }
        }
    };

    let (button, hid_stop) = (config.button, stop.clone());
    let mouse = thread::spawn(move || {
        hid::run(button, hid_stop, paused, report, |event| {
            let _ = tx.send(Message::Button(event));
        });
    });

    let result = overlay::run(config, watcher.is_some(), messages);
    drop(watcher);
    // Siempre se devuelve el botón a su función normal antes de salir.
    stop.store(true, Ordering::Relaxed);
    let _ = mouse.join();
    result
}
