use std::{
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    sync::mpsc::Sender,
    thread,
};

use anyhow::{Context, Result};

use crate::{
    config::{Action, Kind},
    keys::Chord,
};

fn command(kind: Kind) -> Option<Command> {
    Some(match kind {
        Kind::Keys(_) | Kind::Media(_) => return None,
        Kind::Command(line) => {
            let mut c = Command::new("sh");
            c.args(["-c", line]);
            c
        }
        Kind::Url(url) => {
            let mut c = Command::new("xdg-open");
            c.arg(url);
            c
        }
        Kind::Kde {
            component,
            shortcut,
        } => {
            let mut c = Command::new("busctl");
            c.args(["--user", "call", "org.kde.kglobalaccel"])
                .arg(format!("/component/{component}"))
                .args([
                    "org.kde.kglobalaccel.Component",
                    "invokeShortcut",
                    "s",
                    shortcut,
                ]);
            c
        }
    })
}

/// Envía una orden al reproductor que está sonando, o al primero que haya.
fn media(order: &str) -> Result<()> {
    use zbus::blocking::{Connection, Proxy, fdo::DBusProxy};
    const PATH: &str = "/org/mpris/MediaPlayer2";
    const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
    let bus = Connection::session()?;
    let names = DBusProxy::new(&bus)?.list_names()?;
    let players: Vec<Proxy> = names
        .iter()
        .filter(|n| n.starts_with("org.mpris.MediaPlayer2."))
        .filter_map(|n| Proxy::new(&bus, n.to_string(), PATH, PLAYER).ok())
        .collect();
    let playing = players.iter().find(|p| {
        p.get_property::<String>("PlaybackStatus")
            .is_ok_and(|s| s == "Playing")
    });
    let player = playing
        .or(players.first())
        .context("no hay ningún reproductor abierto")?;
    let method = match order {
        "play-pause" => "PlayPause",
        "next" => "Next",
        "previous" => "Previous",
        _ => "Stop",
    };
    player.call::<_, _, ()>(method, &())?;
    Ok(())
}

/// Lanza la acción sin bloquear; los fallos se informan por stderr.
pub fn run(action: &Action, keys: Option<&Sender<Vec<Chord>>>) {
    if let Err(e) = try_run(action, keys) {
        eprintln!("No se pudo ejecutar «{}»: {e:#}", action.label);
    }
}

fn try_run(action: &Action, keys: Option<&Sender<Vec<Chord>>>) -> Result<()> {
    let kind = action.kind()?;
    if let Kind::Keys(chords) = kind {
        return Ok(keys.context("atajos no iniciados")?.send(chords)?);
    }
    if let Kind::Media(order) = kind {
        let (order, label) = (order.to_owned(), action.label.clone());
        thread::spawn(move || {
            if let Err(e) = media(&order) {
                eprintln!("«{label}»: {e:#}");
            }
        });
        return Ok(());
    }
    let Some(mut command) = command(kind) else {
        return Ok(());
    };
    // Grupo propio: Ctrl+C en nuestra terminal no cierra lo que abrimos.
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .process_group(0)
        .spawn()?;
    let label = action.label.clone();
    thread::spawn(move || match child.wait() {
        Ok(status) if !status.success() => eprintln!("«{label}» terminó con {status}"),
        Err(e) => eprintln!("«{label}»: {e}"),
        Ok(_) => {}
    });
    Ok(())
}
