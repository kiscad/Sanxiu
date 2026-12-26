//! User fonts are sometimes absent from GPUI's system database. Discover names
//! through fontconfig, then load only files for the faces the user selected.
use gpui_kit::{App, AppContext, Global};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::LazyLock;
use sanxiu_ui::code_highlight::{
    installed_cjk_fonts, installed_code_fonts, installed_latin_fonts, resolve_code_font_family,
    resolve_installed_font_family,
};

#[derive(Default)]
struct Catalog {
    aliases: HashMap<String, String>,
    user_files: HashMap<String, HashSet<PathBuf>>,
}

impl Catalog {
    #[cfg(target_os = "macos")]
    fn scan() -> Self {
        // Core Text enumerates user and system fonts in writer-ui.
        Self::default()
    }

    #[cfg(not(target_os = "macos"))]
    fn scan() -> Self {
        let mut catalog = Self::default();
        let mut roots = Vec::new();
        if let Some(home) = std::env::var_os("HOME") {
            let home = PathBuf::from(home);
            roots.extend([home.join(".fonts"), home.join(".local/share/fonts")]);
        }
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|s| !s.is_empty()) {
            roots.push(PathBuf::from(xdg).join("fonts"));
        }
        if let Ok(output) = std::process::Command::new("fc-list")
            .args(["--format", "%{family}\t%{file}\n"])
            .output()
            && output.status.success()
        {
            for row in String::from_utf8_lossy(&output.stdout).lines() {
                let Some((aliases, file)) = row.split_once('\t') else {
                    continue;
                };
                let file = PathBuf::from(file);
                let user_font = roots.iter().any(|root| file.starts_with(root));
                let aliases = aliases.to_lowercase();
                for alias in aliases.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    catalog
                        .aliases
                        .entry(alias.to_string())
                        .or_default()
                        .push_str(&aliases);
                    if user_font {
                        catalog
                            .user_files
                            .entry(alias.to_string())
                            .or_default()
                            .insert(file.clone());
                    }
                }
            }
        }
        catalog
    }
}

static CATALOG: LazyLock<Catalog> = LazyLock::new(Catalog::scan);

#[derive(Default)]
struct Fonts {
    requested: HashSet<String>,
    registered: HashSet<PathBuf>,
}
impl Global for Fonts {}

pub(super) fn matches(family: &str, query: &str) -> bool {
    let name = family.to_lowercase();
    let query = query.to_lowercase();
    name.contains(&query)
        || CATALOG
            .aliases
            .get(&name)
            .is_some_and(|aliases| aliases.contains(&query))
}

/// GPUI maps .SystemUIFont to IBM Plex Sans on Linux. Use GPUI's own
/// catalog and the proportional families in its fallback order so the
/// first frame can request the intended weight from an installed face.
#[cfg(target_os = "linux")]
fn ui_family(available: &[String]) -> Option<&'static str> {
    [
        "IBM Plex Sans",
        "Helvetica",
        "Segoe UI",
        "Ubuntu",
        "Adwaita Sans",
        "Cantarell",
        "Noto Sans",
        "DejaVu Sans",
        "Arial",
        "Liberation Sans",
    ]
    .into_iter()
    .find(|name| available.iter().any(|family| family == name))
}

pub(super) fn init(cx: &mut App) {
    #[cfg(target_os = "linux")]
    {
        use gpui_kit::component::Theme;
        if Theme::global(cx).font_family == ".SystemUIFont"
            && let Some(family) = ui_family(&cx.text_system().all_font_names())
        {
            Theme::update(cx, |theme| theme.font_family = family.into());
        }
    }
    cx.set_global(Fonts::default());
    cx.background_spawn(async {
        LazyLock::force(&CATALOG);
        installed_cjk_fonts();
        installed_latin_fonts();
        installed_code_fonts();
    })
    .detach();
}

pub(super) fn load(cx: &mut App, names: [&str; 3]) {
    // Workspace tests and non-GUI tools need no user fonts.
    if cx.try_global::<Fonts>().is_none() {
        return;
    }
    let wanted: Vec<_> = names
        .into_iter()
        .filter(|name| !name.is_empty() && !name.eq_ignore_ascii_case("System Default"))
        .filter(|name| cx.global_mut::<Fonts>().requested.insert(name.to_string()))
        .map(str::to_string)
        .collect();
    if wanted.is_empty() {
        return;
    }

    let files = cx.background_spawn(async move {
        let mut paths = HashSet::new();
        for name in wanted {
            let family = resolve_installed_font_family(&name)
                .unwrap_or_else(|| resolve_code_font_family().to_owned());
            if let Some(files) = CATALOG.user_files.get(&family.to_lowercase()) {
                paths.extend(files.iter().cloned());
            }
        }
        paths
    });
    cx.spawn(async move |cx| {
        for file in files.await {
            if cx.update(|cx| cx.global::<Fonts>().registered.contains(&file)) {
                continue;
            }
            let (file, bytes) = cx
                .background_spawn(async move {
                    let bytes = std::fs::read(&file);
                    (file, bytes)
                })
                .await;
            let Ok(bytes) = bytes else { continue };
            cx.update(|cx| {
                if cx.global_mut::<Fonts>().registered.insert(file)
                    && let Err(error) = cx.text_system().add_fonts(vec![bytes.into()])
                {
                    tracing::warn!(%error, "could not register selected font");
                }
            });
        }
        cx.update(App::refresh_windows);
    })
    .detach();
}

/// Resolve the sample with the same fallback order as the editor. A fallback
/// chosen by the platform may have no public family name in the GPUI cache.
pub(super) fn sample(
    window: &gpui_kit::Window,
    p: &sanxiu_store::preferences::WriterPreferences,
    foreground: gpui_kit::Hsla,
) -> gpui_kit::Div {
    use gpui_kit::{div, prelude::*, px};
    let mut style = sanxiu_ui::code_highlight::body_text_style(
        window.text_style(),
        Some(&p.font_latin),
        Some(&p.font_cjk),
    );
    // GPUI records a public family name only for directly resolved faces.
    // Populate the reverse lookup for the chosen fallback as well. We still
    // report the actual shaped run below, never just the preference value.
    if let Some(family) = resolve_installed_font_family(&p.font_cjk) {
        let mut font = style.font();
        font.family = family.into();
        font.fallbacks = None;
        window.text_system().resolve_font(&font);
    }
    let mut preview = div()
        .font_family(style.font_family.clone())
        .text_color(foreground)
        .text_size(px(p.font_size_px))
        .child("字体与排版 · Designing Text 123");
    preview.style().text.font_fallbacks = style.font_fallbacks.clone();
    let zh = p.chinese.unwrap_or(false);
    let mut labels = Vec::new();
    for text in ["字", "A", "🙂", "=>"] {
        if text == "=>" {
            style.font_family = resolve_installed_font_family(&p.font_code)
                .unwrap_or_else(|| resolve_code_font_family().to_owned())
                .into();
            style.font_fallbacks = None;
            style.font_features = if p.code_ligatures {
                sanxiu_ui::code_highlight::code_ligature_features()
            } else {
                sanxiu_ui::code_highlight::code_no_ligature_features()
            };
        }
        let shaped = window.text_system().shape_line(
            text.into(),
            px(p.font_size_px),
            &[style.to_run(text.len())],
            None,
        );
        let family = match shaped.runs.first() {
            Some(run) if !run.glyphs.is_empty() && run.glyphs.iter().all(|g| g.id.0 != 0) => window
                .text_system()
                .get_font_for_id(run.font_id)
                .map(|f| f.family.to_string())
                .unwrap_or_else(|| {
                    if zh {
                        "平台回退".into()
                    } else {
                        "platform fallback".into()
                    }
                }),
            _ => {
                if zh {
                    "缺字".into()
                } else {
                    "missing glyph".into()
                }
            }
        };
        labels.push(format!("{text} · {family}"));
    }
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(preview)
        .child(labels.join("     "))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::ui_family;

    #[test]
    fn ui_font_uses_gpui_families_and_keeps_the_editor_choice_independent() {
        let mut available = vec!["LXGW WenKai".into(), "Lilex".into()];
        assert_eq!(ui_family(&available), None);
        available.extend(["Noto Sans".into(), "Ubuntu".into()]);
        assert_eq!(ui_family(&available), Some("Ubuntu"));
        available.push("IBM Plex Sans".into());
        assert_eq!(ui_family(&available), Some("IBM Plex Sans"));
    }
}
