//! Dibujo del anillo con resvg.

use std::{
    collections::{BTreeSet, HashMap},
    fmt::Write,
    fs,
    path::PathBuf,
    sync::LazyLock,
};

use anyhow::{Context, Result};
use resvg::{
    tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform},
    usvg::{FontdbResolver, Options, Resolvers, Tree},
};

use crate::{config::Action, ring};

const BUBBLE_RADIUS: f64 = 34.0;
const ICON_SIZE: f32 = 28.0;

/// Compartidas: cargar las fuentes del sistema es lo más lento de todo.
static FONTS: LazyLock<FontdbResolver> = LazyLock::new(FontdbResolver::system);

enum Image {
    Svg(Box<Tree>),
    Png(Pixmap),
}

struct Icon {
    image: Image,
    /// Iconos monocromos de temas claros: se pintan de blanco para que se vean
    /// sobre las burbujas oscuras.
    tint: bool,
}

impl Icon {
    /// Dibuja el icono centrado en `center`, con su lado mayor de `side` píxeles.
    fn paint(&self, target: &mut Pixmap, center: (f32, f32), side: f32) {
        let (w, h) = match &self.image {
            Image::Svg(t) => (t.size().width(), t.size().height()),
            Image::Png(p) => (p.width() as f32, p.height() as f32),
        };
        let zoom = side / w.max(h);
        let edge = side.ceil() as u32;
        let Some(mut layer) = Pixmap::new(edge, edge) else {
            return;
        };
        let transform = Transform::from_translate((side - w * zoom) / 2.0, (side - h * zoom) / 2.0)
            .pre_scale(zoom, zoom);
        match &self.image {
            Image::Svg(t) => resvg::render(t, transform, &mut layer.as_mut()),
            Image::Png(p) => {
                let paint = PixmapPaint {
                    quality: FilterQuality::Bilinear,
                    ..Default::default()
                };
                layer.draw_pixmap(0, 0, p.as_ref(), &paint, transform, None);
            }
        }
        if self.tint {
            for pixel in layer.data_mut().as_chunks_mut::<4>().0 {
                // RGBA premultiplicado: blanco con la misma opacidad.
                *pixel = [pixel[3]; 4];
            }
        }
        let paint = PixmapPaint::default();
        let corner = Transform::from_translate(center.0 - side / 2.0, center.1 - side / 2.0);
        target.draw_pixmap(0, 0, layer.as_ref(), &paint, corner, None);
    }
}

/// Avisa una sola vez por icono: el mismo puede repetirse en varios anillos.
fn warn_missing(name: &str) {
    static WARNED: std::sync::Mutex<BTreeSet<String>> = std::sync::Mutex::new(BTreeSet::new());
    let mut warned = WARNED.lock().unwrap_or_else(|e| e.into_inner());
    if warned.insert(name.to_owned()) {
        eprintln!("No encontré el icono «{name}»; en su lugar se muestra una inicial.");
    }
}

pub struct Renderer {
    /// Se muestra en el centro mientras no hay selección.
    title: String,
    labels: Vec<String>,
    icons: Vec<Option<Icon>>,
    /// Imágenes ya dibujadas, por selección y escala (en 1/120).
    cache: HashMap<(Option<usize>, u32), Pixmap>,
}

/// Temas en orden de preferencia: primero los pensados para fondo oscuro.
const THEMES: [(&str, bool); 7] = [
    ("breeze-dark", true),
    ("Papirus-Dark", true),
    ("breeze", false),
    ("Papirus", false),
    ("Adwaita", false),
    ("AdwaitaLegacy", false),
    ("hicolor", true),
];

/// Carpetas de iconos con sus imágenes, y si sus iconos van pintados de blanco.
static ICON_DIRS: LazyLock<Vec<(PathBuf, bool)>> = LazyLock::new(|| {
    let mut bases: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        let data = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty());
        bases.push(data.map_or_else(|| PathBuf::from(&home).join(".local/share"), PathBuf::from));
        bases.push(PathBuf::from(home).join(".icons"));
    }
    let system = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
    let system = if system.is_empty() {
        "/usr/local/share:/usr/share".into()
    } else {
        system
    };
    bases.extend(
        system
            .split(':')
            .filter(|d| !d.is_empty())
            .map(PathBuf::from),
    );
    bases.push("/var/lib/flatpak/exports/share".into());

    let mut found = Vec::new();
    for (theme, keep_colors) in THEMES {
        let mut dirs = Vec::new();
        for base in &bases {
            let root = if base.ends_with(".icons") {
                base.join(theme)
            } else {
                base.join("icons").join(theme)
            };
            collect_dirs(&root, 3, &mut dirs);
        }
        // Tamaños cercanos a los de las burbujas primero.
        dirs.sort_by_key(|d| size_rank(d));
        for dir in dirs {
            let colorful = keep_colors || dir.components().any(|c| c.as_os_str() == "apps");
            found.push((dir, !colorful));
        }
    }
    found.push(("/usr/share/pixmaps".into(), false));
    found
});

fn collect_dirs(dir: &std::path::Path, depth: u32, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut has_images = false;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth > 0 {
                collect_dirs(&path, depth - 1, out);
            }
        } else if path.extension().is_some_and(|e| e == "svg" || e == "png") {
            has_images = true;
        }
    }
    if has_images {
        out.push(dir.to_path_buf());
    }
}

/// Vectoriales primero; entre PNG, los más grandes (se reducen sin perder nitidez).
fn size_rank(dir: &std::path::Path) -> u32 {
    let text = dir.to_string_lossy();
    let sizes = [
        "scalable", "symbolic", "48", "64", "32", "128", "256", "24", "22", "16",
    ];
    sizes
        .iter()
        .position(|s| text.contains(s))
        .map_or(99, |i| i as u32)
}

fn find_icon(name: &str) -> Option<(PathBuf, bool)> {
    if name.is_empty() {
        return None;
    }
    if name.starts_with('/') {
        return Some((PathBuf::from(name), false)).filter(|(p, _)| p.is_file());
    }
    // Adwaita solo trae muchas acciones en versión "-symbolic". Se prefiere un
    // SVG de cualquier tema antes que un PNG.
    for ext in ["svg", "png"] {
        for (dir, tint) in ICON_DIRS.iter() {
            for candidate in [name.to_owned(), format!("{name}-symbolic")] {
                let path = dir.join(format!("{candidate}.{ext}"));
                if path.is_file() {
                    return Some((path, *tint || candidate.ends_with("-symbolic")));
                }
            }
        }
    }
    None
}

/// Nombres de todos los iconos que se pueden usar.
pub fn icon_names() -> Vec<String> {
    let files = ICON_DIRS
        .iter()
        .filter_map(|(d, _)| fs::read_dir(d).ok())
        .flatten()
        .flatten();
    let names: BTreeSet<String> = files
        .map(|f| f.path())
        .filter(|p| p.extension().is_some_and(|e| e == "svg" || e == "png"))
        .filter_map(|p| {
            Some(
                p.file_stem()?
                    .to_str()?
                    .trim_end_matches("-symbolic")
                    .to_owned(),
            )
        })
        .collect();
    names.into_iter().collect()
}

/// Un icono suelto, de `side` píxeles.
pub fn icon_image(name: &str, side: u32) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(side, side)?;
    let center = side as f32 / 2.0;
    load_icon(name)?.paint(&mut pixmap, (center, center), side as f32);
    Some(pixmap)
}

fn load_icon(name: &str) -> Option<Icon> {
    let (path, tint) = find_icon(name)?;
    let data = fs::read(&path).ok()?;
    let image = if path.extension().is_some_and(|e| e == "png") {
        Image::Png(Pixmap::decode_png(&data).ok()?)
    } else {
        Image::Svg(Box::new(
            Tree::from_data(&data, &Options::default(), &Resolvers::default()).ok()?,
        ))
    };
    Some(Icon { image, tint })
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Reparte el texto en líneas cortas para que quepa en el centro.
fn wrap(text: &str, max: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(line) if line.chars().count() + 1 + word.chars().count() <= max => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.to_owned()),
        }
    }
    lines
}

impl Renderer {
    pub fn new(title: &str, actions: &[Action]) -> Self {
        let icons = actions.iter().map(|a| {
            let icon = load_icon(&a.icon);
            if icon.is_none() && !a.icon.is_empty() {
                warn_missing(&a.icon);
            }
            icon
        });
        Renderer {
            title: title.to_owned(),
            icons: icons.collect(),
            labels: actions.iter().map(|a| a.label.clone()).collect(),
            cache: HashMap::new(),
        }
    }

    fn svg(&self, selected: Option<usize>) -> String {
        let size = ring::SIZE;
        let c = f64::from(size) / 2.0;
        let mut svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" font-family="Noto Sans, DejaVu Sans, Cantarell, Liberation Sans, sans-serif" text-anchor="middle" fill="#fcfcfc"><circle cx="{c}" cy="{c}" r="60" fill="#1b1e20" fill-opacity="0.9" stroke="#ffffff" stroke-opacity="0.14"/>"##
        );
        for (i, label) in self.labels.iter().enumerate() {
            let (x, y) = ring::bubble(i, self.labels.len());
            let (x, y) = (c + x, c + y);
            let active = selected == Some(i);
            // Con muchas acciones las burbujas se achican para no encimarse.
            let spacing = ring::ORBIT * (std::f64::consts::PI / self.labels.len() as f64).sin();
            let base = BUBBLE_RADIUS.min(spacing - 2.0);
            let (r, fill) = if active {
                (base + 4.0, "#1d8fc9")
            } else {
                (base, "#1b1e20")
            };
            let _ = write!(
                svg,
                r##"<circle cx="{x:.2}" cy="{y:.2}" r="{r:.2}" fill="{fill}" fill-opacity="{}" stroke="#ffffff" stroke-opacity="{}"/>"##,
                if active { 1.0 } else { 0.9 },
                if active { 0.6 } else { 0.14 },
            );
            if self.icons[i].is_none() {
                let initial: String = label.chars().take(1).flat_map(char::to_uppercase).collect();
                let _ = write!(
                    svg,
                    r#"<text x="{x:.2}" y="{:.2}" font-size="24">{}</text>"#,
                    y + 8.5,
                    escape(&initial)
                );
            }
        }
        let (text, opacity) = match selected {
            Some(i) => (self.labels[i].as_str(), 1.0),
            None => (self.title.as_str(), 0.6),
        };
        match text {
            text if !text.is_empty() => {
                let lines = wrap(text, 13);
                let top = c + 5.0 - 8.5 * (lines.len() as f64 - 1.0);
                for (n, line) in lines.iter().enumerate() {
                    let _ = write!(
                        svg,
                        r#"<text x="{c}" y="{:.2}" font-size="14" fill-opacity="{opacity}">{}</text>"#,
                        top + 17.0 * n as f64,
                        escape(line)
                    );
                }
            }
            _ => {
                let _ = write!(
                    svg,
                    r##"<path d="M{0} {0}l12 12m0 -12l-12 12" stroke="#fcfcfc" stroke-opacity="0.55" stroke-width="2" stroke-linecap="round"/>"##,
                    c - 6.0
                );
            }
        }
        svg.push_str("</svg>");
        svg
    }

    /// Imagen (RGBA premultiplicado) del anillo a `scale120 / 120`.
    pub fn draw(&mut self, selected: Option<usize>, scale120: u32) -> Result<&Pixmap> {
        let key = (selected, scale120);
        if !self.cache.contains_key(&key) {
            let pixmap = self.paint(selected, scale120)?;
            self.cache.insert(key, pixmap);
        }
        Ok(&self.cache[&key])
    }

    fn paint(&self, selected: Option<usize>, scale120: u32) -> Result<Pixmap> {
        let side = (ring::SIZE as u32 * scale120).div_ceil(120);
        let scale = side as f32 / ring::SIZE as f32;
        let mut pixmap = Pixmap::new(side, side).context("tamaño de anillo inválido")?;
        let resolvers = Resolvers {
            font: &*FONTS,
            ..Resolvers::default()
        };
        let tree = Tree::from_str(&self.svg(selected), &Options::default(), &resolvers)?;
        resvg::render(
            &tree,
            Transform::from_scale(scale, scale),
            &mut pixmap.as_mut(),
        );

        for (i, icon) in self.icons.iter().enumerate() {
            let Some(icon) = icon else { continue };
            let (x, y) = ring::bubble(i, self.icons.len());
            let half = ring::SIZE as f32 / 2.0;
            let center = ((half + x as f32) * scale, (half + y as f32) * scale);
            icon.paint(&mut pixmap, center, ICON_SIZE * scale);
        }
        Ok(pixmap)
    }
}
