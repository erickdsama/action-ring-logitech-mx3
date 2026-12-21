//! Overlay de Wayland: una superficie transparente por pantalla que recibe el
//! puntero (y así revela dónde está el cursor) y una subsuperficie con el anillo.

use std::{
    sync::{Arc, mpsc::Sender},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result, anyhow};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, Region},
    delegate_dispatch2, delegate_registry,
    dispatch2::Dispatch2,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::{
            EventLoop, LoopSignal,
            channel::{Channel, Event as ChannelEvent},
        },
        calloop_wayland_source::WaylandSource,
        client::{
            Connection, Proxy, QueueHandle,
            backend::ObjectData,
            globals::registry_queue_init,
            protocol::{
                wl_output::{Transform, WlOutput},
                wl_pointer::WlPointer,
                wl_seat::WlSeat,
                wl_shm,
                wl_subsurface::WlSubsurface,
                wl_surface::WlSurface,
            },
        },
        protocols::wp::{
            cursor_shape::v1::client::wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
            fractional_scale::v1::client::{
                wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
                wp_fractional_scale_v1::{self, WpFractionalScaleV1},
            },
            viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
        },
        protocols_misc::zwp_virtual_keyboard_v1::client::{
            zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
            zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
        },
        protocols_wlr::foreign_toplevel::v1::client::{
            zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
            zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
        },
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        pointer::{
            PointerEvent, PointerEventKind, PointerHandler, cursor_shape::CursorShapeManager,
        },
    },
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
    subcompositor::SubcompositorState,
};

use crate::{
    actions,
    config::Kind,
    config::{self, Config},
    focus::AppId,
    hid::ButtonEvent,
    keys::{self, Chord},
    render::Renderer,
    ring::{self, Outcome, Ring},
    service, vkbd,
};

const BTN_LEFT: u32 = 0x110;

#[derive(Debug)]
pub enum Message {
    Button(ButtonEvent),
    /// Abrir o cerrar sin el botón del mouse (SIGUSR1).
    Toggle,
    /// Cambió la app activa.
    Focus(AppId),
    Quit,
}

/// Datos de los objetos cuyo único evento posible no nos interesa.
struct NoEvents;
/// Escala fraccionaria de la superficie indicada.
struct ScaleOf(WlSurface);

macro_rules! no_events {
    ($($t:ty),*) => {$(
        impl Dispatch2<$t, App> for NoEvents {
            fn event(&self, _: &mut App, _: &$t, _: <$t as Proxy>::Event, _: &Connection, _: &QueueHandle<App>) {}
        }
    )*};
}
no_events!(
    WpViewporter,
    WpViewport,
    WpFractionalScaleManagerV1,
    ZwpVirtualKeyboardManagerV1,
    ZwpVirtualKeyboardV1
);

/// Lista de ventanas abiertas (protocolo de wlroots: Sway, Hyprland, niri...).
struct Toplevels;
/// Una ventana de esa lista.
struct ToplevelData;

struct Toplevel {
    handle: ZwlrForeignToplevelHandleV1,
    app_id: String,
    activated: bool,
}

impl Dispatch2<ZwlrForeignToplevelManagerV1, App> for Toplevels {
    fn event(
        &self,
        app: &mut App,
        _: &ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } = event {
            app.toplevels.push(Toplevel {
                handle: toplevel,
                app_id: String::new(),
                activated: false,
            });
        }
    }

    fn event_created_child(_: u16, qh: &QueueHandle<App>) -> Arc<dyn ObjectData> {
        qh.make_data::<ZwlrForeignToplevelHandleV1, _>(ToplevelData)
    }
}

impl Dispatch2<ZwlrForeignToplevelHandleV1, App> for ToplevelData {
    fn event(
        &self,
        app: &mut App,
        handle: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        use zwlr_foreign_toplevel_handle_v1::{Event, State};
        let Some(index) = app.toplevels.iter().position(|t| t.handle == *handle) else {
            return;
        };
        match event {
            Event::AppId { app_id } => app.toplevels[index].app_id = app_id,
            Event::State { state } => {
                let activated = State::Activated as u32;
                app.toplevels[index].activated = state
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|c| u32::from_ne_bytes(*c) == activated);
            }
            Event::Done => {
                let toplevel = &app.toplevels[index];
                if toplevel.activated {
                    let id = AppId {
                        class: toplevel.app_id.clone(),
                        desktop: String::new(),
                    };
                    app.set_active(id);
                }
            }
            Event::Closed => {
                let toplevel = app.toplevels.remove(index);
                toplevel.handle.destroy();
                if toplevel.activated {
                    app.set_active(AppId::default());
                }
            }
            _ => {}
        }
    }
}

impl Dispatch2<WpFractionalScaleV1, App> for ScaleOf {
    fn event(
        &self,
        app: &mut App,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event
            && let Some(screen) = app.screen_mut(&self.0)
            && screen.scale120 != scale
        {
            screen.scale120 = scale;
            app.redraw();
        }
    }
}

struct RingSurface {
    surface: WlSurface,
    subsurface: WlSubsurface,
    viewport: WpViewport,
}

impl Drop for RingSurface {
    fn drop(&mut self) {
        self.viewport.destroy();
        self.subsurface.destroy();
        self.surface.destroy();
    }
}

struct Screen {
    // El orden importa: primero se destruye el anillo y al final la capa.
    ring_surface: Option<RingSurface>,
    viewport: WpViewport,
    fractional: Option<WpFractionalScaleV1>,
    layer: LayerSurface,
    size: (u32, u32),
    scale120: u32,
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.ring_surface = None;
        self.viewport.destroy();
        if let Some(fractional) = &self.fractional {
            fractional.destroy();
        }
    }
}

struct Session {
    screens: Vec<Screen>,
    /// Existe desde que el puntero entra en alguna pantalla.
    ring: Option<Ring>,
    opened: Instant,
    sticky: bool,
    /// Perfil fijado al abrir, aunque luego cambie la ventana activa.
    profile: Option<usize>,
}

pub struct App {
    registry: RegistryState,
    outputs: OutputState,
    seats: SeatState,
    shm: Shm,
    compositor: CompositorState,
    subcompositor: SubcompositorState,
    layer_shell: LayerShell,
    viewporter: WpViewporter,
    // Opcionales: no todos los escritorios los ofrecen.
    fractional: Option<WpFractionalScaleManagerV1>,
    cursor_shapes: Option<CursorShapeManager>,
    pointer: Option<(WlPointer, Option<WpCursorShapeDeviceV1>)>,
    virtual_keyboards: Option<ZwpVirtualKeyboardManagerV1>,
    /// Se crea al enviar el primer atajo, ya con su mapa de teclas: un teclado
    /// sin mapa confunde a algunas apps.
    virtual_keyboard: Option<ZwpVirtualKeyboardV1>,
    seat: Option<WlSeat>,
    clock: Instant,
    toplevels: Vec<Toplevel>,
    pool: SlotPool,
    qh: QueueHandle<App>,
    signal: LoopSignal,
    config: Config,
    /// Uno para el anillo general y luego uno por perfil.
    renderers: Vec<Renderer>,
    keys: Option<Sender<Vec<Chord>>>,
    active_app: AppId,
    /// Fecha de la configuración cargada, para notar cambios al abrir.
    config_date: Option<SystemTime>,
    session: Option<Session>,
}

/// Uno para el anillo general y luego uno por perfil.
fn renderers(config: &Config) -> Vec<Renderer> {
    let profiles = config
        .profiles
        .iter()
        .map(|p| Renderer::new(&p.name, &p.actions));
    std::iter::once(Renderer::new("", &config.actions))
        .chain(profiles)
        .collect()
}

/// `kwin_focus`: KWin ya informa de la app activa por otra vía.
pub fn run(config: Config, kwin_focus: bool, messages: Channel<Message>) -> Result<()> {
    let conn = Connection::connect_to_env().context("no hay una sesión de Wayland")?;
    let (globals, queue) = registry_queue_init::<App>(&conn)?;
    let qh = queue.handle();
    let mut event_loop: EventLoop<App> = EventLoop::try_new()?;

    let compositor = CompositorState::bind(&globals, &qh)?;
    let shm = Shm::bind(&globals, &qh)?;
    let mut renderers = renderers(&config);
    // Carga las fuentes ya, para que el primer anillo abra sin espera.
    for renderer in &mut renderers {
        renderer.draw(Some(0), 120)?;
    }
    let mut app = App {
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        seats: SeatState::new(&globals, &qh),
        subcompositor: SubcompositorState::bind(compositor.wl_compositor().clone(), &globals, &qh)?,
        layer_shell: LayerShell::bind(&globals, &qh)
            .context("el escritorio no admite layer-shell (GNOME no lo ofrece)")?,
        viewporter: globals.bind(&qh, 1..=1, NoEvents)?,
        fractional: globals.bind(&qh, 1..=1, NoEvents).ok(),
        cursor_shapes: CursorShapeManager::bind(&globals, &qh).ok(),
        pointer: None,
        virtual_keyboards: globals.bind(&qh, 1..=1, NoEvents).ok(),
        virtual_keyboard: None,
        seat: None,
        clock: Instant::now(),
        toplevels: Vec::new(),
        pool: SlotPool::new(1 << 20, &shm)?,
        compositor,
        shm,
        qh: qh.clone(),
        signal: event_loop.get_signal(),
        config,
        renderers,
        keys: None,
        active_app: AppId::default(),
        config_date: config::modified(),
        session: None,
    };

    if !kwin_focus {
        let toplevels: Option<ZwlrForeignToplevelManagerV1> =
            globals.bind(&qh, 1..=3, Toplevels).ok();
        if toplevels.is_none() {
            eprintln!(
                "Este escritorio no informa de la app activa: se usará siempre el anillo general."
            );
        }
    }
    // Los asientos que ya existían no siempre llegan por `new_seat`.
    if let Some(seat) = app.seats.seats().next() {
        app.new_seat(&conn, &qh, seat);
    }
    app.start_keys();
    service::write_state("active", "");

    let handle = event_loop.handle();
    WaylandSource::new(conn, queue)
        .insert(handle.clone())
        .map_err(|e| anyhow!("{e}"))?;
    handle
        .insert_source(messages, |event, _, app| match event {
            ChannelEvent::Msg(message) => app.message(message),
            ChannelEvent::Closed => app.signal.stop(),
        })
        .map_err(|e| anyhow!("{e}"))?;
    event_loop.run(None::<Duration>, &mut app, |_| {})?;
    Ok(())
}

impl App {
    fn message(&mut self, message: Message) {
        match message {
            Message::Quit => {
                self.session = None;
                self.signal.stop();
            }
            // Con el anillo ya abierto, volver a presionar lo cierra.
            Message::Button(ButtonEvent::Down) | Message::Toggle if self.session.is_some() => {
                self.session = None;
            }
            Message::Focus(app) => self.set_active(app),
            Message::Button(ButtonEvent::Down) => self.open(false),
            Message::Toggle => self.open(true),
            Message::Button(ButtonEvent::Up) => {
                let Some(session) = &mut self.session else {
                    return;
                };
                let outcome = match &mut session.ring {
                    Some(ring) => ring.release(session.opened.elapsed()),
                    // Se soltó antes de que el overlay apareciera: fue un clic.
                    None => {
                        session.sticky = true;
                        Outcome::Stay
                    }
                };
                self.finish(outcome);
            }
        }
    }

    fn set_active(&mut self, app: AppId) {
        if app != self.active_app {
            let id = if app.class.is_empty() {
                &app.desktop
            } else {
                &app.class
            };
            // La ventana de configuración lo lee para "Detectar app".
            service::write_state("active", id);
            self.active_app = app;
        }
    }

    /// Los atajos van por teclado virtual si el escritorio lo ofrece; si no, por
    /// el portal, que se inicia solo si alguna acción los usa.
    fn start_keys(&mut self) {
        if self.virtual_keyboards.is_none() && self.keys.is_none() && self.config.uses_keys() {
            self.keys = Some(keys::start());
        }
    }

    /// Aplica la configuración si el archivo cambió; si tiene errores, sigue la anterior.
    fn reload_if_changed(&mut self) {
        let date = config::modified();
        if date.is_none() || date == self.config_date {
            return;
        }
        self.config_date = date;
        match config::load() {
            Ok(config) => {
                if config.button != self.config.button {
                    eprintln!("El cambio de botón se aplicará al reiniciar.");
                }
                self.renderers = renderers(&config);
                self.config = config;
                self.start_keys();
                eprintln!("Configuración actualizada.");
            }
            Err(e) => eprintln!("Conservo la configuración anterior: {e:#}"),
        }
    }

    fn open(&mut self, sticky: bool) {
        self.reload_if_changed();
        let profile = self.config.profile_for(&self.active_app);
        let screens = self
            .outputs
            .outputs()
            .map(|output| {
                let surface = self.compositor.create_surface(&self.qh);
                let viewport = self.viewporter.get_viewport(&surface, &self.qh, NoEvents);
                let fractional = self.fractional.as_ref().map(|manager| {
                    manager.get_fractional_scale(&surface, &self.qh, ScaleOf(surface.clone()))
                });
                let layer = self.layer_shell.create_layer_surface(
                    &self.qh,
                    surface,
                    Layer::Overlay,
                    Some("actions-ring"),
                    Some(&output),
                );
                layer.set_anchor(Anchor::all());
                layer.set_exclusive_zone(-1);
                layer.set_keyboard_interactivity(KeyboardInteractivity::None);
                layer.commit();
                Screen {
                    ring_surface: None,
                    viewport,
                    fractional,
                    layer,
                    size: (0, 0),
                    scale120: 120,
                }
            })
            .collect();
        self.session = Some(Session {
            screens,
            ring: None,
            opened: Instant::now(),
            sticky,
            profile,
        });
    }

    fn finish(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Stay => {}
            Outcome::Close => self.session = None,
            Outcome::Run(i) => {
                let Some(session) = self.session.take() else {
                    return;
                };
                let profile = session.profile;
                drop(session);
                let action = &self.config.actions_of(profile)[i];
                let keyboard = match (&self.virtual_keyboards, &self.seat) {
                    (Some(manager), Some(seat)) => Some(
                        self.virtual_keyboard
                            .get_or_insert_with(|| {
                                manager.create_virtual_keyboard(seat, &self.qh, NoEvents)
                            })
                            .clone(),
                    ),
                    _ => None,
                };
                match (action.kind(), keyboard) {
                    (Ok(Kind::Keys(chords)), Some(keyboard)) => {
                        if let Err(e) = vkbd::send(&keyboard, &chords, &self.clock) {
                            eprintln!("No se envió el atajo de «{}»: {e:#}", action.label);
                        }
                    }
                    _ => actions::run(action, self.keys.as_ref()),
                }
            }
        }
    }

    fn screen_mut(&mut self, surface: &WlSurface) -> Option<&mut Screen> {
        let screens = &mut self.session.as_mut()?.screens;
        screens.iter_mut().find(|s| s.layer.wl_surface() == surface)
    }

    /// El puntero apareció en una pantalla: ahí va el anillo.
    fn place_ring(&mut self, surface: &WlSurface, position: (f64, f64)) -> Result<()> {
        let (qh, subcompositor) = (&self.qh, &self.subcompositor);
        let Some(session) = &mut self.session else {
            return Ok(());
        };
        if session.ring.is_some() {
            return Ok(());
        }
        let Some(screen) = session
            .screens
            .iter_mut()
            .find(|s| s.layer.wl_surface() == surface)
        else {
            return Ok(());
        };
        let count = self.config.actions_of(session.profile).len();
        let ring = Ring::new(position, screen.size, count, session.sticky);

        let (subsurface, ring_wl) = subcompositor.create_subsurface(surface.clone(), qh);
        let (x, y) = ring.corner();
        subsurface.set_position(x, y);
        subsurface.set_desync();
        // Sin región de entrada: el puntero siempre queda en la superficie base.
        let empty = Region::new(&self.compositor)?;
        ring_wl.set_input_region(Some(empty.wl_region()));
        let viewport = self.viewporter.get_viewport(&ring_wl, qh, NoEvents);
        viewport.set_destination(ring::SIZE, ring::SIZE);
        screen.ring_surface = Some(RingSurface {
            surface: ring_wl,
            subsurface,
            viewport,
        });
        session.ring = Some(ring);

        self.redraw();
        // La posición de la subsuperficie se aplica con el commit de la base.
        surface.commit();
        Ok(())
    }

    fn redraw(&mut self) {
        if let Err(e) = self.try_redraw() {
            eprintln!("No se pudo dibujar el anillo: {e:#}");
            self.session = None;
        }
    }

    fn try_redraw(&mut self) -> Result<()> {
        let Some(session) = &self.session else {
            return Ok(());
        };
        let Some(ring) = &session.ring else {
            return Ok(());
        };
        let Some((screen, target)) = session
            .screens
            .iter()
            .find_map(|s| Some((s, s.ring_surface.as_ref()?)))
        else {
            return Ok(());
        };
        let image = self.renderers[session.profile.map_or(0, |i| i + 1)]
            .draw(ring.selected, screen.scale120)?;
        let side = image.width() as i32;
        let (buffer, canvas) =
            self.pool
                .create_buffer(side, side, side * 4, wl_shm::Format::Argb8888)?;
        for (dst, src) in canvas
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(image.data().as_chunks::<4>().0)
        {
            *dst = [src[2], src[1], src[0], src[3]];
        }
        buffer.attach_to(&target.surface)?;
        target.surface.damage_buffer(0, 0, side, side);
        target.surface.commit();
        Ok(())
    }

    /// Muestra la superficie base: un píxel transparente estirado a la pantalla.
    fn map_screen(&mut self, layer: &LayerSurface, size: (u32, u32)) -> Result<()> {
        let (buffer, canvas) = self.pool.create_buffer(1, 1, 4, wl_shm::Format::Argb8888)?;
        canvas.fill(0);
        let Some(screen) = self.screen_mut(layer.wl_surface()) else {
            return Ok(());
        };
        screen.size = size;
        screen
            .viewport
            .set_destination(size.0 as i32, size.1 as i32);
        buffer.attach_to(layer.wl_surface())?;
        layer.wl_surface().damage_buffer(0, 0, 1, 1);
        layer.commit();
        Ok(())
    }
}

impl LayerShellHandler for App {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if self.screen_mut(layer.wl_surface()).is_some() {
            self.session = None;
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        if let Err(e) = self.map_screen(layer, configure.new_size) {
            eprintln!("No se pudo abrir el overlay: {e:#}");
            self.session = None;
        }
    }
}

impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            if self.screen_mut(&event.surface).is_none() {
                continue;
            }
            match event.kind {
                PointerEventKind::Enter { serial } => {
                    if let Some((_, Some(shape))) = &self.pointer {
                        shape.set_shape(serial, Shape::Default);
                    }
                    if let Err(e) = self.place_ring(&event.surface, event.position) {
                        eprintln!("No se pudo colocar el anillo: {e:#}");
                        self.session = None;
                    }
                }
                PointerEventKind::Motion { .. } => {
                    let ring = self.session.as_mut().and_then(|s| s.ring.as_mut());
                    if ring.is_some_and(|r| r.motion(event.position)) {
                        self.redraw();
                    }
                }
                PointerEventKind::Press { button, .. } => {
                    let outcome = match self.session.as_ref().and_then(|s| s.ring.as_ref()) {
                        Some(ring) if button == BTN_LEFT => ring.confirm(),
                        _ => Outcome::Close,
                    };
                    self.finish(outcome);
                }
                _ => {}
            }
        }
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, seat: WlSeat) {
        self.seat.get_or_insert(seat);
    }
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            match self.seats.get_pointer(qh, &seat) {
                Ok(pointer) => {
                    let shape = self
                        .cursor_shapes
                        .as_ref()
                        .map(|m| m.get_shape_device(&pointer, qh));
                    self.pointer = Some((pointer, shape));
                }
                Err(e) => eprintln!("No se pudo usar el puntero: {e}"),
            }
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer
            && let Some((pointer, shape)) = self.pointer.take()
        {
            if let Some(shape) = shape {
                shape.destroy();
            }
            pointer.release();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlSeat) {}
}

impl CompositorHandler for App {
    /// Escala entera: solo cuenta si el escritorio no ofrece escala fraccionaria.
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &WlSurface,
        factor: i32,
    ) {
        if let Some(screen) = self.screen_mut(surface)
            && screen.fractional.is_none()
            && screen.scale120 != factor as u32 * 120
        {
            screen.scale120 = factor as u32 * 120;
            self.redraw();
        }
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: u32) {}
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &WlOutput,
    ) {
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {}
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(App);
delegate_dispatch2!(App);
