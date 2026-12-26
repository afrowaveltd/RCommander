//! Colours, spacing and fonts.
//!
//! The palette mirrors the classic commander look: white lists with a dark blue
//! cursor bar, blue directories, grey hidden entries and red marks.

use egui::{Color32, TextStyle};

/// A resolved palette for one theme.
#[derive(Clone, Debug, PartialEq)]
pub struct Palette {
    pub background: Color32,
    pub foreground: Color32,
    pub cursor_background: Color32,
    pub cursor_foreground: Color32,
    pub selected_background: Color32,
    pub selected_foreground: Color32,
    pub directory: Color32,
    pub hidden: Color32,
    pub readonly: Color32,
    pub archive: Color32,
    pub symlink: Color32,
    pub header_background: Color32,
    pub panel_border: Color32,
    pub status_background: Color32,
    pub accent: Color32,
    /// Background of every second row, so a long list stays readable.
    pub row_alternate: Color32,
    /// Destructive warnings: factory resets, overwrite prompts, failed checks.
    pub warning: Color32,
    /// Syntax highlighting: keywords, strings, comments, numbers, types and calls.
    pub code_keyword: Color32,
    pub code_string: Color32,
    pub code_comment: Color32,
    pub code_number: Color32,
    pub code_type: Color32,
    pub code_function: Color32,
}

fn colour(rgb: rc_core::theme::Rgb) -> Color32 {
    Color32::from_rgb(rgb.r, rgb.g, rgb.b)
}

impl Palette {
    /// Build the palette from a resolved theme file.
    ///
    /// This is the single place where theme data becomes egui colours, so a role
    /// added to `rc_core::theme` only has to be mapped once.
    pub fn from_resolved(resolved: &rc_core::theme::Resolved) -> Palette {
        use rc_core::theme::Role;
        Palette {
            background: colour(resolved.get(Role::Background)),
            foreground: colour(resolved.get(Role::Foreground)),
            cursor_background: colour(resolved.get(Role::CursorBackground)),
            cursor_foreground: colour(resolved.get(Role::CursorForeground)),
            selected_background: colour(resolved.get(Role::SelectedBackground)),
            selected_foreground: colour(resolved.get(Role::SelectedForeground)),
            directory: colour(resolved.get(Role::Directory)),
            hidden: colour(resolved.get(Role::Hidden)),
            readonly: colour(resolved.get(Role::Readonly)),
            archive: colour(resolved.get(Role::Archive)),
            symlink: colour(resolved.get(Role::Symlink)),
            header_background: colour(resolved.get(Role::HeaderBackground)),
            panel_border: colour(resolved.get(Role::PanelBorder)),
            status_background: colour(resolved.get(Role::StatusBackground)),
            accent: colour(resolved.get(Role::Accent)),
            row_alternate: colour(resolved.get(Role::RowAlternate)),
            warning: colour(resolved.get(Role::Warning)),
            code_keyword: colour(resolved.get(Role::CodeKeyword)),
            code_string: colour(resolved.get(Role::CodeString)),
            code_comment: colour(resolved.get(Role::CodeComment)),
            code_number: colour(resolved.get(Role::CodeNumber)),
            code_type: colour(resolved.get(Role::CodeType)),
            code_function: colour(resolved.get(Role::CodeFunction)),
        }
    }

    /// The colour of a semantic role by name.
    ///
    /// Used where the caller only knows the role (the tool-bar icons), so the
    /// palette and the role table cannot drift apart.
    pub fn role(&self, role: rc_core::theme::Role) -> Color32 {
        use rc_core::theme::Role;
        match role {
            Role::Background => self.background,
            Role::Foreground => self.foreground,
            Role::CursorBackground => self.cursor_background,
            Role::CursorForeground => self.cursor_foreground,
            Role::SelectedBackground => self.selected_background,
            Role::SelectedForeground => self.selected_foreground,
            Role::Directory => self.directory,
            Role::Hidden => self.hidden,
            Role::Readonly => self.readonly,
            Role::Archive => self.archive,
            Role::Symlink => self.symlink,
            Role::HeaderBackground => self.header_background,
            Role::PanelBorder => self.panel_border,
            Role::StatusBackground => self.status_background,
            Role::Accent => self.accent,
            Role::RowAlternate => self.row_alternate,
            Role::Warning => self.warning,
            Role::CodeKeyword => self.code_keyword,
            Role::CodeString => self.code_string,
            Role::CodeComment => self.code_comment,
            Role::CodeNumber => self.code_number,
            Role::CodeType => self.code_type,
            Role::CodeFunction => self.code_function,
        }
    }

    /// The palette of the theme the model has active, including custom files.
    pub fn for_model(model: &crate::model::Model) -> Palette {
        Palette::from_resolved(&model.resolved_theme())
    }

    /// Classic light theme.
    pub fn light() -> Self {
        Palette {
            background: Color32::from_rgb(0xff, 0xff, 0xff),
            foreground: Color32::from_rgb(0x00, 0x00, 0x00),
            cursor_background: Color32::from_rgb(0x00, 0x00, 0x80),
            cursor_foreground: Color32::from_rgb(0xff, 0xff, 0xff),
            selected_background: Color32::from_rgb(0xc8, 0x10, 0x10),
            selected_foreground: Color32::from_rgb(0xff, 0xff, 0xff),
            directory: Color32::from_rgb(0x00, 0x00, 0x80),
            hidden: Color32::from_rgb(0x80, 0x80, 0x80),
            readonly: Color32::from_rgb(0xa0, 0x00, 0x00),
            archive: Color32::from_rgb(0x00, 0x70, 0x00),
            symlink: Color32::from_rgb(0x00, 0x80, 0x80),
            header_background: Color32::from_rgb(0xd4, 0xd0, 0xc8),
            panel_border: Color32::from_rgb(0x80, 0x80, 0x80),
            status_background: Color32::from_rgb(0xd4, 0xd0, 0xc8),
            accent: Color32::from_rgb(0x00, 0x00, 0x80),
            row_alternate: Color32::from_rgb(0xf0, 0xf2, 0xf8),
            warning: Color32::from_rgb(0xb0, 0x20, 0x20),
            code_keyword: Color32::from_rgb(0x00, 0x00, 0xa0),
            code_string: Color32::from_rgb(0x00, 0x70, 0x30),
            code_comment: Color32::from_rgb(0x70, 0x70, 0x70),
            code_number: Color32::from_rgb(0xa0, 0x40, 0x00),
            code_type: Color32::from_rgb(0x60, 0x20, 0x90),
            code_function: Color32::from_rgb(0x00, 0x50, 0x80),
        }
    }

    /// Dark theme, used by the "Dark <-> Normal" command.
    pub fn dark() -> Self {
        Palette {
            background: Color32::from_rgb(0x1e, 0x1e, 0x1e),
            foreground: Color32::from_rgb(0xd8, 0xd8, 0xd8),
            cursor_background: Color32::from_rgb(0x26, 0x4f, 0x78),
            cursor_foreground: Color32::from_rgb(0xff, 0xff, 0xff),
            selected_background: Color32::from_rgb(0x8b, 0x1a, 0x1a),
            selected_foreground: Color32::from_rgb(0xff, 0xff, 0xff),
            directory: Color32::from_rgb(0x9c, 0xd0, 0xff),
            hidden: Color32::from_rgb(0x88, 0x88, 0x78),
            readonly: Color32::from_rgb(0xff, 0x8a, 0x80),
            archive: Color32::from_rgb(0x77, 0xdd, 0x77),
            symlink: Color32::from_rgb(0x66, 0xd9, 0xd9),
            header_background: Color32::from_rgb(0x2d, 0x2d, 0x2d),
            panel_border: Color32::from_rgb(0x55, 0x55, 0x55),
            status_background: Color32::from_rgb(0x2d, 0x2d, 0x2d),
            accent: Color32::from_rgb(0x9c, 0xd0, 0xff),
            row_alternate: Color32::from_rgb(0x27, 0x27, 0x2b),
            warning: Color32::from_rgb(0xff, 0x9a, 0x8a),
            code_keyword: Color32::from_rgb(0x8a, 0xb4, 0xff),
            code_string: Color32::from_rgb(0x9c, 0xd0, 0x90),
            code_comment: Color32::from_rgb(0x8a, 0x8a, 0x8a),
            code_number: Color32::from_rgb(0xff, 0xb0, 0x70),
            code_type: Color32::from_rgb(0xd0, 0xa0, 0xff),
            code_function: Color32::from_rgb(0x80, 0xc8, 0xe0),
        }
    }

    /// Choose a palette by name (`light`, `dark`, anything else → light).
    pub fn by_name(name: &str) -> Self {
        // Built-in names only: a custom theme needs the loaded theme set, which
        // `Palette::for_model` has. `light()`/`dark()` stay as the canonical
        // values the engine's built-ins are compared against.
        match name.trim().to_ascii_lowercase().as_str() {
            "dark" => Self::dark(),
            _ => Self::light(),
        }
    }

    /// True when the palette reads better on a dark background.
    pub fn is_dark(&self) -> bool {
        (0.299 * self.background.r() as f32
            + 0.587 * self.background.g() as f32
            + 0.114 * self.background.b() as f32)
            < 128.0
    }
}

/// Text roles used by the file list renderer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowStyle {
    Normal,
    Directory,
    Hidden,
    Readonly,
    Archive,
    Symlink,
}

impl RowStyle {
    /// Decide the style for an entry, honouring the precedence used by the
    /// classic interface: directories and links first, then attributes.
    pub fn for_entry(entry: &rc_core::entry::Entry) -> Self {
        if entry.kind.is_link() {
            return RowStyle::Symlink;
        }
        if entry.is_dir() {
            return RowStyle::Directory;
        }
        if entry.attrs.readonly {
            return RowStyle::Readonly;
        }
        if entry.is_hidden() {
            return RowStyle::Hidden;
        }
        if entry.extension() == "zip" || entry.extension() == "7z" || entry.extension() == "gz" {
            return RowStyle::Archive;
        }
        RowStyle::Normal
    }

    /// Foreground colour of the style.
    pub fn color(self, palette: &Palette) -> Color32 {
        match self {
            RowStyle::Normal => palette.foreground,
            RowStyle::Directory => palette.directory,
            RowStyle::Hidden => palette.hidden,
            RowStyle::Readonly => palette.readonly,
            RowStyle::Archive => palette.archive,
            RowStyle::Symlink => palette.symlink,
        }
    }
}

/// Build an egui [`egui::Visuals`] for the palette and font size.
pub fn visuals(palette: &Palette, dark: bool) -> egui::Visuals {
    let mut v = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    v.panel_fill = palette.background;
    v.window_fill = palette.background;
    v.extreme_bg_color = palette.background;
    v.faint_bg_color = palette.header_background;
    v.code_bg_color = palette.row_alternate;
    v.override_text_color = Some(palette.foreground);
    v.selection.bg_fill = palette.cursor_background;
    v.selection.stroke = egui::Stroke::new(1.0, palette.cursor_foreground);
    v.window_stroke = egui::Stroke::new(1.0, palette.panel_border);
    v.window_corner_radius = egui::CornerRadius::same(2);
    v.menu_corner_radius = egui::CornerRadius::same(2);

    // The widget styles decide what a *button* and a window title bar look like. They
    // used to be left at egui's defaults, so every theme with a dark palette kept white
    // buttons and a white title row — unreadable in half the combinations.
    let chrome = palette.header_background;
    let hover = mix(chrome, palette.accent, 0.35);
    let pressed = mix(chrome, palette.accent, 0.6);
    let button_stroke = egui::Stroke::new(1.0, palette.panel_border);
    let text = egui::Stroke::new(1.0, palette.foreground);

    v.widgets.noninteractive.bg_fill = chrome;
    v.widgets.noninteractive.weak_bg_fill = chrome;
    v.widgets.noninteractive.bg_stroke = button_stroke;
    v.widgets.noninteractive.fg_stroke = text;

    v.widgets.inactive.bg_fill = chrome;
    v.widgets.inactive.weak_bg_fill = chrome;
    v.widgets.inactive.bg_stroke = button_stroke;
    v.widgets.inactive.fg_stroke = text;

    v.widgets.hovered.bg_fill = hover;
    v.widgets.hovered.weak_bg_fill = hover;
    v.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, palette.accent);
    v.widgets.hovered.fg_stroke = text;

    v.widgets.active.bg_fill = pressed;
    v.widgets.active.weak_bg_fill = pressed;
    v.widgets.active.bg_stroke = egui::Stroke::new(1.0, palette.accent);
    v.widgets.active.fg_stroke = text;

    // Window and menu title bars use the `open` state.
    v.widgets.open.bg_fill = chrome;
    v.widgets.open.weak_bg_fill = chrome;
    v.widgets.open.bg_stroke = button_stroke;
    v.widgets.open.fg_stroke = text;

    v
}

/// Roomier menus: padding, spacing and corner radius for every popup and dialog.
///
/// egui's defaults are tight (menus touch their frame and need scrolling sooner than
/// they have to), and a commander user opens menus all day. The values here follow the
/// look of modern IDEs: a comfortable margin inside the frame, a little air between the
/// entries, and a soft corner.
pub fn menu_style() -> impl Fn(&mut egui::Style) {
    |style: &mut egui::Style| {
        style.spacing.menu_margin = egui::Margin::symmetric(10, 8);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.interact_size.y = style.spacing.interact_size.y.max(18.0);
        style.visuals.menu_corner_radius = egui::CornerRadius::same(6);
        style.visuals.window_corner_radius = egui::CornerRadius::same(6);
        style.visuals.popup_shadow = egui::epaint::Shadow {
            offset: [0, 4],
            blur: 12,
            spread: 0,
            color: egui::Color32::from_black_alpha(60),
        };
    }
}

/// Apply the menu spacing after the visuals were installed.
pub fn install_menu_style(ctx: &egui::Context) {
    let menu = std::sync::Arc::new(menu_style());
    ctx.all_styles_mut(|style| menu(style));
}

/// Blend two colours: `t == 0` is `a`, `t == 1` is `b`.
fn mix(a: egui::Color32, b: egui::Color32, t: f32) -> egui::Color32 {
    let t = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| (x as f32 * (1.0 - t) + y as f32 * t).round() as u8;
    egui::Color32::from_rgb(lerp(a.r(), b.r()), lerp(a.g(), b.g()), lerp(a.b(), b.b()))
}

/// Register the bundled icon font as the lowest fallback of both families.
///
/// Text keeps the normal proportional font; only the private-use code points of
/// [`crate::icons`] come from the bundled font. Without this, egui refuses to
/// render a character it cannot find (it panics with "No glyph for …"), so the
/// icons are also a correctness fix.
pub fn install_icon_font(ctx: &egui::Context) {
    use egui::{FontData, FontFamily, FontPriority};
    ctx.add_font(egui::epaint::text::FontInsert::new(
        crate::icons::FONT_NAME,
        FontData::from_static(crate::icons::FONT_BYTES),
        vec![
            egui::epaint::text::InsertFontFamily {
                family: FontFamily::Proportional,
                priority: FontPriority::Lowest,
            },
            egui::epaint::text::InsertFontFamily {
                family: FontFamily::Monospace,
                priority: FontPriority::Lowest,
            },
        ],
    ));
}

/// Format an icon for use in a label.
pub fn icon_text(icon: crate::icons::Icon) -> String {
    icon.glyph().to_string()
}

/// Family names registered from the user's own font files.
pub const FAMILY_BODY: &str = "rc-body";
pub const FAMILY_HEADING: &str = "rc-heading";
pub const FAMILY_MONO: &str = "rc-mono";
pub const FAMILY_AI_TEXT: &str = "rc-ai-text";
pub const FAMILY_AI_CODE: &str = "rc-ai-code";
pub const FAMILY_AI_ACTIVITY: &str = "rc-ai-activity";

/// Load the user's chosen font files and register them as families.
///
/// Returns the families that were actually installed. A file that cannot be read, or that does not
/// start like a font, is skipped and named in the error list, so the options dialog can say which
/// choice did not take effect instead of pretending it did.
pub fn install_user_fonts(
    ctx: &egui::Context,
    fonts: &rc_core::config::Fonts,
    discovered: &[rc_core::font::FontFile],
) -> (Vec<&'static str>, Vec<String>) {
    use egui::{FontData, FontFamily, FontPriority};
    let mut installed: Vec<&'static str> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    for (family_name, role, chosen) in [
        (FAMILY_BODY, "body", fonts.body_family.as_str()),
        (FAMILY_HEADING, "heading", fonts.heading_family.as_str()),
        (FAMILY_MONO, "mono", fonts.mono_family.as_str()),
        (FAMILY_AI_TEXT, "ai-text", fonts.ai.text_family.as_str()),
        (FAMILY_AI_CODE, "ai-code", fonts.ai.code_family.as_str()),
        (
            FAMILY_AI_ACTIVITY,
            "ai-activity",
            fonts.ai.activity_family.as_str(),
        ),
    ] {
        if chosen.trim().is_empty() {
            continue;
        }
        let Some(file) = rc_core::font::find(discovered, chosen) else {
            failures.push(format!("{role}: “{chosen}” was not found"));
            continue;
        };
        // eguis font parser is lazy, so a broken file would panic on the first frame that draws a
        // glyph; checking the header here turns that into a message instead.
        if !rc_core::font::looks_like_font(&file.path) {
            failures.push(format!(
                "{role}: {} is not a font file",
                file.path.display()
            ));
            continue;
        }
        let Ok(bytes) = std::fs::read(&file.path) else {
            failures.push(format!("{role}: {} cannot be read", file.path.display()));
            continue;
        };
        ctx.add_font(egui::epaint::text::FontInsert::new(
            // One registration per role, so changing the family replaces only that role.
            &format!("user-{role}-{}", file.family),
            FontData::from_owned(bytes),
            vec![egui::epaint::text::InsertFontFamily {
                family: FontFamily::Name(family_name.into()),
                priority: FontPriority::Highest,
            }],
        ));
        // The icon font has to stay a fallback of the custom family too, or every icon in the tool
        // bar becomes a glyph the font cannot draw — and egui turns a missing glyph into a panic.
        // The name has to be unique per family: `add_font` ignores an insert whose name already
        // exists, so reusing [`crate::icons::FONT_NAME`] here would silently do nothing.
        ctx.add_font(egui::epaint::text::FontInsert::new(
            &format!("{}-{role}", crate::icons::FONT_NAME),
            FontData::from_static(crate::icons::FONT_BYTES),
            vec![egui::epaint::text::InsertFontFamily {
                family: FontFamily::Name(family_name.into()),
                priority: FontPriority::Lowest,
            }],
        ));
        installed.push(role);
    }
    (installed, failures)
}

/// How many installed faces the Arabic search may open before it gives up.
///
/// Each check reads one character map from disk, so an unbounded scan of a large font directory would
/// cost real time at start-up. The candidates and the name hints below keep the list short in practice;
/// this is the ceiling that keeps a pathological installation bounded.
const ARABIC_FALLBACK_SCAN_LIMIT: usize = 24;

/// Pick an installed face that can actually draw the Arabic interface.
///
/// Family names are a hint about where to look, never evidence: the previous version chose a face
/// because its name was on a list, and a machine whose only "Arabic-looking" family did not cover the
/// script drew boxes. Every candidate is now asked for its own character map
/// ([`rc_core::font::covers_arabic`]), so a face is installed only when it can draw the letters, marks,
/// digits and punctuation this application's Arabic packs use.
fn arabic_fallback(discovered: &[rc_core::font::FontFile]) -> Option<&rc_core::font::FontFile> {
    /// Dedicated Arabic families, tried first so the best-looking face wins when several would do.
    const DEDICATED: [&str; 8] = [
        "notosansarabic",
        "notonaskharabic",
        "notosansarabicui",
        "notokufiarabic",
        "amiri",
        "scheherazade",
        "kacstofont",
        "arabictypesetting",
    ];
    let normalized = |family: &str| -> String {
        family
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .map(|ch| ch.to_ascii_lowercase())
            .collect()
    };
    let verified =
        |font: &&rc_core::font::FontFile| -> bool { rc_core::font::covers_arabic(&font.path) };
    // 1. The conventional faces, in order of preference, each *proven* to cover the script.
    for dedicated in DEDICATED {
        if let Some(font) = discovered
            .iter()
            .filter(|font| font.regular && normalized(&font.family) == dedicated)
            .find(verified)
        {
            return Some(font);
        }
    }
    // 2. Any regular face whose family name suggests Arabic — a name comes from somewhere, so it is a
    //    reasonable place to look, but coverage still decides.
    let mut examined = 0;
    for font in discovered.iter().filter(|font| font.regular) {
        let name = normalized(&font.family);
        if !name.contains("arab") && !name.contains("kufi") && !name.contains("naskh") {
            continue;
        }
        if examined >= ARABIC_FALLBACK_SCAN_LIMIT {
            break;
        }
        examined += 1;
        if verified(&font) {
            return Some(font);
        }
    }
    // 3. Anything else installed that covers the script, still bounded: a machine may name its Arabic
    //    face something this list has never heard of, and the character map is the only thing that knows.
    discovered
        .iter()
        .filter(|font| font.regular)
        .take(ARABIC_FALLBACK_SCAN_LIMIT)
        .find(verified)
}

/// True when this build found no installed face able to draw the Arabic interface.
///
/// The caller reports it rather than drawing boxes in silence: a user whose system has no Arabic-capable
/// font cannot read the Arabic interface, and telling them so is the difference between a limitation and
/// a mystery.
pub fn arabic_fallback_missing() -> &'static str {
    "no installed font covers Arabic and the bundled face could not be used"
}

/// The Arabic face compiled into the binary, so the interface never depends on what a machine happens to
/// have installed.
///
/// **Noto Sans Arabic**, redistributed under the SIL Open Font License 1.1 by the Noto Project Authors
/// (<https://github.com/notofonts/arabic>); the licence text ships beside it in
/// `assets/fonts/LICENSE-NotoSansArabic-OFL.txt`, exactly as the bundled icon font's licence does. The OFL
/// permits redistribution inside a binary provided the licence and attribution travel with it, which this
/// module's documentation and the licence file do.
///
/// It is the *last* fallback: an installed face that covers the script is preferred, because the owner's
/// system may render their language more agreeably than a bundled font.
const ARABIC_FALLBACK_BYTES: &[u8] = include_bytes!("../assets/fonts/NotoSansArabic-Regular.ttf");

/// Where the bundled Arabic face came from, for the About text and the docs.
pub const ARABIC_FALLBACK_ATTRIBUTION: &str =
    "Noto Sans Arabic (SIL Open Font License 1.1, The Noto Project Authors)";

/// True when the bundled Arabic face really covers the Arabic sample.
///
/// A test asserts this against the compiled-in bytes, so a future replacement font that does not cover the
/// script fails the suite instead of shipping boxes to an Arabic reader.
pub fn bundled_arabic_covers_sample() -> bool {
    rc_core::font::parse_char_ranges(ARABIC_FALLBACK_BYTES).is_some_and(|ranges| {
        rc_core::font::ARABIC_SAMPLE.chars().all(|character| {
            ranges
                .iter()
                .any(|(start, end)| (*start..=*end).contains(&(character as u32)))
        })
    })
}

/// Add an installed Arabic face as fallback without replacing the chosen UI
/// font. No font is downloaded or bundled by this function.
pub fn install_arabic_fallback(
    ctx: &egui::Context,
    discovered: &[rc_core::font::FontFile],
    installed: &[&'static str],
) -> bool {
    // A face the owner's system can offer comes first: their machine may draw their language better than a
    // bundled font does, and the coverage check has already proven it can draw the interface.
    if let Some(file) = arabic_fallback(discovered)
        && install_face(ctx, &file.path, &file.family, installed)
    {
        return true;
    }
    // Nothing installed covers the script, so the bundled face does — which is what makes the Arabic
    // interface readable on a machine with no Arabic font at all, without the owner configuring anything.
    if bundled_arabic_covers_sample() {
        return install_bytes(ctx, ARABIC_FALLBACK_BYTES, "Noto Sans Arabic", installed);
    }
    false
}

/// Register one font file as the lowest-priority fallback for every family in use.
fn install_face(
    ctx: &egui::Context,
    path: &std::path::Path,
    family_name: &str,
    installed: &[&'static str],
) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    if !rc_core::font::looks_like_font(path) {
        return false;
    }
    install_bytes(ctx, &bytes, family_name, installed)
}

/// The registration itself, shared by an installed face and the bundled one.
fn install_bytes(
    ctx: &egui::Context,
    bytes: &[u8],
    family_name: &str,
    installed: &[&'static str],
) -> bool {
    use egui::{FontData, FontFamily, FontPriority};
    let mut families = vec![FontFamily::Proportional, FontFamily::Monospace];
    families.extend(installed.iter().map(|role| family(role)));
    for (index, family) in families.into_iter().enumerate() {
        ctx.add_font(egui::epaint::text::FontInsert::new(
            &format!("rc-arabic-fallback-{index}-{family:?}-{family_name}"),
            FontData::from_owned(bytes.to_vec()),
            vec![egui::epaint::text::InsertFontFamily {
                family,
                priority: FontPriority::Lowest,
            }],
        ));
    }
    true
}
/// The egui family of a text role, falling back to the built-in face.
pub fn family(role: &str) -> egui::FontFamily {
    match role {
        "body" | "heading" | "mono" | "ai-text" | "ai-code" | "ai-activity" => {
            egui::FontFamily::Name(role_family(role).into())
        }
        _ => egui::FontFamily::Proportional,
    }
}

fn role_family(role: &str) -> &'static str {
    match role {
        "heading" => FAMILY_HEADING,
        "mono" => FAMILY_MONO,
        "ai-text" => FAMILY_AI_TEXT,
        "ai-code" => FAMILY_AI_CODE,
        "ai-activity" => FAMILY_AI_ACTIVITY,
        _ => FAMILY_BODY,
    }
}

/// The effective font for one AI workspace role, falling back to the inherited general face
/// and finally the built-in face. A missing custom file never breaks the saved preference: the
/// app simply renders this frame with the next readable fallback.
pub fn ai_font_id(
    fonts: &rc_core::config::Fonts,
    display_size: f32,
    role: &str,
    installed: &[String],
) -> egui::FontId {
    let has = |role: &str| installed.iter().any(|entry| entry == role);
    let name = |role: &str| egui::FontFamily::Name(role_family(role).into());
    match role {
        "text" => {
            let size = fonts.ai.effective_text_size(display_size);
            if !fonts.ai.text_family.trim().is_empty() && has("ai-text") {
                egui::FontId::new(size, name("ai-text"))
            } else if !fonts.body_family.trim().is_empty() && has("body") {
                egui::FontId::new(size, name("body"))
            } else {
                egui::FontId::proportional(size)
            }
        }
        "activity" => {
            let size = fonts.ai.effective_activity_size(fonts.mono_size);
            if !fonts.ai.activity_family.trim().is_empty() && has("ai-activity") {
                egui::FontId::new(size, name("ai-activity"))
            } else if !fonts.ai.code_family.trim().is_empty() && has("ai-code") {
                egui::FontId::new(size, name("ai-code"))
            } else if !fonts.mono_family.trim().is_empty() && has("mono") {
                egui::FontId::new(size, name("mono"))
            } else {
                egui::FontId::monospace(size)
            }
        }
        _ => {
            let size = fonts.ai.effective_code_size(fonts.mono_size);
            if !fonts.ai.code_family.trim().is_empty() && has("ai-code") {
                egui::FontId::new(size, name("ai-code"))
            } else if !fonts.mono_family.trim().is_empty() && has("mono") {
                egui::FontId::new(size, name("mono"))
            } else {
                egui::FontId::monospace(size)
            }
        }
    }
}

/// Register the text styles for the three roles.
///
/// `body_size` is the list font size from the display settings; headings and monospaced text have
/// their own sizes. A role without a custom file keeps egui's built-in face.
pub fn install_text_styles(
    ctx: &egui::Context,
    fonts: &rc_core::config::Fonts,
    body_size: f32,
    installed: &[&'static str],
) {
    let heading = pick(
        installed,
        "heading",
        egui::FontId::proportional(fonts.heading_size.max(body_size + 2.0)),
        fonts.heading_size,
    );
    let body = pick(
        installed,
        "body",
        egui::FontId::proportional(body_size),
        body_size,
    );
    let mono = pick(
        installed,
        "mono",
        egui::FontId::monospace(fonts.mono_size),
        fonts.mono_size,
    );
    let small_size = (body_size - 2.0).max(8.0);
    let small = if installed.contains(&"body") {
        egui::FontId::new(small_size, family("body"))
    } else {
        egui::FontId::proportional(small_size)
    };
    let styles = [
        (TextStyle::Heading, heading),
        (TextStyle::Body, body.clone()),
        (TextStyle::Button, body),
        (TextStyle::Small, small),
        (TextStyle::Monospace, mono),
    ];
    ctx.all_styles_mut(|style| {
        style.text_styles = styles.iter().cloned().collect();
    });
}

/// The font for one role: the user's family when it was installed, otherwise `fallback`.
fn pick(installed: &[&'static str], role: &str, fallback: egui::FontId, size: f32) -> egui::FontId {
    if installed.contains(&role) {
        egui::FontId::new(size, family(role))
    } else {
        fallback
    }
}

/// A key that changes whenever the font settings change, so the theme can be reinstalled.
pub fn font_signature(fonts: &rc_core::config::Fonts, body_size: f32) -> String {
    format!(
        "{}|{}|{}|{}|{}|{}|ai={}|{:?}|{}|{:?}|{}|{:?}",
        fonts.body_family,
        fonts.heading_family,
        fonts.mono_family,
        fonts.heading_size,
        fonts.mono_size,
        body_size,
        fonts.ai.text_family,
        fonts.ai.text_size,
        fonts.ai.code_family,
        fonts.ai.code_size,
        fonts.ai.activity_family,
        fonts.ai.activity_size
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_core::entry::{Entry, EntryKind};
    use std::path::PathBuf;

    fn entry(name: &str, kind: EntryKind) -> Entry {
        Entry::new(name, PathBuf::from("/").join(name), kind, 0)
    }

    #[test]
    fn palettes_are_distinct_and_named() {
        assert_ne!(Palette::light().background, Palette::dark().background);
        assert_eq!(
            Palette::by_name("dark").background,
            Palette::dark().background
        );
        assert_eq!(
            Palette::by_name("LIGHT").background,
            Palette::light().background
        );
        assert_eq!(
            Palette::by_name("nonsense").background,
            Palette::light().background
        );
    }

    #[test]
    fn row_style_precedence() {
        assert_eq!(
            RowStyle::for_entry(&entry("d", EntryKind::Dir)),
            RowStyle::Directory
        );
        assert_eq!(
            RowStyle::for_entry(&entry("l", EntryKind::SymlinkToFile)),
            RowStyle::Symlink
        );
        let mut ro = entry("f.txt", EntryKind::File);
        ro.attrs.readonly = true;
        assert_eq!(RowStyle::for_entry(&ro), RowStyle::Readonly);
        assert_eq!(
            RowStyle::for_entry(&entry(".hidden", EntryKind::File)),
            RowStyle::Hidden
        );
        assert_eq!(
            RowStyle::for_entry(&entry("a.zip", EntryKind::File)),
            RowStyle::Archive
        );
        assert_eq!(
            RowStyle::for_entry(&entry("a.txt", EntryKind::File)),
            RowStyle::Normal
        );
    }

    #[test]
    fn row_colours_come_from_the_palette() {
        let p = Palette::light();
        assert_eq!(RowStyle::Directory.color(&p), p.directory);
        assert_eq!(RowStyle::Normal.color(&p), p.foreground);
        let d = Palette::dark();
        assert_ne!(RowStyle::Hidden.color(&d), RowStyle::Hidden.color(&p));
    }

    #[test]
    fn the_alternate_row_colour_is_a_subtle_shift_from_the_background() {
        for palette in [Palette::light(), Palette::dark()] {
            assert_ne!(
                palette.row_alternate, palette.background,
                "zebra rows must be visible"
            );
            let (bg, alt) = (palette.background, palette.row_alternate);
            let distance = (bg.r() as i32 - alt.r() as i32).abs()
                + (bg.g() as i32 - alt.g() as i32).abs()
                + (bg.b() as i32 - alt.b() as i32).abs();
            assert!(
                (6..=60).contains(&distance),
                "the shift should be subtle but visible: {distance}"
            );
        }
    }

    #[test]
    fn buttons_and_title_bars_follow_the_theme() {
        // The regression this guards: every theme with a dark palette used to keep
        // egui's light button and title-bar colours.
        for palette in [Palette::light(), Palette::dark()] {
            let dark = palette.is_dark();
            let v = visuals(&palette, dark);
            assert_eq!(
                v.widgets.inactive.weak_bg_fill, palette.header_background,
                "button background"
            );
            assert_eq!(
                v.widgets.inactive.bg_fill, palette.header_background,
                "checkbox and slider background"
            );
            assert_eq!(
                v.widgets.open.weak_bg_fill, palette.header_background,
                "window title bar"
            );
            assert_eq!(v.widgets.noninteractive.bg_fill, palette.header_background);
            assert_eq!(v.widgets.inactive.fg_stroke.color, palette.foreground);
            // A dark theme must not leave a white button behind.
            if dark {
                assert!(
                    v.widgets.inactive.weak_bg_fill.r() < 0x80,
                    "the dark theme's buttons are dark: {:?}",
                    v.widgets.inactive.weak_bg_fill
                );
            }
            // Hover and press stay distinguishable from the resting state.
            assert_ne!(
                v.widgets.hovered.weak_bg_fill,
                v.widgets.inactive.weak_bg_fill
            );
            assert_ne!(
                v.widgets.active.weak_bg_fill,
                v.widgets.hovered.weak_bg_fill
            );
        }
    }

    #[test]
    fn visuals_take_the_palette_colours() {
        let p = Palette::dark();
        let v = visuals(&p, true);
        assert_eq!(v.panel_fill, p.background);
        assert_eq!(v.override_text_color, Some(p.foreground));
    }
}

#[cfg(test)]
mod font_tests {
    use super::*;
    use rc_core::config::Fonts;

    /// The bundled icon font is a real font file, so it can stand in for an installed one.
    fn temp_font_family() -> (tempfile::TempDir, Vec<rc_core::font::FontFile>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("RcTestSans-Regular.ttf");
        std::fs::write(&path, crate::icons::FONT_BYTES).unwrap();
        let found = rc_core::font::discover_in(&[dir.path().to_path_buf()]);
        (dir, found)
    }

    #[test]
    fn a_chosen_font_is_registered_and_reported() {
        let (_dir, found) = temp_font_family();
        assert_eq!(found.len(), 1, "the test font is found: {found:?}");
        let ctx = egui::Context::default();
        let fonts = Fonts {
            body_family: found[0].family.clone(),
            mono_family: found[0].family.clone(),
            ..Default::default()
        };
        let (installed, failures) = install_user_fonts(&ctx, &fonts, &found);
        assert!(failures.is_empty(), "{failures:?}");
        assert_eq!(installed, vec!["body", "mono"]);
        // The styles then point at those families.
        install_text_styles(&ctx, &fonts, 14.0, &installed);
        let style = ctx.style_of(egui::Theme::Dark);
        let body = style.text_styles.get(&TextStyle::Body).cloned().unwrap();
        assert_eq!(body.family, family("body"));
        assert_eq!(body.size, 14.0);
        let mono = style
            .text_styles
            .get(&TextStyle::Monospace)
            .cloned()
            .unwrap();
        assert_eq!(mono.family, family("mono"));
        // The heading family was not chosen, so it stays the built-in one, one size larger.
        let heading = style.text_styles.get(&TextStyle::Heading).cloned().unwrap();
        assert_eq!(heading.family, egui::FontFamily::Proportional);
    }

    #[test]
    fn a_missing_family_is_reported_instead_of_silently_ignored() {
        let ctx = egui::Context::default();
        let fonts = Fonts {
            body_family: "No Such Font".to_string(),
            ..Default::default()
        };
        let (installed, failures) = install_user_fonts(&ctx, &fonts, &[]);
        assert!(installed.is_empty());
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(failures[0].contains("No Such Font"), "{failures:?}");
        // And the styles fall back to the built-in face, so nothing breaks.
        install_text_styles(&ctx, &fonts, 14.0, &installed);
        let style = ctx.style_of(egui::Theme::Dark);
        let body = style.text_styles.get(&TextStyle::Body).cloned().unwrap();
        assert_eq!(body.family, egui::FontFamily::Proportional);
    }

    #[test]
    fn the_signature_changes_with_any_font_setting() {
        let base = Fonts::default();
        let signature = font_signature(&base, 14.0);
        assert_eq!(signature, font_signature(&Fonts::default(), 14.0));
        assert_ne!(signature, font_signature(&base, 15.0));
        let mut other = base.clone();
        other.mono_family = "X".to_string();
        assert_ne!(signature, font_signature(&other, 14.0));
        let mut sizes = base.clone();
        sizes.heading_size = 20.0;
        assert_ne!(signature, font_signature(&sizes, 14.0));
    }
}

#[cfg(test)]
mod icon_fallback_tests {
    use super::*;
    use rc_core::config::Fonts;

    /// A custom family must keep the icon font as its last fallback, or the tool bar's icons
    /// become characters the font cannot draw — and a missing glyph is a panic in egui.
    #[test]
    fn arabic_fallback_prefers_a_dedicated_face() {
        // A face is chosen by what its character map can draw, so the fixture writes real (synthetic)
        // font files rather than relying on names alone.
        let dir = tempfile::tempdir().unwrap();
        let covered = rc_core::font::ARABIC_SAMPLE;
        let naskh = write_covering_font(&dir, "NotoNaskhArabic-Regular.ttf", covered);
        let arabic = write_covering_font(&dir, "NotoSansArabic-Regular.ttf", covered);
        // A family this build cannot read at all: it must never be chosen.
        let unreadable = rc_core::font::FontFile {
            family: "Unknown".into(),
            path: dir.path().join("not-a-font.ttf"),
            mono: false,
            regular: true,
        };
        let fonts = vec![
            unreadable.clone(),
            rc_core::font::FontFile {
                family: "Noto Naskh Arabic".into(),
                path: naskh,
                mono: false,
                regular: true,
            },
            rc_core::font::FontFile {
                family: "Noto Sans Arabic".into(),
                path: arabic.clone(),
                mono: false,
                regular: true,
            },
        ];
        assert_eq!(
            arabic_fallback(&fonts).unwrap().family,
            "Noto Sans Arabic",
            "the preferred dedicated face wins when both cover the script"
        );
        assert!(
            arabic_fallback(&[unreadable]).is_none(),
            "a face whose character map cannot be read is not a fallback"
        );

        // The bug the coverage check exists for: a family whose name says Arabic but whose character map
        // does not cover the script must not be installed as the fallback.
        let dir2 = tempfile::tempdir().unwrap();
        let latin_only = write_covering_font(&dir2, "DejaVuSans.ttf", "abcdefghijklmnopqrstuvwxyz");
        let impostor = vec![rc_core::font::FontFile {
            family: "DejaVu Sans".into(),
            path: latin_only,
            mono: false,
            regular: true,
        }];
        assert!(
            arabic_fallback(&impostor).is_none(),
            "a Latin-only face is not an Arabic fallback, whatever it is called"
        );
    }

    /// Write a synthetic font whose character map covers exactly `sample`.
    fn write_covering_font(
        dir: &tempfile::TempDir,
        name: &str,
        sample: &str,
    ) -> std::path::PathBuf {
        let path = dir.path().join(name);
        // One wide range per contiguous run of codepoints in the sample; generous is fine here because
        // the question is coverage, not the exact glyph set.
        let mut codepoints: Vec<u32> = sample.chars().map(|c| c as u32).collect();
        codepoints.sort_unstable();
        let ranges: Vec<(u32, u32)> =
            codepoints
                .into_iter()
                .fold(Vec::new(), |mut ranges: Vec<(u32, u32)>, code| {
                    match ranges.last_mut() {
                        Some((_, end)) if code <= end.saturating_add(8) => *end = code,
                        _ => ranges.push((code, code)),
                    }
                    ranges
                });
        std::fs::write(&path, synthetic_font(&ranges)).unwrap();
        path
    }

    /// A minimal sfnt container with one full-Unicode `cmap` of the given ranges.
    fn synthetic_font(ranges: &[(u32, u32)]) -> Vec<u8> {
        let mut body: Vec<u8> = Vec::new();
        body.extend(12u16.to_be_bytes());
        body.extend(0u16.to_be_bytes());
        body.extend(((16 + ranges.len() * 12) as u32).to_be_bytes());
        body.extend(0u32.to_be_bytes());
        body.extend((ranges.len() as u32).to_be_bytes());
        for (start, end) in ranges {
            body.extend(start.to_be_bytes());
            body.extend(end.to_be_bytes());
            body.extend(0u32.to_be_bytes());
        }
        let mut cmap: Vec<u8> = Vec::new();
        cmap.extend(0u16.to_be_bytes());
        cmap.extend(1u16.to_be_bytes());
        cmap.extend(3u16.to_be_bytes());
        cmap.extend(10u16.to_be_bytes());
        cmap.extend(12u32.to_be_bytes());
        cmap.extend(body);
        let mut font: Vec<u8> = Vec::new();
        font.extend([0x00, 0x01, 0x00, 0x00]);
        font.extend(1u16.to_be_bytes());
        font.extend([0, 0, 0, 0, 0, 0]);
        font.extend(b"cmap");
        font.extend(0u32.to_be_bytes());
        font.extend(28u32.to_be_bytes());
        font.extend((cmap.len() as u32).to_be_bytes());
        font.extend(cmap);
        font
    }

    #[test]
    fn a_custom_family_keeps_the_icon_font_as_a_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("RcTestSans-Regular.ttf");
        std::fs::write(&path, crate::icons::FONT_BYTES).unwrap();
        let found = rc_core::font::discover_in(&[dir.path().to_path_buf()]);
        let ctx = egui::Context::default();
        let fonts = Fonts {
            body_family: found[0].family.clone(),
            ..Default::default()
        };
        let (installed, failures) = install_user_fonts(&ctx, &fonts, &found);
        assert!(failures.is_empty(), "{failures:?}");
        assert!(installed.contains(&"body"));
        // egui only builds its font atlas during a pass, so run one before asking questions.
        // The texture deltas have to be collected, or dropping them panics.
        let output = ctx.run_ui(egui::RawInput::default(), |_| {});
        let mut deltas = output.textures_delta;
        deltas.clear();
        // Ask egui itself which fonts the family is built from.
        let families = ctx.fonts(|f| f.definitions().families.clone());
        let body = families
            .get(&family("body"))
            .expect("the custom family is registered");
        assert_eq!(body.len(), 2, "the user font plus the icons: {body:?}");
        assert!(
            body.last().unwrap().contains(crate::icons::FONT_NAME),
            "the icons are the fallback: {body:?}"
        );
        // Every icon must therefore still be drawable: laying text out would panic on a missing
        // glyph, so this is the check that matters.
        ctx.fonts_mut(|f| {
            for icon in crate::icons::Icon::all() {
                assert!(
                    f.has_glyph(&egui::FontId::new(14.0, family("body")), icon.glyph()),
                    "{icon:?} cannot be drawn in the custom family"
                );
            }
        });
    }

    #[test]
    fn the_bundled_arabic_face_really_covers_the_interface() {
        // The whole point of bundling: a machine with no Arabic font still reads the Arabic interface. The
        // assertion is against the bytes compiled into the binary, so a replacement font that cannot draw
        // the script fails here rather than shipping boxes to a reader.
        assert!(
            bundled_arabic_covers_sample(),
            "the bundled {} must cover the Arabic sample",
            ARABIC_FALLBACK_ATTRIBUTION
        );
        // And the licence that makes bundling lawful travels with it.
        assert!(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("assets/fonts/LICENSE-NotoSansArabic-OFL.txt")
                .exists(),
            "the OFL text ships beside the font"
        );
    }

    #[test]
    fn the_bundled_face_is_the_last_resort_not_the_first_choice() {
        // A machine with a covering face keeps it: the selection asks the installed faces first.
        let dir = tempfile::tempdir().unwrap();
        let installed = write_covering_font(
            &dir,
            "NotoSansArabic-Regular.ttf",
            rc_core::font::ARABIC_SAMPLE,
        );
        let fonts = vec![rc_core::font::FontFile {
            family: "Noto Sans Arabic".into(),
            path: installed,
            mono: false,
            regular: true,
        }];
        assert_eq!(
            arabic_fallback(&fonts).map(|font| font.family.as_str()),
            Some("Noto Sans Arabic"),
            "an installed covering face is preferred over the bundled one"
        );
        // With nothing installed that covers the script, the bundled face is what the installer falls back
        // to — proven by the coverage test above rather than by installing into a context here.
        assert!(arabic_fallback(&[]).is_none());
    }
}
