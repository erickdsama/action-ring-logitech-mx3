//! Icono en el panel (bandeja del sistema).

use std::{
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use anyhow::Result;
use ksni::{
    MenuItem, Tray,
    blocking::{Handle, TrayMethods},
    menu::{CheckmarkItem, StandardItem},
};
use smithay_client_toolkit::reexports::calloop::channel::Sender;

use crate::{
    overlay::Message,
    service::{self, APP_ID},
};

pub struct Icon {
    messages: Sender<Message>,
    paused: Arc<AtomicBool>,
    /// Estado del mouse, en palabras.
    pub status: String,
}

fn open_window() {
    let opened = service::own_path().and_then(|program| {
        Ok(Command::new(program)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn()?)
    });
    match opened {
        Ok(mut child) => drop(thread::spawn(move || child.wait())),
        Err(e) => eprintln!("No se pudo abrir la ventana: {e:#}"),
    }
}

impl Tray for Icon {
    fn id(&self) -> String {
        APP_ID.into()
    }

    fn title(&self) -> String {
        if self.paused.load(Ordering::Relaxed) {
            "Actions Ring (en pausa)".into()
        } else {
            "Actions Ring".into()
        }
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: self.title(),
            description: self.status.clone(),
            ..Default::default()
        }
    }

    fn icon_name(&self) -> String {
        "input-mouse-symbolic".into()
    }

    fn activate(&mut self, _: i32, _: i32) {
        open_window();
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: "Configurar…".into(),
                icon_name: "configure".into(),
                activate: Box::new(|_| open_window()),
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: "Pausar".into(),
                checked: self.paused.load(Ordering::Relaxed),
                activate: Box::new(|icon: &mut Self| {
                    icon.paused.fetch_xor(true, Ordering::Relaxed);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Salir".into(),
                icon_name: "application-exit".into(),
                activate: Box::new(|icon: &mut Self| {
                    let _ = icon.messages.send(Message::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Muestra el icono; si el panel aún no está listo, aparece cuando lo esté.
pub fn show(messages: Sender<Message>, paused: Arc<AtomicBool>) -> Result<Handle<Icon>> {
    Ok(Icon {
        messages,
        paused,
        status: String::new(),
    }
    .assume_sni_available(true)
    .spawn()?)
}
