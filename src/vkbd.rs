//! Atajos con el protocolo de teclado virtual de Wayland, que ofrecen Sway,
//! Hyprland y otros escritorios basados en wlroots. KDE no lo ofrece; ahí se
//! usa el portal (`keys.rs`).

use std::{
    fs::File,
    io::Write,
    os::fd::{AsFd, FromRawFd},
    time::Instant,
};

use anyhow::{Context, Result};
use smithay_client_toolkit::reexports::protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;

use crate::keys::{self, Chord};

const XKB_V1: u32 = 1;
const PRESSED: u32 = 1;
const RELEASED: u32 = 0;

/// Un paso: modificadores a mantener y teclas (códigos evdev) a pulsar.
type Step = (u32, Vec<u32>);

/// Mapa de teclado que contiene solo las teclas necesarias, y los pasos.
fn plan(chords: &[Chord]) -> Result<(String, Vec<Step>)> {
    let mut symbols: Vec<i32> = Vec::new();
    let mut steps = Vec::new();
    for chord in chords {
        let mut mask = 0;
        let mut codes = Vec::new();
        for &keysym in chord {
            if let Some(bit) = keys::modifier_mask(keysym) {
                mask |= bit;
                continue;
            }
            let index = symbols
                .iter()
                .position(|&k| k == keysym)
                .unwrap_or_else(|| {
                    symbols.push(keysym);
                    symbols.len() - 1
                });
            // Código xkb = evdev + 8; los nuestros empiezan en 9.
            codes.push(index as u32 + 1);
        }
        steps.push((mask, codes));
    }
    let mut keycodes = String::new();
    let mut keys = String::new();
    for (i, &keysym) in symbols.iter().enumerate() {
        let name = keys::xkb_name(keysym).context("tecla sin nombre en xkb")?;
        keycodes += &format!("<K{i}> = {};", i + 9);
        keys += &format!("key <K{i}> {{ [ {name} ] }};");
    }
    let keymap = format!(
        "xkb_keymap {{\nxkb_keycodes \"actions-ring\" {{ minimum = 8; maximum = {}; {keycodes} }};\n\
         xkb_types \"actions-ring\" {{ include \"complete\" }};\n\
         xkb_compatibility \"actions-ring\" {{ include \"complete\" }};\n\
         xkb_symbols \"actions-ring\" {{ {keys} }};\n}};\n",
        symbols.len() + 9,
    );
    Ok((keymap, steps))
}

fn shared_file(contents: &[u8]) -> Result<File> {
    // SAFETY: el nombre es una cadena C válida; el fd devuelto pasa a ser del File.
    let fd = unsafe { libc::memfd_create(c"actions-ring-keymap".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.write_all(contents)?;
    Ok(file)
}

pub fn send(keyboard: &ZwpVirtualKeyboardV1, chords: &[Chord], clock: &Instant) -> Result<()> {
    let (keymap, steps) = plan(chords)?;
    let mut bytes = keymap.into_bytes();
    bytes.push(0);
    let file = shared_file(&bytes)?;
    keyboard.keymap(XKB_V1, file.as_fd(), bytes.len() as u32);
    let now = || clock.elapsed().as_millis() as u32;
    for (mask, codes) in steps {
        keyboard.modifiers(mask, 0, 0, 0);
        for &code in &codes {
            keyboard.key(now(), code, PRESSED);
        }
        for &code in codes.iter().rev() {
            keyboard.key(now(), code, RELEASED);
        }
        keyboard.modifiers(0, 0, 0, 0);
    }
    Ok(())
}

/// Envía un atajo a la ventana activa y termina; sirve para comprobar que el
/// escritorio acepta el teclado virtual.
pub fn send_once(text: &str) -> Result<()> {
    use smithay_client_toolkit::reexports::client::{
        Connection, Dispatch, QueueHandle, globals::{GlobalListContents, registry_queue_init},
        protocol::{wl_registry::WlRegistry, wl_seat::WlSeat},
    };
    use smithay_client_toolkit::reexports::protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;

    struct State;
    macro_rules! ignore {
        ($($t:ty, $d:ty);*) => {$(
            impl Dispatch<$t, $d> for State {
                fn event(_: &mut Self, _: &$t, _: <$t as smithay_client_toolkit::reexports::client::Proxy>::Event,
                    _: &$d, _: &Connection, _: &QueueHandle<Self>) {}
            }
        )*};
    }
    ignore!(WlRegistry, GlobalListContents; WlSeat, (); ZwpVirtualKeyboardManagerV1, (); ZwpVirtualKeyboardV1, ());

    let chords = keys::parse(text)?;
    let connection = Connection::connect_to_env().context("no hay una sesión de Wayland")?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
    let qh = queue.handle();
    let seat: WlSeat = globals.bind(&qh, 1..=1, ())?;
    let manager: ZwpVirtualKeyboardManagerV1 = globals
        .bind(&qh, 1..=1, ())
        .context("este escritorio no ofrece teclado virtual (KDE usa el portal)")?;
    let keyboard = manager.create_virtual_keyboard(&seat, &qh, ());
    let clock = Instant::now();
    // Primero solo el mapa de teclas, y una pausa para que las apps lo reciban.
    send(&keyboard, &[], &clock)?;
    queue.roundtrip(&mut State)?;
    std::thread::sleep(std::time::Duration::from_millis(300));
    send(&keyboard, &chords, &clock)?;
    queue.roundtrip(&mut State)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_a_minimal_keymap() {
        let chords = keys::parse("ctrl+shift+t ctrl+t f5").unwrap();
        let (keymap, steps) = plan(&chords).unwrap();
        assert_eq!(steps, [(5, vec![1]), (4, vec![1]), (0, vec![2])]);
        assert!(keymap.contains("<K0> = 9;<K1> = 10;"));
        assert!(keymap.contains("key <K0> { [ t ] };key <K1> { [ F5 ] };"));
        assert!(keymap.contains("maximum = 11;"));
    }
}
