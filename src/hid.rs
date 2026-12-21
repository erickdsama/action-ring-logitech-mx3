//! Captura de un botón de un mouse Logitech mediante HID++ 2.0 sobre hidraw.
//!
//! Se usa la función REPROG_CONTROLS_V4 (0x1B04) para "desviar" el botón: el
//! mouse deja de ejecutar su acción normal y nos avisa cuando se presiona o
//! suelta. El desvío es temporal: se pierde al apagar o reconectar el mouse.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Result, bail};

const LOGITECH: &str = "0000046D";
const LONG_REPORT: u8 = 0x11;
const LONG_LEN: usize = 20;
/// Identifica nuestras peticiones entre las de otros programas (p. ej. Solaar).
const SW_ID: u8 = 0x0A;
const REPROG_CONTROLS_V4: u16 = 0x1B04;

const FN_GET_COUNT: u8 = 0;
const FN_GET_CID_INFO: u8 = 1;
const FN_GET_REPORTING: u8 = 2;
const FN_SET_REPORTING: u8 = 3;
const FLAG_DIVERT: u8 = 0x01;
const FLAG_DIVERT_VALID: u8 = 0x02;
/// Bit de capacidades en getCidInfo: el control admite desvío temporal.
const CAP_DIVERTABLE: u8 = 0x20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonEvent {
    Down,
    Up,
}

type Packet = [u8; LONG_LEN];

struct Device {
    file: File,
    name: String,
    index: u8,
    reprog: u8,
}

/// Rutas hidraw de dispositivos Logitech, con su nombre.
fn candidates() -> Vec<(PathBuf, String)> {
    let Ok(dir) = fs::read_dir("/sys/class/hidraw") else {
        return Vec::new();
    };
    let mut found: Vec<_> = dir
        .flatten()
        .filter_map(|entry| {
            let uevent = fs::read_to_string(entry.path().join("device/uevent")).ok()?;
            let field = |key: &str| uevent.lines().find_map(|l| l.strip_prefix(key));
            if field("HID_ID=")?.split(':').nth(1)? != LOGITECH {
                return None;
            }
            let name = field("HID_NAME=").unwrap_or("Logitech").to_owned();
            Some((PathBuf::from("/dev").join(entry.file_name()), name))
        })
        .collect();
    found.sort();
    found
}

impl Device {
    fn open(path: &PathBuf, name: String) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(path)
            .map_err(|e| match e.kind() {
                io::ErrorKind::PermissionDenied => anyhow::anyhow!(
                    "sin permiso para leer {}: falta la regla udev (ver README, «Permisos»)",
                    path.display()
                ),
                _ => anyhow::Error::new(e).context(format!("no se pudo abrir {}", path.display())),
            })?;
        let mut dev = Device {
            file,
            name,
            index: 0xFF,
            reprog: 0,
        };
        // 0xFF: conexión directa (Bluetooth/USB). 1..=6: detrás de un receptor.
        for index in [0xFF, 1, 2, 3, 4, 5, 6] {
            dev.index = index;
            let [hi, lo] = REPROG_CONTROLS_V4.to_be_bytes();
            if let Ok(reply) = dev.request(0, 0, &[hi, lo])
                && reply[4] != 0
            {
                dev.reprog = reply[4];
                return Ok(dev);
            }
        }
        bail!("{} no admite botones reprogramables", path.display())
    }

    /// Lee un paquete; `None` si vence el plazo.
    fn read(&mut self, timeout: Duration) -> io::Result<Option<Packet>> {
        let mut fd = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `fd` es un pollfd válido y vive durante toda la llamada.
        let n = unsafe { libc::poll(&mut fd, 1, timeout.as_millis() as i32) };
        if n < 0 {
            let err = io::Error::last_os_error();
            return if err.kind() == io::ErrorKind::Interrupted {
                Ok(None)
            } else {
                Err(err)
            };
        }
        if n == 0 {
            return Ok(None);
        }
        let mut buf = [0u8; 64];
        match self.file.read(&mut buf) {
            Ok(0) => Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(_) => {
                let mut packet = [0; LONG_LEN];
                packet.copy_from_slice(&buf[..LONG_LEN]);
                Ok(Some(packet))
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn request(&mut self, feature: u8, function: u8, params: &[u8]) -> Result<Packet> {
        let mut packet = [0u8; LONG_LEN];
        let address = function << 4 | SW_ID;
        packet[..4].copy_from_slice(&[LONG_REPORT, self.index, feature, address]);
        packet[4..4 + params.len()].copy_from_slice(params);
        self.file.write_all(&packet)?;

        let deadline = Instant::now() + Duration::from_millis(700);
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            let Some(reply) = self.read(left)? else {
                continue;
            };
            if reply[1] != self.index {
                continue;
            }
            if reply[2..4] == [feature, address] {
                return Ok(reply);
            }
            // Errores HID++ 2.0 (0xFF) y 1.0 (0x8F).
            if matches!(reply[2], 0xFF | 0x8F) && reply[3..5] == [feature, address] {
                bail!("el mouse rechazó la petición (código {})", reply[5]);
            }
        }
        bail!("el mouse no respondió")
    }

    /// (CID, admite desvío) de cada control.
    fn controls(&mut self) -> Result<Vec<(u16, bool)>> {
        let count = self.request(self.reprog, FN_GET_COUNT, &[])?[4];
        (0..count)
            .map(|i| {
                let r = self.request(self.reprog, FN_GET_CID_INFO, &[i])?;
                Ok((u16::from_be_bytes([r[4], r[5]]), r[8] & CAP_DIVERTABLE != 0))
            })
            .collect()
    }

    fn is_diverted(&mut self, cid: u16) -> Result<bool> {
        let r = self.request(self.reprog, FN_GET_REPORTING, &cid.to_be_bytes())?;
        Ok(r[6] & FLAG_DIVERT != 0)
    }

    fn set_divert(&mut self, cid: u16, on: bool) -> Result<()> {
        let [hi, lo] = cid.to_be_bytes();
        let flags = FLAG_DIVERT_VALID | if on { FLAG_DIVERT } else { 0 };
        self.request(self.reprog, FN_SET_REPORTING, &[hi, lo, flags])?;
        Ok(())
    }

    /// Reenvía las pulsaciones hasta que el mouse se desconecte o pidan parar.
    fn listen(
        &mut self,
        cid: u16,
        stop: &AtomicBool,
        paused: &AtomicBool,
        emit: &mut impl FnMut(ButtonEvent),
    ) -> Result<()> {
        let mut down = false;
        let result = loop {
            if stop.load(Ordering::Relaxed) || paused.load(Ordering::Relaxed) {
                break Ok(());
            }
            let p = match self.read(Duration::from_millis(250)) {
                Ok(Some(p)) => p,
                Ok(None) => continue,
                Err(e) => break Err(e.into()),
            };
            if p[1] != self.index || p[2] != self.reprog {
                continue;
            }
            let (function, sw_id) = (p[3] >> 4, p[3] & 0x0F);
            if sw_id == 0 && function == 0 {
                // Evento: hasta cuatro botones desviados que siguen presionados.
                let now = p[4..12].chunks(2).any(|c| c == cid.to_be_bytes());
                if now != down {
                    down = now;
                    emit(if now {
                        ButtonEvent::Down
                    } else {
                        ButtonEvent::Up
                    });
                }
            } else if sw_id != 0
                && sw_id != SW_ID
                && function == FN_SET_REPORTING
                && p[4..6] == cid.to_be_bytes()
                && p[6] & (FLAG_DIVERT | FLAG_DIVERT_VALID) == FLAG_DIVERT_VALID
            {
                // Otro programa (Solaar, al reconectar) quitó el desvío.
                eprintln!("Otro programa liberó el botón; lo vuelvo a capturar.");
                if let Err(e) = self.set_divert(cid, true) {
                    break Err(e);
                }
            }
        };
        if down {
            emit(ButtonEvent::Up);
        }
        result
    }
}

/// Muestra qué botones ofrece el mouse, sin cambiar nada.
pub fn probe() -> Result<()> {
    let found = candidates();
    if found.is_empty() {
        bail!("no hay dispositivos Logitech conectados");
    }
    for (path, name) in found {
        println!("{} — {name}", path.display());
        match Device::open(&path, name) {
            Ok(mut dev) => {
                for (cid, divertable) in dev.controls()? {
                    println!(
                        "  botón 0x{cid:04X}  capturable: {}  capturado ahora: {}",
                        if divertable { "sí" } else { "no" },
                        if divertable && dev.is_diverted(cid)? {
                            "sí"
                        } else {
                            "no"
                        },
                    );
                }
            }
            Err(e) => println!("  {e:#}"),
        }
    }
    Ok(())
}

fn connect(cid: u16) -> Result<Device> {
    let mut last = anyhow::anyhow!("no hay mouse Logitech conectado");
    for (path, name) in candidates() {
        let attempt = Device::open(&path, name).and_then(|mut dev| {
            if !dev.controls()?.contains(&(cid, true)) {
                bail!(
                    "{} no tiene el botón 0x{cid:04X} o no se puede capturar",
                    dev.name
                );
            }
            dev.set_divert(cid, true)?;
            Ok(dev)
        });
        match attempt {
            Ok(dev) => return Ok(dev),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// Bucle del hilo HID: conecta, escucha y reconecta; al parar libera el botón.
/// `report` recibe el estado en palabras, para mostrarlo al usuario.
pub fn run(
    cid: u16,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    report: impl Fn(&str),
    mut emit: impl FnMut(ButtonEvent),
) {
    let mut last_error = String::new();
    while !stop.load(Ordering::Relaxed) {
        match connect(cid) {
            Ok(mut dev) => {
                last_error.clear();
                eprintln!("Botón 0x{cid:04X} capturado en {}.", dev.name);
                report(&format!("Listo: {}", dev.name));
                if let Err(e) = dev.listen(cid, &stop, &paused, &mut emit) {
                    eprintln!("Se perdió la conexión con el mouse: {e:#}");
                } else if let Err(e) = dev.set_divert(cid, false) {
                    eprintln!("No se pudo liberar el botón: {e:#}");
                } else {
                    eprintln!("Botón liberado.");
                }
            }
            Err(e) => {
                let message = format!("{e:#}");
                if message != last_error {
                    eprintln!("Esperando el mouse: {message}");
                    report(&format!("Esperando el mouse: {message}"));
                    last_error = message;
                }
            }
        }
        if paused.load(Ordering::Relaxed) {
            report("En pausa");
            last_error.clear();
        }
        let mut waits = 0;
        while paused.load(Ordering::Relaxed) || waits < 8 {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            // Al reanudar, captura de inmediato.
            waits = if paused.load(Ordering::Relaxed) {
                8
            } else {
                waits + 1
            };
            thread::sleep(Duration::from_millis(250));
        }
    }
}
