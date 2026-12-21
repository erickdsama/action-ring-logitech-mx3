//! Atajos de teclado simulados mediante el portal RemoteDesktop: el escritorio
//! pide permiso al usuario una vez y se lo concede solo a este programa.

use std::{
    collections::HashMap,
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    sync::mpsc::{self, Sender},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

use crate::service::APP_ID;

/// Teclas (keysyms) que se presionan juntas, en orden.
pub type Chord = Vec<i32>;

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const KEYBOARD: u32 = 1;
const PERSIST_UNTIL_REVOKED: u32 = 2;

/// (nombre en la configuración, keysym, nombre en xkb)
const NAMED: &[(&str, i32, &str)] = &[
    ("ctrl", 0xFFE3, "Control_L"),
    ("shift", 0xFFE1, "Shift_L"),
    ("alt", 0xFFE9, "Alt_L"),
    ("super", 0xFFEB, "Super_L"),
    ("meta", 0xFFEB, "Super_L"),
    ("enter", 0xFF0D, "Return"),
    ("tab", 0xFF09, "Tab"),
    ("esc", 0xFF1B, "Escape"),
    ("space", 0x20, "space"),
    ("plus", 0x2B, "plus"),
    ("backspace", 0xFF08, "BackSpace"),
    ("delete", 0xFFFF, "Delete"),
    ("insert", 0xFF63, "Insert"),
    ("home", 0xFF50, "Home"),
    ("left", 0xFF51, "Left"),
    ("up", 0xFF52, "Up"),
    ("right", 0xFF53, "Right"),
    ("down", 0xFF54, "Down"),
    ("pageup", 0xFF55, "Prior"),
    ("pagedown", 0xFF56, "Next"),
    ("end", 0xFF57, "End"),
];

/// Signos que se escriben tal cual, con su nombre en xkb.
const SYMBOLS: &[(char, &str)] = &[
    ('-', "minus"),
    ('=', "equal"),
    (',', "comma"),
    ('.', "period"),
    ('/', "slash"),
    (';', "semicolon"),
    ('\'', "apostrophe"),
    ('[', "bracketleft"),
    (']', "bracketright"),
    ('\\', "backslash"),
    ('`', "grave"),
];

fn keysym(name: &str) -> Option<i32> {
    let lower = name.to_lowercase();
    if let Some(&(_, keysym, _)) = NAMED.iter().find(|(n, ..)| *n == lower) {
        return Some(keysym);
    }
    if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<i32>().ok()) {
        return (1..=24).contains(&n).then_some(0xFFBE + n - 1);
    }
    let mut chars = lower.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphanumeric() || SYMBOLS.iter().any(|(s, _)| *s == c) => {
            Some(c as i32)
        }
        _ => None,
    }
}

/// Nombre de un keysym en un mapa de teclado xkb.
pub fn xkb_name(keysym: i32) -> Option<String> {
    if let Some((.., name)) = NAMED.iter().find(|(_, k, _)| *k == keysym) {
        return Some((*name).into());
    }
    if (0xFFBE..0xFFBE + 24).contains(&keysym) {
        return Some(format!("F{}", keysym - 0xFFBE + 1));
    }
    let c = char::from_u32(keysym as u32)?;
    if c.is_ascii_alphanumeric() {
        return Some(c.into());
    }
    SYMBOLS
        .iter()
        .find(|(s, _)| *s == c)
        .map(|(_, name)| (*name).into())
}

/// Bit del modificador en un mapa xkb estándar, si la tecla es un modificador.
pub fn modifier_mask(keysym: i32) -> Option<u32> {
    match keysym {
        0xFFE1 => Some(1),  // Shift
        0xFFE3 => Some(4),  // Control
        0xFFE9 => Some(8),  // Mod1: Alt
        0xFFEB => Some(64), // Mod4: Super
        _ => None,
    }
}

/// Interpreta "ctrl+k ctrl+s": combinaciones separadas por espacios.
pub fn parse(text: &str) -> Result<Vec<Chord>> {
    let chords = text
        .split_whitespace()
        .map(|chord| {
            chord
                .split('+')
                .map(|k| keysym(k).with_context(|| format!("tecla desconocida «{k}» en «{text}»")))
                .collect()
        })
        .collect::<Result<Vec<Chord>>>()?;
    if chords.is_empty() {
        bail!("atajo vacío");
    }
    Ok(chords)
}

fn token_path() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME")?).join(".local/state"),
    };
    Some(base.join("actions-ring/portal-token"))
}

fn save_token(token: &str) -> Result<()> {
    let path = token_path().context("HOME no está definido")?;
    fs::create_dir_all(path.parent().expect("la ruta tiene carpeta"))?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    Ok(file.write_all(token.as_bytes())?)
}

type Options<'a> = HashMap<&'a str, Value<'a>>;

struct Session {
    portal: Proxy<'static>,
    handle: OwnedObjectPath,
}

/// Llama a un método del portal y espera su respuesta asíncrona.
fn request<'a>(
    connection: &Connection,
    token: &'a str,
    mut options: Options<'a>,
    call: impl FnOnce(&Options<'a>) -> zbus::Result<OwnedObjectPath>,
) -> Result<HashMap<String, OwnedValue>> {
    let me = connection.unique_name().context("sin nombre en D-Bus")?;
    let sender = me.trim_start_matches(':').replace('.', "_");
    let path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
    let request = Proxy::new(connection, PORTAL, path, "org.freedesktop.portal.Request")?;
    // Suscribirse antes de llamar, para no perder la respuesta.
    let mut responses = request.receive_signal("Response")?;
    options.insert("handle_token", token.into());
    call(&options)?;
    let message = responses.next().context("el portal se cerró")?;
    let (code, results): (u32, HashMap<String, OwnedValue>) = message.body().deserialize()?;
    match code {
        0 => Ok(results),
        1 => bail!("permiso rechazado"),
        _ => bail!("el portal canceló la petición"),
    }
}

/// Se presenta con nombre propio, para que el permiso sea el mismo se abra desde
/// donde se abra. Solo funciona con el lanzador instalado; si no, no importa.
fn register(connection: &Connection) {
    let result = Proxy::new(
        connection,
        PORTAL,
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.host.portal.Registry",
    )
    .and_then(|registry| registry.call::<_, _, ()>("Register", &(APP_ID, Options::new())));
    if let Err(e) = result {
        eprintln!("El portal no reconoce la app por su nombre: {e}");
    }
}

impl Session {
    fn open() -> Result<Self> {
        let connection = Connection::session()?;
        register(&connection);
        let session = Self::prepare(&connection)?;
        session.authorize(&connection)?;
        Ok(session)
    }

    /// Crea la sesión y pide el teclado; todavía no molesta al usuario.
    fn prepare(connection: &Connection) -> Result<Self> {
        let portal = Proxy::new(
            connection,
            PORTAL,
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.RemoteDesktop",
        )?;

        let options = Options::from([("session_handle_token", "actions_ring".into())]);
        let created = request(connection, "create", options, |o| {
            portal.call("CreateSession", &(o,))
        })?;
        let handle = created
            .get("session_handle")
            .context("el portal no dio una sesión")?;
        let handle = OwnedObjectPath::try_from(<&str>::try_from(handle)?.to_owned())?;

        let saved = token_path().and_then(|p| fs::read_to_string(p).ok());
        let mut options = Options::from([
            ("types", KEYBOARD.into()),
            ("persist_mode", PERSIST_UNTIL_REVOKED.into()),
        ]);
        if let Some(token) = &saved {
            options.insert("restore_token", token.as_str().into());
        }
        request(connection, "select", options, |o| {
            portal.call("SelectDevices", &(&handle, o))
        })?;

        Ok(Session { portal, handle })
    }

    /// Muestra el diálogo de permiso, salvo que ya se haya concedido antes.
    fn authorize(&self, connection: &Connection) -> Result<()> {
        let started = request(connection, "start", Options::new(), |o| {
            self.portal.call("Start", &(&self.handle, "", o))
        })?;
        let devices = started
            .get("devices")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        if devices & KEYBOARD == 0 {
            bail!("no se concedió acceso al teclado");
        }
        if let Some(token) = started
            .get("restore_token")
            .and_then(|v| <&str>::try_from(v).ok())
            && let Err(e) = save_token(token)
        {
            eprintln!("No se pudo recordar el permiso: {e:#}");
        }
        Ok(())
    }

    fn key(&self, keysym: i32, pressed: bool) -> zbus::Result<()> {
        let options = Options::new();
        self.portal.call(
            "NotifyKeyboardKeysym",
            &(&self.handle, options, keysym, u32::from(pressed)),
        )
    }

    fn send(&self, chords: &[Chord]) -> zbus::Result<()> {
        let pause = || thread::sleep(Duration::from_millis(8));
        for chord in chords {
            let mut result = Ok(());
            let mut pressed = 0;
            for &key in chord {
                result = self.key(key, true);
                if result.is_err() {
                    break;
                }
                pressed += 1;
                pause();
            }
            // Pase lo que pase, no dejar teclas presionadas.
            for &key in chord[..pressed].iter().rev() {
                result = result.and(self.key(key, false));
                pause();
            }
            result?;
        }
        Ok(())
    }
}

/// Hilo que envía atajos. Pide el permiso al arrancar, no a mitad de uso.
pub fn start() -> Sender<Vec<Chord>> {
    let (tx, rx) = mpsc::channel::<Vec<Chord>>();
    thread::spawn(move || {
        let open = || match Session::open() {
            Ok(session) => {
                eprintln!("Atajos de teclado listos.");
                Some(session)
            }
            Err(e) => {
                eprintln!("Atajos de teclado no disponibles: {e:#}");
                None
            }
        };
        let mut session = open();
        for chords in rx {
            let sent = session.as_ref().is_some_and(|s| {
                s.send(&chords)
                    .inspect_err(|e| eprintln!("No se envió el atajo: {e}"))
                    .is_ok()
            });
            if !sent {
                // No se reintenta el atajo: tras el diálogo el foco puede ser otro.
                session = open();
            }
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chords_and_sequences() {
        assert_eq!(parse("Ctrl+Shift+T").unwrap(), [[0xFFE3, 0xFFE1, 0x74]]);
        assert_eq!(
            parse("ctrl+k f12").unwrap(),
            [vec![0xFFE3, 0x6B], vec![0xFFC9]]
        );
        assert_eq!(parse("f").unwrap(), [[0x66]]);
    }

    #[test]
    fn every_key_has_an_xkb_name() {
        let names = "ctrl shift alt super enter tab esc space plus backspace delete insert home left up \
                     right down pageup pagedown end f1 f24 a z 0 9 - = , . / ; ' [ ] \\ `";
        for name in names.split(' ') {
            let keysym = keysym(name).unwrap_or_else(|| panic!("{name}"));
            assert!(xkb_name(keysym).is_some(), "{name}");
        }
        assert_eq!(xkb_name(0xFFC9).as_deref(), Some("F12"));
        assert_eq!(modifier_mask(0xFFE3), Some(4));
    }

    #[test]
    fn rejects_unknown_keys() {
        for bad in [
            "",
            "ctrl+",
            "ctrl+hola",
            "f25",
            "ctrl++",
            "ctrl+ñ",
            "ctrl+@",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    /// Necesita una sesión de escritorio real: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn portal_accepts_session() {
        let session = Session::prepare(&Connection::session().unwrap()).unwrap();
        assert!(session.handle.as_str().contains("/session/"));
    }
}
