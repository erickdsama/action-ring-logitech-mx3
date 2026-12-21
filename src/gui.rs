//! Ventana de configuración.

use std::{
    collections::HashMap,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

use crate::{
    config::{self, Action, Config, Profile, Type},
    focus::{self, AppId},
    keys, render, ring,
    service::{self, APP_ID},
};
use anyhow::{Result, anyhow};
use eframe::egui::{
    self, Align, Button, CentralPanel, Color32, ColorImage, ComboBox, Event, Key, Layout, Modal,
    Modifiers, Panel, RichText, ScrollArea, Sense, TextEdit, TextureHandle, TextureOptions, Ui,
    vec2,
};
use zbus::{blocking, zvariant::OwnedObjectPath};

const DETECT_DELAY: Duration = Duration::from_secs(4);
const ERROR: Color32 = Color32::from_rgb(0xF6, 0x74, 0x74);
const GOOD: Color32 = Color32::from_rgb(0x5F, 0xD0, 0x8A);
const TYPES: [(Type, &str); 5] = [
    (Type::Keys, "Atajo de teclado"),
    (Type::Media, "Multimedia"),
    (Type::Kde, "Acción de KDE"),
    (Type::Command, "Comando"),
    (Type::Url, "Página web"),
];

struct KdeShortcut {
    /// "componente/atajo", como va en la configuración.
    id: String,
    name: String,
    group: String,
}

enum Picker {
    Icon(String),
    Kde(String),
}

struct Gui {
    config: Config,
    saved: Config,
    /// `None` es el anillo general.
    profile: Option<usize>,
    selected: usize,
    message: Option<(Color32, String)>,
    picker: Option<Picker>,
    recording: bool,
    new_app: String,
    detecting: Option<(Instant, usize, Receiver<Result<AppId>>)>,
    confirm_close: bool,
    ring: Option<(String, TextureHandle)>,
    icon_names: Vec<String>,
    icons: HashMap<String, Option<TextureHandle>>,
    shortcuts: Vec<KdeShortcut>,
    shortcuts_rx: Receiver<Vec<KdeShortcut>>,
    running: bool,
    installed: bool,
    checked: Instant,
    /// Instalar, iniciar o detener, en curso.
    task: Option<Receiver<Result<String>>>,
}

/// Abre la ventana, o trae al frente la que ya esté abierta. Con `screenshot`
/// (archivo y perfil) guarda una imagen de la ventana y termina.
pub fn run(screenshot: Option<(String, Option<String>)>) -> Result<()> {
    let Some(_lock) = service::lock_window()? else {
        return focus::activate(APP_ID);
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_app_id(APP_ID)
            .with_inner_size([1000.0, 640.0])
            .with_min_inner_size([860.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Actions Ring",
        options,
        Box::new(|cc| {
            cc.egui_ctx.set_theme(egui::Theme::Dark);
            cc.egui_ctx.global_style_mut(|s| {
                s.spacing.item_spacing = vec2(8.0, 8.0);
                s.spacing.button_padding = vec2(10.0, 5.0);
            });
            let mut gui = Gui::new(config::load()?);
            if let Some((path, profile)) = screenshot {
                gui.profile = gui
                    .config
                    .profiles
                    .iter()
                    .position(|p| Some(&p.name) == profile.as_ref());
                let ctx = cc.egui_ctx.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(1200));
                    let close = ctx.clone();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(
                        egui::ScreenshotCallback::new(move |image| {
                            save_image(&image, &path);
                            close.send_viewport_cmd(egui::ViewportCommand::Close);
                        }),
                    ));
                    ctx.request_repaint();
                });
            }
            Ok(Box::new(gui))
        }),
    )
    .map_err(|e| anyhow!("no se pudo abrir la ventana: {e}"))
}

fn save_image(image: &ColorImage, path: &str) {
    use resvg::tiny_skia::Pixmap;
    let Some(mut pixmap) = Pixmap::new(image.resolution()[0] as u32, image.resolution()[1] as u32)
    else {
        return;
    };
    for (dst, src) in pixmap
        .data_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(image.pixels())
    {
        *dst = src.to_array();
    }
    if let Err(e) = pixmap.save_png(path) {
        eprintln!("No se pudo guardar la imagen: {e}");
    }
}

/// Acciones globales que ofrece KDE, con sus nombres legibles.
fn kde_shortcuts() -> zbus::Result<Vec<KdeShortcut>> {
    type Info = (
        String,
        String,
        String,
        String,
        String,
        String,
        Vec<i32>,
        Vec<i32>,
    );
    const SERVICE: &str = "org.kde.kglobalaccel";
    let bus = blocking::Connection::session()?;
    let root = blocking::Proxy::new(&bus, SERVICE, "/kglobalaccel", "org.kde.KGlobalAccel")?;
    let components: Vec<OwnedObjectPath> = root.call("allComponents", &())?;
    let mut found = Vec::new();
    for path in components {
        let Some(component) = path.as_str().rsplit('/').next().map(str::to_owned) else {
            continue;
        };
        let proxy = blocking::Proxy::new(&bus, SERVICE, path, "org.kde.kglobalaccel.Component")?;
        let infos: Vec<Info> = proxy.call("allShortcutInfos", &()).unwrap_or_default();
        found.extend(infos.into_iter().map(|info| KdeShortcut {
            id: format!("{component}/{}", info.0),
            name: info.1,
            group: info.3,
        }));
    }
    found.sort_by(|a, b| (&a.group, &a.name).cmp(&(&b.group, &b.name)));
    Ok(found)
}

/// La app activa la sigue el programa de fondo; aquí solo se lee.
fn detect_app() -> Result<AppId> {
    if !service::is_running() {
        anyhow::bail!("inicia el anillo: es él quien sigue la app activa");
    }
    thread::sleep(DETECT_DELAY);
    let class = service::read_state("active").unwrap_or_default();
    Ok(AppId {
        class,
        desktop: String::new(),
    })
}

/// Nombre de una tecla en el formato de la configuración.
fn key_name(key: Key) -> Option<String> {
    let name = match key {
        Key::Escape => "esc".into(),
        Key::Plus => "plus".into(),
        Key::Minus => "-".into(),
        Key::Quote => "'".into(),
        _ => {
            let symbol = key.symbol_or_name();
            if symbol.len() == 1 {
                symbol.to_lowercase()
            } else {
                key.name().to_lowercase()
            }
        }
    };
    keys::parse(&name).is_ok().then_some(name)
}

/// Extrae de los eventos la combinación presionada, si hay una.
fn recorded_chord(events: &[Event], held: Modifiers) -> Option<String> {
    events.iter().find_map(|event| {
        let (key, modifiers) = match event {
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => (key_name(*key)?, *modifiers),
            // egui convierte estas combinaciones en eventos propios.
            Event::Copy => ("c".into(), held | Modifiers::CTRL),
            Event::Cut => ("x".into(), held | Modifiers::CTRL),
            Event::Paste(_) => ("v".into(), held | Modifiers::CTRL),
            _ => return None,
        };
        let mut parts = Vec::new();
        for (on, name) in [
            (modifiers.ctrl, "ctrl"),
            (modifiers.shift, "shift"),
            (modifiers.alt, "alt"),
        ] {
            if on {
                parts.push(name.to_owned());
            }
        }
        parts.push(key);
        Some(parts.join("+"))
    })
}

fn texture(ctx: &egui::Context, name: &str, image: &resvg::tiny_skia::Pixmap) -> TextureHandle {
    let size = [image.width() as usize, image.height() as usize];
    let image = ColorImage::from_rgba_premultiplied(size, image.data());
    ctx.load_texture(name, image, TextureOptions::LINEAR)
}

impl Gui {
    fn new(config: Config) -> Self {
        let (tx, shortcuts_rx) = mpsc::channel();
        thread::spawn(move || match kde_shortcuts() {
            Ok(list) => drop(tx.send(list)),
            Err(e) => eprintln!("No se pudieron listar las acciones de KDE: {e}"),
        });
        Gui {
            saved: config.clone(),
            config,
            profile: None,
            selected: 0,
            message: None,
            picker: None,
            recording: false,
            new_app: String::new(),
            detecting: None,
            confirm_close: false,
            ring: None,
            icon_names: render::icon_names(),
            icons: HashMap::new(),
            shortcuts: Vec::new(),
            shortcuts_rx,
            running: service::is_running(),
            installed: service::is_installed(),
            checked: Instant::now(),
            task: None,
        }
    }

    fn actions(&mut self) -> &mut Vec<Action> {
        match self.profile {
            Some(i) => &mut self.config.profiles[i].actions,
            None => &mut self.config.actions,
        }
    }

    fn show_profile(&mut self, profile: Option<usize>) {
        self.profile = profile;
        self.selected = 0;
        self.recording = false;
        self.new_app.clear();
    }

    fn save(&mut self) -> bool {
        match config::save(&self.config) {
            Ok(()) => {
                self.saved = self.config.clone();
                self.message = Some((GOOD, "Guardado. Se aplica al abrir el anillo.".into()));
                true
            }
            Err(e) => {
                self.message = Some((ERROR, format!("No se guardó: {e:#}")));
                false
            }
        }
    }

    fn run_task(&mut self, task: fn() -> Result<String>) {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || tx.send(task()));
        self.task = Some(rx);
        self.message = None;
    }

    fn icon(&mut self, ctx: &egui::Context, name: &str) -> Option<TextureHandle> {
        if !self.icons.contains_key(name) {
            let image = render::icon_image(name, 56).map(|p| texture(ctx, name, &p));
            self.icons.insert(name.to_owned(), image);
        }
        self.icons[name].clone()
    }

    fn background_work(&mut self, ctx: &egui::Context) {
        if let Ok(list) = self.shortcuts_rx.try_recv() {
            self.shortcuts = list;
        }
        if self.checked.elapsed() > Duration::from_secs(1) {
            self.running = service::is_running();
            self.installed = service::is_installed();
            self.checked = Instant::now();
        }
        ctx.request_repaint_after(Duration::from_secs(1));
        if let Some(task) = &self.task {
            ctx.request_repaint_after(Duration::from_millis(100));
            if let Ok(result) = task.try_recv() {
                self.task = None;
                self.running = service::is_running();
                self.installed = service::is_installed();
                self.message = Some(match result {
                    Ok(text) => (GOOD, text),
                    Err(e) => (ERROR, format!("{e:#}")),
                });
            }
        }

        if let Some((_, profile, rx)) = &self.detecting {
            ctx.request_repaint_after(Duration::from_millis(100));
            let Ok(result) = rx.try_recv() else { return };
            let profile = *profile;
            self.detecting = None;
            let id = result.map(|app| {
                if app.class.is_empty() {
                    app.desktop
                } else {
                    app.class
                }
            });
            self.message = Some(match id {
                Err(e) => (ERROR, format!("No se pudo detectar la app: {e:#}")),
                Ok(id) if id.is_empty() || id == APP_ID => (
                    ERROR,
                    "No detecté otra app. Cambia a su ventana durante la cuenta.".into(),
                ),
                Ok(id) => {
                    let apps = &mut self.config.profiles[profile].apps;
                    if !apps.contains(&id) {
                        apps.push(id.clone());
                    }
                    (GOOD, format!("App detectada: {id}"))
                }
            });
        }
        if self.recording {
            let chord = ctx.input_mut(|i| {
                let events = std::mem::take(&mut i.events);
                recorded_chord(&events, i.modifiers)
            });
            if let Some(chord) = chord {
                self.recording = false;
                let selected = self.selected;
                self.actions()[selected].set(Type::Keys, chord);
            }
        }
    }

    fn bottom_bar(&mut self, ui: &mut Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let (color, state) = if self.running {
                (GOOD, "• En marcha")
            } else {
                (ERROR, "• Detenido")
            };
            ui.colored_label(color, state);
            if self.running
                && let Some(status) = service::read_state("status").filter(|s| !s.is_empty())
            {
                let color = if status.starts_with("Listo") {
                    ui.visuals().weak_text_color()
                } else {
                    ERROR
                };
                ui.add(egui::Label::new(RichText::new(status).color(color)).truncate())
                    .on_hover_text("Estado del mouse");
            }
            ui.add_enabled_ui(self.task.is_none(), |ui| {
                if self.running {
                    if ui.button("Detener").clicked() {
                        self.run_task(|| service::stop().map(|()| "Detenido.".into()));
                    }
                } else if ui.button("Iniciar").clicked() {
                    self.run_task(|| service::start().map(|()| "En marcha.".into()));
                }
                if self.installed {
                    if ui
                        .button("Desinstalar")
                        .on_hover_text("Conserva tu configuración")
                        .clicked()
                    {
                        self.run_task(service::uninstall);
                    }
                } else if ui
                    .button("Instalar")
                    .on_hover_text("Arranca con tu sesión y aparece en el menú de aplicaciones")
                    .clicked()
                {
                    self.run_task(service::install);
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let changed = self.config != self.saved;
                let save = Button::new(RichText::new("Guardar").strong());
                if ui.add_enabled(changed, save).clicked() {
                    self.save();
                }
                if ui.add_enabled(changed, Button::new("Descartar")).clicked() {
                    self.config = self.saved.clone();
                    self.detecting = None;
                    self.show_profile(None);
                    self.message = None;
                }
                if let Some((color, text)) = &self.message {
                    ui.add(egui::Label::new(RichText::new(text).color(*color)).truncate());
                } else if changed {
                    ui.weak("Cambios sin guardar");
                }
            });
        });
        ui.add_space(4.0);
    }

    fn profile_list(&mut self, ui: &mut Ui) {
        ui.add_space(8.0);
        ui.heading("Anillos");
        ScrollArea::vertical()
            .max_height(ui.available_height() - 44.0)
            .show(ui, |ui| {
                let mut chosen = None;
                let names = std::iter::once("General")
                    .chain(self.config.profiles.iter().map(|p| p.name.as_str()));
                for (i, name) in names.enumerate() {
                    let profile = i.checked_sub(1);
                    let button = Button::selectable(self.profile == profile, name)
                        .min_size(vec2(ui.available_width(), 30.0));
                    if ui.add(button).clicked() {
                        chosen = Some(profile);
                    }
                }
                if let Some(profile) = chosen {
                    self.show_profile(profile);
                }
            });
        if ui.button("+ Agregar app").clicked() {
            self.config.profiles.push(Profile {
                name: "Nueva app".into(),
                apps: Vec::new(),
                actions: vec![
                    Action::new("Copiar", "edit-copy", Type::Keys, "ctrl+c"),
                    Action::new("Pegar", "edit-paste", Type::Keys, "ctrl+v"),
                    Action::new("Buscar", "edit-find", Type::Keys, "ctrl+f"),
                    Action::new("Deshacer", "edit-undo", Type::Keys, "ctrl+z"),
                ],
            });
            self.show_profile(Some(self.config.profiles.len() - 1));
        }
    }

    fn profile_header(&mut self, ui: &mut Ui) {
        let Some(index) = self.profile else {
            ui.heading("Anillo general");
            ui.weak("Se usa en las apps que no tienen un anillo propio.");
            return;
        };
        let mut delete = false;
        let profile = &mut self.config.profiles[index];
        ui.horizontal(|ui| {
            let title = ui.label("Nombre").id;
            ui.add(TextEdit::singleline(&mut profile.name).desired_width(180.0))
                .labelled_by(title);
            delete = ui.button("Eliminar anillo").clicked();
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Apps");
            let mut removed = None;
            for (i, app) in profile.apps.iter().enumerate() {
                if ui
                    .button(format!("{app}  ×"))
                    .on_hover_text("Quitar")
                    .clicked()
                {
                    removed = Some(i);
                }
            }
            if let Some(i) = removed {
                profile.apps.remove(i);
            }
            if profile.apps.is_empty() {
                ui.colored_label(ERROR, "ninguna: este anillo no aparecerá");
            }
        });
        ui.horizontal(|ui| {
            let field = TextEdit::singleline(&mut self.new_app)
                .hint_text("identificador")
                .desired_width(150.0);
            let entered = ui.add(field).lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            let name = self.new_app.trim().to_owned();
            if (ui
                .add_enabled(!name.is_empty(), Button::new("Agregar"))
                .clicked()
                || entered)
                && !name.is_empty()
            {
                if !profile.apps.contains(&name) {
                    profile.apps.push(name);
                }
                self.new_app.clear();
            }
            if let Some((start, ..)) = &self.detecting {
                let left = DETECT_DELAY
                    .saturating_sub(start.elapsed())
                    .as_secs_f32()
                    .ceil();
                ui.label(format!("Cambia a la ventana de la app… {left}"));
            } else if ui.button("Detectar app").clicked() {
                let (tx, rx) = mpsc::channel();
                thread::spawn(move || tx.send(detect_app()));
                self.detecting = Some((Instant::now(), index, rx));
            }
        });
        if delete {
            self.config.profiles.remove(index);
            // El índice que espera la detección podría ser otro perfil.
            self.detecting = None;
            self.show_profile(None);
        }
    }

    fn ring_view(&mut self, ui: &mut Ui) {
        let title = self
            .profile
            .map_or(String::new(), |i| self.config.profiles[i].name.clone());
        let selected = self.selected;
        let scale120 = (ui.pixels_per_point() * 120.0).round() as u32;
        let actions = self.actions().clone();
        let looks: Vec<_> = actions.iter().map(|a| (&a.label, &a.icon)).collect();
        let key = format!("{title:?}{selected}{scale120}{looks:?}");
        if self.ring.as_ref().is_none_or(|(k, _)| *k != key) {
            let mut renderer = render::Renderer::new(&title, &actions);
            match renderer.draw(Some(selected), scale120) {
                Ok(image) => self.ring = Some((key, texture(ui.ctx(), "ring", image))),
                Err(e) => self.message = Some((ERROR, format!("No se pudo dibujar: {e:#}"))),
            }
        }
        let side = ring::SIZE as f32;
        ui.vertical_centered(|ui| {
            let (rect, response) = ui.allocate_exact_size(vec2(side, side), Sense::click());
            if let Some((_, image)) = &self.ring {
                let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                ui.painter().image(image.id(), rect, uv, Color32::WHITE);
            }
            if response.clicked()
                && let Some(p) = response.interact_pointer_pos()
            {
                let d = p - rect.center();
                let hit = (0..actions.len()).find(|&i| {
                    let (x, y) = ring::bubble(i, actions.len());
                    (f64::from(d.x) - x).hypot(f64::from(d.y) - y) < 36.0
                });
                if let Some(i) = hit {
                    self.selected = i;
                    self.recording = false;
                }
            }
        });

        let count = actions.len();
        ui.horizontal(|ui| {
            let width = 316.0;
            ui.add_space(((ui.available_width() - width) / 2.0).max(0.0));
            if ui.button("< Mover").clicked() {
                let to = (selected + count - 1) % count;
                self.actions().swap(selected, to);
                self.selected = to;
            }
            if ui.button("Mover >").clicked() {
                let to = (selected + 1) % count;
                self.actions().swap(selected, to);
                self.selected = to;
            }
            if ui
                .add_enabled(count < 12, Button::new("+ Acción"))
                .clicked()
            {
                self.actions()
                    .insert(selected + 1, Action::new("Nueva", "", Type::Keys, ""));
                self.selected += 1;
            }
            if ui.add_enabled(count > 2, Button::new("Eliminar")).clicked() {
                self.actions().remove(selected);
                self.selected = selected.min(count - 2);
            }
        });
    }

    fn action_editor(&mut self, ui: &mut Ui) {
        ui.add_space(8.0);
        ui.heading("Acción");
        let selected = self.selected;
        let mut action = self.actions()[selected].clone();

        let title = ui.label("Nombre").id;
        ui.add(TextEdit::singleline(&mut action.label).desired_width(f32::INFINITY))
            .labelled_by(title);

        ui.label("Icono");
        ui.horizontal(|ui| {
            if let Some(icon) = self.icon(ui.ctx(), &action.icon) {
                ui.add(egui::Image::new(&icon).fit_to_exact_size(vec2(28.0, 28.0)));
            }
            if ui.button("Elegir…").clicked() {
                self.picker = Some(Picker::Icon(String::new()));
            }
        });
        ui.add(
            TextEdit::singleline(&mut action.icon)
                .hint_text("nombre o ruta a SVG/PNG")
                .desired_width(f32::INFINITY),
        );

        ui.add_space(6.0);
        let title = ui.label("Al elegirla").id;
        let (kind, value) = action.get();
        let (mut new_kind, mut value) = (kind, value.to_owned());
        let name = |kind| {
            TYPES
                .iter()
                .find(|(t, _)| *t == kind)
                .map_or("", |(_, n)| n)
        };
        ComboBox::from_id_salt("tipo")
            .width(ui.available_width())
            .selected_text(name(kind))
            .show_ui(ui, |ui| {
                for (t, text) in TYPES {
                    ui.selectable_value(&mut new_kind, t, text);
                }
            })
            .response
            .labelled_by(title);
        if new_kind != kind {
            value.clear();
            self.recording = false;
        }
        let hint = match new_kind {
            Type::Keys => "ctrl+shift+t",
            Type::Kde => "kwin/Overview",
            Type::Command => "konsole",
            Type::Media => "play-pause",
            Type::Url => "https://…",
        };
        ui.add(
            TextEdit::singleline(&mut value)
                .hint_text(hint)
                .desired_width(f32::INFINITY),
        );
        match new_kind {
            Type::Keys => {
                let text = if self.recording {
                    "Presiona la combinación…"
                } else {
                    "Grabar atajo"
                };
                if ui.add(Button::new(text).selected(self.recording)).clicked() {
                    self.recording = !self.recording;
                }
                ui.weak("Los que use KDE, como Alt+Tab, o con la tecla Super, escríbelos a mano: super+d.");
            }
            Type::Kde => {
                if let Some(s) = self.shortcuts.iter().find(|s| s.id == value) {
                    ui.weak(format!("{} · {}", s.group, s.name));
                }
                if ui.button("Elegir de la lista…").clicked() {
                    self.picker = Some(Picker::Kde(String::new()));
                }
            }
            Type::Command => {
                ui.weak("Se ejecuta con sh.");
            }
            Type::Media => {
                ui.horizontal_wrapped(|ui| {
                    for order in config::MEDIA {
                        if ui.selectable_label(value == order, order).clicked() {
                            value = order.into();
                        }
                    }
                });
                ui.weak("Funciona con cualquier reproductor.");
            }
            Type::Url => {}
        }
        action.set(new_kind, value);
        if let Err(e) = action.kind() {
            ui.colored_label(ERROR, format!("{e:#}"));
        }
        self.actions()[selected] = action;
    }

    fn show_picker(&mut self, ctx: &egui::Context) {
        let Some(mut picker) = self.picker.take() else {
            return;
        };
        let mut chosen = None;
        let response = Modal::new(egui::Id::unique("picker")).show(ctx, |ui| {
            ui.set_width(520.0);
            let (title, query) = match &mut picker {
                Picker::Icon(q) => ("Elegir icono", q),
                Picker::Kde(q) => ("Elegir acción de KDE", q),
            };
            ui.heading(title);
            let field = ui.add(
                TextEdit::singleline(query)
                    .hint_text("Buscar")
                    .desired_width(f32::INFINITY),
            );
            if ui.memory(|m| m.focused().is_none()) {
                field.request_focus();
            }
            let query = query.to_lowercase();
            match picker {
                Picker::Icon(_) => chosen = self.icon_grid(ui, &query),
                Picker::Kde(_) => {
                    let found: Vec<_> = self
                        .shortcuts
                        .iter()
                        .filter(|s| {
                            [&s.id, &s.name, &s.group]
                                .iter()
                                .any(|t| t.to_lowercase().contains(&query))
                        })
                        .collect();
                    ScrollArea::vertical()
                        .max_height(360.0)
                        .auto_shrink(false)
                        .show_rows(ui, 24.0, found.len(), |ui, rows| {
                            for s in &found[rows] {
                                if ui
                                    .selectable_label(false, format!("{} · {}", s.group, s.name))
                                    .clicked()
                                {
                                    chosen = Some(s.id.clone());
                                }
                            }
                        });
                }
            }
            ui.button("Cancelar").clicked()
        });
        let selected = self.selected;
        match (chosen, &picker) {
            (Some(name), Picker::Icon(_)) => self.actions()[selected].icon = name,
            (Some(id), Picker::Kde(_)) => self.actions()[selected].set(Type::Kde, id),
            (None, _) if !response.inner && !response.should_close() => self.picker = Some(picker),
            _ => {}
        }
    }

    fn icon_grid(&mut self, ui: &mut Ui, query: &str) -> Option<String> {
        const COLUMNS: usize = 10;
        let found: Vec<String> = self
            .icon_names
            .iter()
            .filter(|n| n.to_lowercase().contains(query))
            .cloned()
            .collect();
        let mut chosen = None;
        let rows = found.len().div_ceil(COLUMNS);
        ScrollArea::vertical()
            .max_height(360.0)
            .auto_shrink(false)
            .show_rows(ui, 40.0, rows, |ui, range| {
                for row in range {
                    ui.horizontal(|ui| {
                        for name in found.iter().skip(row * COLUMNS).take(COLUMNS) {
                            let (rect, response) =
                                ui.allocate_exact_size(vec2(40.0, 40.0), Sense::click());
                            if response.hovered() {
                                ui.painter().rect_filled(
                                    rect,
                                    6.0,
                                    ui.visuals().widgets.hovered.bg_fill,
                                );
                            }
                            if let Some(icon) = self.icon(ui.ctx(), name) {
                                egui::Image::new(&icon).paint_at(ui, rect.shrink(6.0));
                            }
                            if response.on_hover_text(name).clicked() {
                                chosen = Some(name.clone());
                            }
                        }
                    });
                }
            });
        chosen
    }

    fn close_dialog(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.viewport().close_requested()) && self.config != self.saved {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_close = true;
        }
        if !self.confirm_close {
            return;
        }
        Modal::new(egui::Id::unique("close")).show(ctx, |ui| {
            ui.heading("Hay cambios sin guardar");
            ui.horizontal(|ui| {
                let save = ui.button("Guardar y cerrar").clicked();
                let discard = ui.button("Cerrar sin guardar").clicked();
                if ui.button("Cancelar").clicked() {
                    self.confirm_close = false;
                }
                if discard {
                    self.saved = self.config.clone();
                }
                if discard || (save && self.save()) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if save {
                    self.confirm_close = false;
                }
            });
        });
    }
}

impl eframe::App for Gui {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.show(ui);
    }
}

impl Gui {
    fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.background_work(&ctx);
        Panel::bottom("estado").show(ui, |ui| self.bottom_bar(ui));
        Panel::left("anillos")
            .exact_size(180.0)
            .show(ui, |ui| self.profile_list(ui));
        Panel::right("accion").exact_size(280.0).show(ui, |ui| {
            ScrollArea::vertical().show(ui, |ui| self.action_editor(ui));
        });
        CentralPanel::default().show(ui, |ui| {
            ScrollArea::vertical().show(ui, |ui| {
                self.profile_header(ui);
                self.ring_view(ui);
            });
        });
        self.show_picker(&ctx);
        self.close_dialog(&ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::{Harness, kittest::Queryable};

    fn window() -> Harness<'static, Gui> {
        let gui = Gui::new(config::parse(config::DEFAULT).unwrap());
        let mut harness = Harness::builder()
            .with_size(vec2(1000.0, 640.0))
            .build_ui_state(|ui, gui: &mut Gui| gui.show(ui), gui);
        harness.run_steps(3);
        harness
    }

    fn click(harness: &mut Harness<Gui>, label: &str) {
        harness.get_by_label(label).click();
        harness.run_steps(3);
    }

    #[test]
    fn adds_an_app_and_edits_its_ring() {
        let mut h = window();
        click(&mut h, "+ Agregar app");
        assert_eq!(h.state().profile, Some(5));
        click(&mut h, "+ Acción");
        assert_eq!(
            (
                h.state().selected,
                h.state().config.profiles[5].actions.len()
            ),
            (1, 5)
        );

        click(&mut h, "Grabar atajo");
        assert!(h.state().recording);
        h.key_press_modifiers(Modifiers::CTRL, Key::K);
        h.run_steps(3);
        assert!(!h.state().recording);
        assert_eq!(
            h.state().config.profiles[5].actions[1].get(),
            (Type::Keys, "ctrl+k")
        );

        click(&mut h, "Mover >");
        assert_eq!(h.state().config.profiles[5].actions[2].label, "Nueva");
        click(&mut h, "Eliminar");
        assert_eq!(h.state().config.profiles[5].actions.len(), 4);
        click(&mut h, "Eliminar anillo");
        assert_eq!(h.state().profile, None);
        assert_eq!(h.state().config, h.state().saved);
    }

    #[test]
    fn discard_restores_everything() {
        let mut h = window();
        click(&mut h, "Kitty");
        click(&mut h, "Eliminar anillo");
        assert_eq!(h.state().config.profiles.len(), 4);
        click(&mut h, "Descartar");
        assert_eq!(h.state().config, h.state().saved);
    }

    #[test]
    fn picks_an_icon() {
        let mut h = window();
        click(&mut h, "Elegir…");
        assert!(h.state().picker.is_some());
        h.state_mut().picker = Some(Picker::Icon("media-skip-forward".into()));
        h.run_steps(3);
        click(&mut h, "Cancelar");
        assert!(h.state().picker.is_none());
        assert_eq!(h.state().config, h.state().saved);
    }

    fn press(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn records_chords_the_daemon_understands() {
        let ctrl_shift = Modifiers::CTRL | Modifiers::SHIFT;
        for (event, held, expected) in [
            (press(Key::T, ctrl_shift), ctrl_shift, "ctrl+shift+t"),
            (
                press(Key::ArrowLeft, Modifiers::ALT),
                Modifiers::ALT,
                "alt+left",
            ),
            (press(Key::Escape, Modifiers::NONE), Modifiers::NONE, "esc"),
            (press(Key::F5, Modifiers::NONE), Modifiers::NONE, "f5"),
            (
                press(Key::PageDown, Modifiers::CTRL),
                Modifiers::CTRL,
                "ctrl+pagedown",
            ),
            (
                press(Key::Plus, Modifiers::CTRL),
                Modifiers::CTRL,
                "ctrl+plus",
            ),
            (
                press(Key::Minus, Modifiers::CTRL),
                Modifiers::CTRL,
                "ctrl+-",
            ),
            (press(Key::Num1, Modifiers::CTRL), Modifiers::CTRL, "ctrl+1"),
            (Event::Copy, ctrl_shift, "ctrl+shift+c"),
            (Event::Paste("texto".into()), Modifiers::CTRL, "ctrl+v"),
        ] {
            let chord = recorded_chord(&[event], held).expect(expected);
            assert_eq!(chord, expected);
            assert!(keys::parse(&chord).is_ok());
        }
        assert_eq!(
            recorded_chord(&[Event::Text("a".into())], Modifiers::NONE),
            None
        );
    }
}
