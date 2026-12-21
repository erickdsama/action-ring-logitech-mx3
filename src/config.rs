use std::{fs, path::PathBuf, time::SystemTime};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::{
    focus::AppId,
    keys::{self, Chord},
};

pub const DEFAULT: &str = include_str!("../config.default.toml");
/// Para escritorios que no son KDE: sin acciones `kde`.
pub const GENERIC: &str = include_str!("../config.generic.toml");

/// Configuración de fábrica adecuada para el escritorio actual.
pub fn default_text() -> &'static str {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if desktop.split(':').any(|d| d.eq_ignore_ascii_case("KDE")) {
        DEFAULT
    } else {
        GENERIC
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "gesture_button")]
    pub button: u16,
    #[serde(rename = "action")]
    pub actions: Vec<Action>,
    #[serde(rename = "profile", default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<Profile>,
}

/// Anillo que reemplaza al general mientras cierta app está activa.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    pub apps: Vec<String>,
    #[serde(rename = "action")]
    pub actions: Vec<Action>,
}

impl Profile {
    fn matches(&self, app: &AppId) -> bool {
        let ids = [&app.class, &app.desktop].map(|id| id.to_lowercase());
        self.apps.iter().any(|pattern| {
            let pattern = pattern.to_lowercase();
            ids.iter()
                .filter(|id| !id.is_empty())
                .any(|id| match pattern.strip_suffix('*') {
                    Some(prefix) => id.starts_with(prefix),
                    None => *id == pattern,
                })
        })
    }
}

impl Config {
    /// Índice del primer perfil que corresponde a la app.
    pub fn profile_for(&self, app: &AppId) -> Option<usize> {
        self.profiles.iter().position(|p| p.matches(app))
    }

    /// Acciones del perfil, o las generales.
    pub fn actions_of(&self, profile: Option<usize>) -> &[Action] {
        profile.map_or(&self.actions, |i| &self.profiles[i].actions)
    }

    pub fn uses_keys(&self) -> bool {
        let profiles = self.profiles.iter().flat_map(|p| &p.actions);
        self.actions
            .iter()
            .chain(profiles)
            .any(|a| a.keys.is_some())
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub label: String,
    #[serde(default)]
    pub icon: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    kde: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    keys: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    media: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Kind<'a> {
    Command(&'a str),
    Url(&'a str),
    Kde {
        component: &'a str,
        shortcut: &'a str,
    },
    Keys(Vec<Chord>),
    Media(&'a str),
}

/// Órdenes multimedia que entiende cualquier reproductor (MPRIS).
pub const MEDIA: [&str; 4] = ["play-pause", "next", "previous", "stop"];

fn gesture_button() -> u16 {
    0x00C3
}

/// Qué hace una acción, para editarla.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Type {
    Keys,
    Media,
    Kde,
    Command,
    Url,
}

impl Action {
    pub fn new(label: &str, icon: &str, kind: Type, value: &str) -> Self {
        let mut action = Action {
            label: label.into(),
            icon: icon.into(),
            command: None,
            url: None,
            kde: None,
            keys: None,
            media: None,
        };
        action.set(kind, value.into());
        action
    }

    /// Tipo y valor tal como están escritos.
    pub fn get(&self) -> (Type, &str) {
        let fields = [
            (Type::Keys, &self.keys),
            (Type::Media, &self.media),
            (Type::Kde, &self.kde),
            (Type::Command, &self.command),
            (Type::Url, &self.url),
        ];
        fields
            .into_iter()
            .find_map(|(t, v)| Some((t, v.as_deref()?)))
            .unwrap_or((Type::Command, ""))
    }

    pub fn set(&mut self, kind: Type, value: String) {
        (self.keys, self.media, self.kde, self.command, self.url) = (None, None, None, None, None);
        *match kind {
            Type::Keys => &mut self.keys,
            Type::Media => &mut self.media,
            Type::Kde => &mut self.kde,
            Type::Command => &mut self.command,
            Type::Url => &mut self.url,
        } = Some(value);
    }

    pub fn kind(&self) -> Result<Kind<'_>> {
        if self.get().1.trim().is_empty() {
            bail!("a «{}» le falta qué ejecutar", self.label);
        }
        if let Some(media) = &self.media {
            let others = [&self.command, &self.url, &self.kde, &self.keys];
            if others.iter().any(|o| o.is_some()) {
                bail!(
                    "«{}» necesita exactamente uno de: command, url, kde, keys, media",
                    self.label
                );
            }
            if !MEDIA.contains(&media.as_str()) {
                bail!(
                    "«{}»: `media` debe ser uno de {}",
                    self.label,
                    MEDIA.join(", ")
                );
            }
            return Ok(Kind::Media(media));
        }
        match (&self.command, &self.url, &self.kde, &self.keys) {
            (Some(c), None, None, None) => Ok(Kind::Command(c)),
            (None, Some(u), None, None) => Ok(Kind::Url(u)),
            (None, None, None, Some(k)) => Ok(Kind::Keys(
                keys::parse(k).with_context(|| format!("«{}»", self.label))?,
            )),
            (None, None, Some(k), None) => match k.split_once('/') {
                Some((component, shortcut)) => Ok(Kind::Kde {
                    component,
                    shortcut,
                }),
                None => bail!("«{}»: `kde` debe ser \"componente/atajo\"", self.label),
            },
            _ => bail!(
                "«{}» necesita exactamente uno de: command, url, kde, keys, media",
                self.label
            ),
        }
    }
}

fn check(actions: &[Action]) -> Result<()> {
    if !(2..=12).contains(&actions.len()) {
        bail!("se necesitan de 2 a 12 acciones (hay {})", actions.len());
    }
    actions.iter().try_for_each(|a| a.kind().map(drop))
}

pub fn parse(text: &str) -> Result<Config> {
    let config: Config = toml::from_str(text)?;
    check(&config.actions).context("anillo general")?;
    for profile in &config.profiles {
        check(&profile.actions).with_context(|| format!("perfil «{}»", profile.name))?;
    }
    Ok(config)
}

pub fn path() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME no está definido")?)
            .join(".config"),
    };
    Ok(base.join("actions-ring/config.toml"))
}

/// Fecha del archivo, para notar cambios.
pub fn modified() -> Option<SystemTime> {
    fs::metadata(path().ok()?).ok()?.modified().ok()
}

const SAVED_HEADER: &str = "\
# Guardado por actions-ring. Puedes editarlo a mano, pero la ventana de
# configuración no conserva los comentarios que agregues.
# Referencia de opciones: config.default.toml en el proyecto.

";

/// Valida y guarda. El archivo se reemplaza de una vez, nunca queda a medias.
pub fn save(config: &Config) -> Result<()> {
    save_to(path()?, config)
}

fn save_to(path: PathBuf, config: &Config) -> Result<()> {
    let text = format!("{SAVED_HEADER}{}", toml::to_string(config)?);
    parse(&text)?;
    fs::create_dir_all(path.parent().expect("la ruta tiene carpeta"))?;
    // Antes de reescribir un archivo hecho a mano, guarda una copia.
    let manual = path.with_extension("toml.manual");
    if fs::read_to_string(&path).is_ok_and(|old| !old.starts_with(SAVED_HEADER)) {
        fs::copy(&path, manual)?;
    }
    let temporary = path.with_extension("toml.nuevo");
    fs::write(&temporary, text)?;
    Ok(fs::rename(temporary, path)?)
}

/// Lee la configuración; la primera vez crea el archivo con los valores de fábrica.
pub fn load() -> Result<Config> {
    let path = path()?;
    if !path.exists() {
        fs::create_dir_all(path.parent().expect("la ruta tiene carpeta"))?;
        fs::write(&path, default_text())?;
        eprintln!("Configuración creada en {}", path.display());
    }
    let text = fs::read_to_string(&path)?;
    parse(&text).with_context(|| format!("error en {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid() {
        let config = parse(DEFAULT).unwrap();
        assert_eq!(config.button, 0x00C3);
        assert_eq!(config.actions.len(), 8);
        assert_eq!(
            config.actions[2].kind().unwrap(),
            Kind::Kde {
                component: "kmix",
                shortcut: "increase_volume"
            }
        );
    }

    #[test]
    fn picks_profile_by_app() {
        let config = parse(DEFAULT).unwrap();
        let name = |class: &str, desktop: &str| {
            let app = AppId {
                class: class.into(),
                desktop: desktop.into(),
            };
            config
                .profile_for(&app)
                .map(|i| config.profiles[i].name.as_str())
        };
        assert_eq!(name("google-chrome", "google-chrome"), Some("Navegador"));
        assert_eq!(name("Firefox-esr", ""), Some("Navegador"));
        assert_eq!(name("kitty", "kitty"), Some("Kitty"));
        assert_eq!(name("", "org.kde.dolphin"), Some("Archivos"));
        assert_eq!(name("libreoffice-calc", ""), Some("LibreOffice"));
        assert_eq!(name("plasmashell", "org.kde.plasmashell"), None);
        assert_eq!(name("", ""), None);
    }

    #[test]
    fn generic_config_is_valid_and_has_no_kde_actions() {
        let config = parse(GENERIC).unwrap();
        let all = config
            .actions
            .iter()
            .chain(config.profiles.iter().flat_map(|p| &p.actions));
        for action in all {
            assert!(
                !matches!(action.kind().unwrap(), Kind::Kde { .. }),
                "{}",
                action.label
            );
        }
        assert_eq!(
            config.profiles.len(),
            parse(DEFAULT).unwrap().profiles.len()
        );
    }

    #[test]
    fn media_actions_are_checked() {
        let base = "[[action]]\nlabel='a'\ncommand='x'\n[[action]]\nlabel='b'\n";
        assert!(parse(&format!("{base}media='next'\n")).is_ok());
        assert!(parse(&format!("{base}media='volar'\n")).is_err());
        assert!(parse(&format!("{base}media='next'\nurl='y'\n")).is_err());
    }

    #[test]
    fn survives_saving() {
        let config = parse(DEFAULT).unwrap();
        assert_eq!(parse(&toml::to_string(&config).unwrap()).unwrap(), config);
    }

    #[test]
    fn saving_keeps_a_copy_of_a_handwritten_file() {
        let dir = std::env::temp_dir().join(format!("actions-ring-test-{}", std::process::id()));
        let path = dir.join("config.toml");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, DEFAULT).unwrap();
        let mut config = parse(DEFAULT).unwrap();
        for label in ["Uno", "Dos"] {
            config.actions[0].label = label.into();
            save_to(path.clone(), &config).unwrap();
            assert_eq!(parse(&fs::read_to_string(&path).unwrap()).unwrap(), config);
        }
        assert_eq!(
            fs::read_to_string(dir.join("config.toml.manual")).unwrap(),
            DEFAULT
        );

        config.actions.truncate(1);
        assert!(save_to(path.clone(), &config).is_err());
        assert_eq!(
            parse(&fs::read_to_string(&path).unwrap())
                .unwrap()
                .actions
                .len(),
            8
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn changing_type_replaces_the_value() {
        let mut action = Action::new("a", "", Type::Keys, "ctrl+c");
        action.set(Type::Url, "https://example.com".into());
        assert_eq!(action.kind().unwrap(), Kind::Url("https://example.com"));
        action.set(Type::Url, " ".into());
        assert!(action.kind().is_err());
    }

    #[test]
    fn rejects_ambiguous_or_empty_actions() {
        let ok = "[[action]]\nlabel='a'\ncommand='x'\n";
        assert!(parse(&ok.repeat(2)).is_ok());
        assert!(parse(ok).is_err());
        assert!(parse(&ok.repeat(13)).is_err());
        assert!(parse(&format!("{ok}[[action]]\nlabel='b'\n")).is_err());
        assert!(
            parse(&format!(
                "{ok}[[action]]\nlabel='b'\ncommand='x'\nurl='y'\n"
            ))
            .is_err()
        );
        assert!(parse(&format!("{ok}[[action]]\nlabel='b'\nkde='sin-barra'\n")).is_err());
    }
}
