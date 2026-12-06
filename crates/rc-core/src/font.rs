//! Finding the fonts already installed on this machine.
//!
//! RCommander ships with egui's built-in fonts, which are readable but not *yours*. This module
//! looks for `ttf`/`otf` files in the places the platform keeps them and turns each file into a
//! family name, so the options dialog can offer a list instead of asking for a path.
//!
//! Two honest limits:
//!
//! * The family name is guessed from the **file name** (`DejaVuSansMono-Bold.ttf` → *DejaVu Sans
//!   Mono*), because parsing the name table of every font on a machine is a lot of machinery for a
//!   picker. A file whose name says nothing useful is skipped instead of being offered as
//!   something it is not.
//! * Only files that actually **start** like a font are kept ([`looks_like_font`]): egui parses the
//!   bytes lazily, so handing it a stray `.ttf` extension would turn into a panic on the first
//!   frame. Checking the four magic bytes costs nothing and removes that class of crash.

use std::path::{Path, PathBuf};

/// How deep to walk under each font directory; real installations are shallow.
const MAX_DEPTH: usize = 4;

/// How many files to look at, so a pathological fonts directory cannot stall a start-up scan.
const MAX_FILES: usize = 4000;

/// One font file offered in the picker.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FontFile {
    /// Family name as shown to the user (`DejaVu Sans Mono`).
    pub family: String,
    /// Where the bytes come from.
    pub path: PathBuf,
    /// True when the name suggests a monospaced face.
    pub mono: bool,
    /// True for the regular weight, which is the one to load for body text.
    pub regular: bool,
}

impl FontFile {
    /// The label in the picker: the family, plus a hint when the file is not the regular weight.
    pub fn label(&self) -> String {
        if self.regular {
            self.family.clone()
        } else {
            format!("{} (not regular)", self.family)
        }
    }
}

/// The directories a platform keeps fonts in, in the order they should be scanned.
///
/// Missing directories are simply skipped, so the list can be generous.
pub fn font_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    #[cfg(unix)]
    if let Some(home) = crate::drive::home_dir() {
        dirs.push(home.join(".local/share/fonts"));
        dirs.push(home.join(".fonts"));
        dirs.push(home.join("Library/Fonts"));
    }
    #[cfg(windows)]
    if crate::drive::home_dir().is_some()
        && let Some(local) = std::env::var_os("LOCALAPPDATA")
    {
        dirs.push(PathBuf::from(local).join("Microsoft/Windows/Fonts"));
    }
    #[cfg(unix)]
    {
        dirs.push(PathBuf::from("/usr/share/fonts"));
        dirs.push(PathBuf::from("/usr/local/share/fonts"));
        dirs.push(PathBuf::from("/Library/Fonts"));
        dirs.push(PathBuf::from("/System/Library/Fonts"));
    }
    #[cfg(windows)]
    {
        if let Some(root) = std::env::var_os("SystemRoot") {
            dirs.push(PathBuf::from(root).join("Fonts"));
        }
    }
    dirs
}

/// Scan the platform's font directories.
pub fn discover() -> Vec<FontFile> {
    discover_in(&font_dirs())
}

/// Scan `dirs` (the tests use their own).
pub fn discover_in(dirs: &[PathBuf]) -> Vec<FontFile> {
    let mut found: Vec<FontFile> = Vec::new();
    let mut budget = MAX_FILES;
    for dir in dirs {
        walk(dir, 0, &mut found, &mut budget);
    }
    // One entry per family, preferring the regular weight; sorted so the picker is stable.
    found.sort_by(|a, b| {
        a.family
            .to_lowercase()
            .cmp(&b.family.to_lowercase())
            .then_with(|| b.regular.cmp(&a.regular))
            .then_with(|| a.path.cmp(&b.path))
    });
    found.dedup_by(|a, b| a.family == b.family);
    found
}

fn walk(dir: &Path, depth: usize, out: &mut Vec<FontFile>, budget: &mut usize) {
    if depth > MAX_DEPTH || *budget == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    children.sort();
    for path in children {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        if path.is_dir() {
            walk(&path, depth + 1, out, budget);
            continue;
        }
        if let Some(font) = describe(&path) {
            out.push(font);
        }
    }
}

/// Turn one file into a [`FontFile`], or `None` when it is not something we can offer.
pub fn describe(path: &Path) -> Option<FontFile> {
    let extension = path.extension()?.to_string_lossy().to_ascii_lowercase();
    // `.ttc` is a collection: ab_glyph would need to pick a face out of it, so it is not offered.
    if extension != "ttf" && extension != "otf" {
        return None;
    }
    let stem = path.file_stem()?.to_string_lossy().to_string();
    let (family, mono, regular) = parse_file_name(&stem)?;
    // Only offer files that can actually be parsed as a font; see the module docs.
    if !looks_like_font(path) {
        return None;
    }
    Some(FontFile {
        family,
        path: path.to_path_buf(),
        mono,
        regular,
    })
}

/// Guess a family name, its weight, and whether the face is monospaced from a file stem.
///
/// Returns `None` for names that carry no family (`ab12cd.ttf`), because offering "Ab12cd" as a
/// font would be a lie.
pub fn parse_file_name(stem: &str) -> Option<(String, bool, bool)> {
    // A name with no separator, no capital *and* digits says nothing about its family (`ab12cd`),
    // while `consola` is simply a lowercase name and stays.
    if !stem.contains(['-', '_', ' '])
        && !stem.chars().any(|c| c.is_uppercase())
        && stem.chars().any(|c| c.is_ascii_digit())
    {
        return None;
    }
    // Two spellings coexist: `DejaVuSansMono-Bold` and `DejaVu_Sans_Mono_Bold`.
    let normalised = stem.replace(['-', '_'], " ");
    let lower = normalised.to_ascii_lowercase();
    let mut regular = true;
    // Weight, slant and width words are stripped: they belong to the file, not the family.
    let mut words: Vec<String> = Vec::new();
    for word in lower.split_whitespace() {
        match word {
            "bold" | "light" | "semibold" | "demibold" | "black" | "thin" | "heavy" | "medium"
            | "extrabold" | "extralight" | "ultralight" | "book" => regular = false,
            "italic" | "oblique" | "ital" | "condensed" | "expanded" | "narrow" | "wide"
            | "regular" | "normal" | "roman" => {}
            _ => words.push(word.to_string()),
        }
    }
    if words.is_empty() {
        return None;
    }
    let mono = words
        .iter()
        .any(|word| word.contains("mono") || word.contains("courier") || word.contains("consol"));
    // Names with separators keep their words; a word written without them (`DejaVuSansMono`) is
    // split on its capitals, and each word is cleaned of its weight words.
    let family = normalised
        .split_whitespace()
        .map(split_camel_case)
        .flat_map(|word| {
            word.split_whitespace()
                .map(|part| part.to_string())
                .collect::<Vec<String>>()
        })
        .filter(|word| {
            !matches!(
                word.to_ascii_lowercase().as_str(),
                "bold"
                    | "light"
                    | "italic"
                    | "oblique"
                    | "regular"
                    | "normal"
                    | "medium"
                    | "black"
                    | "thin"
                    | "heavy"
                    | "book"
                    | "semibold"
                    | "demibold"
                    | "extrabold"
                    | "extralight"
                    | "ultralight"
                    | "condensed"
                    | "expanded"
                    | "narrow"
                    | "wide"
                    | "roman"
            )
        })
        .collect::<Vec<String>>()
        .join(" ");
    let family = family.trim().to_string();
    if family.is_empty() || family.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((family, mono, regular))
}

/// `DejaVuSansMono` → `DejaVu Sans Mono`, `NotoSans` → `Noto Sans`.
///
/// A capitalised run that ends a short lowercase tail is glued to the word before it, because
/// names like *DejaVu* and *macOS* are one word; *Sans* and *Mono* are long enough to stand alone.
/// The rule is a heuristic, and the only thing that depends on it is how nice the picker reads —
/// the family is matched by the string the picker showed.
fn split_camel_case(text: &str) -> String {
    let words = split_runs(text);
    words.join(" ")
}

/// Split `text` into capitalisation runs, gluing short ones to the previous word.
fn split_runs(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut words: Vec<String> = Vec::new();
    let mut current = String::new();
    for (index, c) in chars.iter().copied().enumerate() {
        if c.is_uppercase() && index > 0 && chars[index - 1].is_lowercase() {
            // How long is this run, and how much lowercase follows it?
            let tail = chars[index + 1..]
                .iter()
                .take_while(|next| next.is_lowercase())
                .count();
            let glue = tail <= 2;
            if glue {
                current.push(c);
                continue;
            }
            words.push(std::mem::take(&mut current));
        }
        current.push(c);
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

/// True when the file starts with one of the font magic numbers egui can parse.
pub fn looks_like_font(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 4];
    if file.read_exact(&mut head).is_err() {
        return false;
    }
    matches!(
        &head,
        // TrueType outlines, CFF/OpenType, and the Apple `true` tag.
        [0x00, 0x01, 0x00, 0x00] | [b'O', b'T', b'T', b'O'] | [b't', b'r', b'u', b'e']
    )
}

/// A representative sample of the characters an Arabic interface draws.
///
/// Not every Arabic codepoint: the letters this application's packs actually use, the Arabic-Indic and
/// Western digits, the punctuation an Arabic sentence needs, and the combining marks that appear in the
/// shipped strings. A face that covers all of this can draw the interface; one that covers half of it
/// would leave holes a user would find one word at a time.
pub const ARABIC_SAMPLE: &str = concat!(
    // Letters, including the Persian and Urdu additions an Arabic UI commonly meets.
    "\u{0621}\u{0622}\u{0623}\u{0624}\u{0625}\u{0626}\u{0627}\u{0628}\u{0629}\u{062A}",
    "\u{062B}\u{062C}\u{062D}\u{062E}\u{062F}\u{0630}\u{0631}\u{0632}\u{0633}\u{0634}",
    "\u{0635}\u{0636}\u{0637}\u{0638}\u{0639}\u{063A}\u{0640}\u{0641}\u{0642}\u{0643}",
    "\u{0644}\u{0645}\u{0646}\u{0647}\u{0648}\u{0649}\u{064A}",
    "\u{067E}\u{0686}\u{0698}\u{06A9}\u{06AF}\u{06CC}",
    // Combining marks: harakat, shadda, sukun and the superscript alef the packs contain.
    "\u{064B}\u{064C}\u{064D}\u{064E}\u{064F}\u{0650}\u{0651}\u{0652}\u{0670}",
    // Digits, the Arabic comma/semicolon/question mark, guillemets and the ellipsis.
    "0123456789\u{0660}\u{0661}\u{0662}\u{0663}\u{0664}\u{0665}\u{0666}\u{0667}",
    "\u{0668}\u{0669}\u{060C}\u{061B}\u{061F}\u{00AB}\u{00BB}\u{2026}\u{00B7}",
);

/// The byte budget this build will read from one font file to answer a coverage question.
///
/// A character map is small next to the outlines; the cap keeps a pathological or corrupt file from
/// costing more than a moment, and a file over the cap is simply reported as not covered.
const MAX_CHAR_MAP_BYTES: u64 = 4 * 1024 * 1024;

/// True when `path` can draw every character in `sample`.
///
/// This asks the font's own character map, which is the only answer that matters: a family name is a
/// label, and a label does not draw. A file this build cannot parse is reported as not covering, so a
/// caller never installs a face on the strength of its name.
pub fn covers(path: &Path, sample: &str) -> bool {
    let wanted: Vec<char> = {
        let mut chars: Vec<char> = sample.chars().collect();
        chars.sort_unstable();
        chars.dedup();
        chars
    };
    if wanted.is_empty() {
        return true;
    }
    let Some(ranges) = char_ranges(path) else {
        return false;
    };
    wanted.into_iter().all(|character| {
        ranges
            .iter()
            .any(|(start, end)| (*start..=*end).contains(&(character as u32)))
    })
}

/// True when this file can draw the Arabic interface sample.
pub fn covers_arabic(path: &Path) -> bool {
    covers(path, ARABIC_SAMPLE)
}

/// The codepoint ranges a font's character map covers, merged and sorted.
///
/// `None` means this build could not read a usable character map, which a caller must treat as "cannot
/// vouch for it" rather than as "covers nothing".
pub fn char_ranges(path: &Path) -> Option<Vec<(u32, u32)>> {
    let bytes = read_bounded(path, MAX_CHAR_MAP_BYTES)?;
    parse_char_ranges(&bytes)
}

/// Read at most `limit` bytes, so a huge or hostile file cannot be read whole.
fn read_bounded(path: &Path, limit: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(limit).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// Parse the `cmap` of an sfnt container into codepoint ranges.
///
/// Handles the two formats that carry real character maps in practice — 4 (BMP, segmented) and 12
/// (32-bit groups) — and prefers a Unicode subtable over a symbol or Macintosh one.
pub fn parse_char_ranges(bytes: &[u8]) -> Option<Vec<(u32, u32)>> {
    let u16_at = |at: usize| -> Option<u16> {
        bytes
            .get(at..at + 2)
            .map(|slice| u16::from_be_bytes([slice[0], slice[1]]))
    };
    let u32_at = |at: usize| -> Option<u32> {
        bytes
            .get(at..at + 4)
            .map(|slice| u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
    };
    if !matches!(
        bytes.get(0..4),
        Some([0x00, 0x01, 0x00, 0x00])
            | Some([b'O', b'T', b'T', b'O'])
            | Some([b't', b'r', b'u', b'e'])
    ) {
        return None;
    }
    let tables = u16_at(4)? as usize;
    let mut cmap_offset = None;
    for index in 0..tables.min(512) {
        let record = 12 + index * 16;
        let tag = bytes.get(record..record + 4)?;
        if tag == b"cmap" {
            cmap_offset = Some(u32_at(record + 8)? as usize);
            break;
        }
    }
    let cmap = cmap_offset?;
    let subtables = u16_at(cmap + 2)? as usize;

    // Prefer a full-Unicode subtable; then a BMP Unicode one; then the symbol encoding.
    let mut best: Option<(u8, usize)> = None;
    for index in 0..subtables.min(64) {
        let record = cmap + 4 + index * 8;
        let platform = u16_at(record)?;
        let encoding = u16_at(record + 2)?;
        let offset = cmap + u32_at(record + 4)? as usize;
        let rank = match (platform, encoding) {
            (3, 10) => 0,
            (0, 4) | (0, 6) => 0,
            (3, 1) => 1,
            (0, _) => 1,
            (3, 0) => 2,
            _ => continue,
        };
        if best.is_none_or(|(current, _)| rank < current) {
            best = Some((rank, offset));
        }
    }
    let (_, subtable) = best?;
    match u16_at(subtable)? {
        4 => parse_format_4(bytes, subtable),
        12 => parse_format_12(bytes, subtable),
        _ => None,
    }
}

fn parse_format_4(bytes: &[u8], at: usize) -> Option<Vec<(u32, u32)>> {
    let u16_at = |offset: usize| -> Option<u16> {
        bytes
            .get(offset..offset + 2)
            .map(|slice| u16::from_be_bytes([slice[0], slice[1]]))
    };
    let segments = (u16_at(at + 6)? / 2) as usize;
    let ends = at + 14;
    let starts = ends + segments * 2 + 2;
    let mut ranges = Vec::new();
    for segment in 0..segments {
        let end = u16_at(ends + segment * 2)? as u32;
        let start = u16_at(starts + segment * 2)? as u32;
        // 0xFFFF is the mandatory terminator segment, not a character.
        if start == 0xFFFF || start > end {
            continue;
        }
        ranges.push((start, end));
    }
    merge(ranges)
}

fn parse_format_12(bytes: &[u8], at: usize) -> Option<Vec<(u32, u32)>> {
    let u32_at = |offset: usize| -> Option<u32> {
        bytes
            .get(offset..offset + 4)
            .map(|slice| u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
    };
    let groups = u32_at(at + 12)? as usize;
    let mut ranges = Vec::new();
    for group in 0..groups.min(65_536) {
        let record = at + 16 + group * 12;
        let start = u32_at(record)?;
        let end = u32_at(record + 4)?;
        if start <= end {
            ranges.push((start, end));
        }
    }
    merge(ranges)
}

/// Merge overlapping ranges so coverage tests stay cheap and results stable.
fn merge(mut ranges: Vec<(u32, u32)>) -> Option<Vec<(u32, u32)>> {
    if ranges.is_empty() {
        return None;
    }
    ranges.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match merged.last_mut() {
            Some((_, last_end)) if start <= last_end.saturating_add(1) => {
                *last_end = (*last_end).max(end);
            }
            _ => merged.push((start, end)),
        }
    }
    Some(merged)
}

/// The regular face of `family`, when it was found.
pub fn find<'a>(fonts: &'a [FontFile], family: &str) -> Option<&'a FontFile> {
    let wanted = family.trim().to_lowercase();
    if wanted.is_empty() {
        return None;
    }
    fonts
        .iter()
        .find(|font| font.family.to_lowercase() == wanted && font.regular)
        .or_else(|| {
            fonts
                .iter()
                .find(|font| font.family.to_lowercase() == wanted)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_name_becomes_a_readable_family() {
        assert_eq!(
            parse_file_name("DejaVuSansMono-Bold"),
            Some(("DejaVu Sans Mono".to_string(), true, false))
        );
        assert_eq!(
            parse_file_name("DejaVuSans"),
            Some(("DejaVu Sans".to_string(), false, true))
        );
        assert_eq!(
            parse_file_name("Noto_Sans_Mono_Regular"),
            Some(("Noto Sans Mono".to_string(), true, true))
        );
        assert_eq!(
            parse_file_name("LiberationSerif-Italic"),
            Some(("Liberation Serif".to_string(), false, true))
        );
        // Monospace is recognised from the usual hints.
        assert!(parse_file_name("CourierNew").unwrap().1);
        assert!(parse_file_name("consola").unwrap().1);
        // A name that says nothing is not offered: "Ab12cd" would be a lie.
        assert_eq!(parse_file_name("ab12cd"), None);
        assert_eq!(parse_file_name("1234"), None);
        assert_eq!(parse_file_name("Bold"), None);
    }

    #[test]
    fn camel_case_names_are_split_on_the_capitals() {
        assert_eq!(split_camel_case("DejaVuSansMono"), "DejaVu Sans Mono");
        assert_eq!(split_camel_case("ABCDef"), "ABCDef");
        assert_eq!(split_camel_case("NotoSans"), "Noto Sans");
    }

    #[test]
    fn a_scan_finds_fonts_and_skips_anything_else() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("nested")).unwrap();
        // A real TrueType header, then nothing: enough for the magic check.
        let write = |path: &std::path::Path, head: &[u8]| {
            std::fs::write(path, head).unwrap();
        };
        write(&root.join("MyFont-Regular.ttf"), b"\x00\x01\x00\x00rest");
        write(&root.join("OtherMono.ttf"), b"\x00\x01\x00\x00rest");
        write(&root.join("nested/DeepSans.otf"), b"OTTOrest");
        // Not a font: a text file with a font extension, a collection, an unrelated file.
        write(&root.join("Broken.ttf"), b"this is not a font");
        write(&root.join("Collection.ttc"), b"ttcfrest");
        write(&root.join("notes.txt"), b"hello");

        let found = discover_in(&[root.to_path_buf()]);
        let families: Vec<&str> = found.iter().map(|font| font.family.as_str()).collect();
        assert!(families.contains(&"My Font"), "{families:?}");
        assert!(families.contains(&"Other Mono"), "{families:?}");
        assert!(families.contains(&"Deep Sans"), "{families:?}");
        assert!(!families.contains(&"Broken"), "a broken file is skipped");
        assert!(!families.contains(&"Collection"), "a collection is skipped");
        assert!(!families.contains(&"notes"), "an unrelated file is skipped");
        // Sorted, so the picker does not jump around between scans.
        let mut sorted = families.clone();
        sorted.sort_by_key(|name| name.to_lowercase());
        assert_eq!(families, sorted);
        // The regular face is preferred when both weights exist.
        write(&root.join("MyFont-Bold.ttf"), b"\x00\x01\x00\x00rest");
        let found = discover_in(&[root.to_path_buf()]);
        let my = find(&found, "my font").expect("the family is found case-insensitively");
        assert!(my.regular, "the regular weight is the one offered: {my:?}");
    }

    #[test]
    fn the_magic_check_recognises_the_real_formats() {
        let dir = tempfile::tempdir().unwrap();
        for (name, head, expected) in [
            ("truetype.ttf", &b"\x00\x01\x00\x00"[..], true),
            ("opentype.otf", &b"OTTO"[..], true),
            ("apple.ttf", &b"true"[..], true),
            ("short.ttf", &b"ab"[..], false),
            ("text.ttf", &b"hello"[..], false),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, head).unwrap();
            assert_eq!(looks_like_font(&path), expected, "{name}");
        }
        assert!(!looks_like_font(&dir.path().join("missing.ttf")));
    }

    #[test]
    fn the_platform_directories_are_plausible() {
        let dirs = font_dirs();
        assert!(!dirs.is_empty(), "there is always somewhere to look");
        // Scanning the real machine must not fail, whatever is installed.
        let fonts = discover();
        for font in fonts.iter().take(5) {
            assert!(!font.family.is_empty(), "{font:?}");
            assert!(
                font.path.extension().is_some(),
                "only files are offered: {font:?}"
            );
        }
        // Nothing is lost by scanning the same list twice.
        let again = discover_in(&font_dirs());
        assert_eq!(fonts.len(), again.len());
    }

    /// A minimal sfnt container with one `cmap` table, so coverage can be tested without a font file.
    fn synthetic_font(format: u16, ranges: &[(u32, u32)]) -> Vec<u8> {
        let mut cmap: Vec<u8> = Vec::new();
        // Only the offsets are built after the body, so record placeholders first.
        if format == 4 {
            let segments = ranges.len() + 1;
            let mut body: Vec<u8> = Vec::new();
            body.extend(4u16.to_be_bytes());
            body.extend(((14 + segments * 8) as u16).to_be_bytes()); // length, padded generously
            body.extend(0u16.to_be_bytes()); // language
            body.extend(((segments * 2) as u16).to_be_bytes());
            for _ in 0..3 {
                body.extend(0u16.to_be_bytes()); // searchRange, entrySelector, rangeShift
            }
            for (_, end) in ranges {
                body.extend((*end as u16).to_be_bytes());
            }
            body.extend(0xFFFFu16.to_be_bytes());
            body.extend(0u16.to_be_bytes()); // reservedPad
            for (start, _) in ranges {
                body.extend((*start as u16).to_be_bytes());
            }
            body.extend(0xFFFFu16.to_be_bytes());
            for _ in 0..segments {
                body.extend(0u16.to_be_bytes()); // idDelta
            }
            for _ in 0..segments {
                body.extend(0u16.to_be_bytes()); // idRangeOffset
            }
            cmap.extend(0u16.to_be_bytes()); // version
            cmap.extend(1u16.to_be_bytes()); // one subtable
            cmap.extend(3u16.to_be_bytes()); // Windows
            cmap.extend(1u16.to_be_bytes()); // Unicode BMP
            cmap.extend(12u32.to_be_bytes()); // offset of the subtable
            cmap.extend(body);
        } else {
            let mut body: Vec<u8> = Vec::new();
            body.extend(12u16.to_be_bytes());
            body.extend(16u16.to_be_bytes()); // reserved
            body.extend(((16 + ranges.len() * 12) as u32).to_be_bytes());
            body.extend(0u32.to_be_bytes()); // language
            body.extend((ranges.len() as u32).to_be_bytes());
            for (start, end) in ranges {
                body.extend(start.to_be_bytes());
                body.extend(end.to_be_bytes());
                body.extend(0u32.to_be_bytes()); // glyph id
            }
            cmap.extend(0u16.to_be_bytes());
            cmap.extend(1u16.to_be_bytes());
            cmap.extend(3u16.to_be_bytes());
            cmap.extend(10u16.to_be_bytes()); // full Unicode
            cmap.extend(12u32.to_be_bytes());
            cmap.extend(body);
        }
        let mut font: Vec<u8> = Vec::new();
        font.extend([0x00, 0x01, 0x00, 0x00]); // TrueType outlines
        font.extend(1u16.to_be_bytes()); // one table
        font.extend([0, 0, 0, 0, 0, 0]); // search fields, unused here
        font.extend(b"cmap");
        font.extend(0u32.to_be_bytes()); // checksum
        font.extend(28u32.to_be_bytes()); // offset: right after the directory
        font.extend((cmap.len() as u32).to_be_bytes());
        font.extend(cmap);
        font
    }

    fn write_font(name: &str, bytes: &[u8]) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        (dir, path)
    }

    #[test]
    fn coverage_is_answered_by_the_character_map_not_by_the_family_name() {
        // The bug this exists for: a face whose *name* suggests it covers Arabic was installed as the
        // fallback, and the script then drew as boxes. A font that does not cover the sample must be
        // reported as not covering, whatever it is called.
        let (_dir, path) = write_font(
            "NotoSansArabic-Regular.ttf",
            &synthetic_font(4, &[(0x0621, 0x064A)]),
        );
        // It covers the letters but not the digits or punctuation, so it is not enough for the UI.
        assert!(!covers_arabic(&path));
        assert!(covers(&path, "\u{0628}\u{0645}"));
        // A face with full coverage passes.
        let (_dir, path) = write_font(
            "anything.ttf",
            &synthetic_font(
                12,
                &[
                    (0x0020, 0x007E),
                    (0x00A0, 0x00FF),
                    (0x0600, 0x06FF),
                    (0x2000, 0x206F),
                ],
            ),
        );
        assert!(covers_arabic(&path));
        assert!(covers(
            &path,
            "hello \u{0645}\u{0631}\u{062D}\u{0628}\u{0627}"
        ));
    }

    #[test]
    fn an_unreadable_or_foreign_file_never_claims_coverage() {
        let (_dir, missing) = write_font("missing.ttf", b"");
        assert!(!covers_arabic(&missing));
        let (_dir, text) = write_font("not-a-font.ttf", b"this is not a font at all");
        assert!(!covers_arabic(&text));
        // A container this build cannot read is "cannot vouch for it", never "covers it".
        assert!(char_ranges(&text).is_none());
        // And an empty sample needs nothing from the font.
        assert!(covers(&text, ""));
    }

    #[test]
    fn both_segmented_and_grouped_character_maps_are_understood() {
        let (_dir, bmp) = write_font("bmp.ttf", &synthetic_font(4, &[(0x0041, 0x005A)]));
        assert!(covers(&bmp, "ABC"));
        assert!(!covers(&bmp, "abc"), "the map says capitals only");
        let (_dir, full) = write_font("full.ttf", &synthetic_font(12, &[(0x10000, 0x1000F)]));
        assert!(
            covers(&full, "\u{10001}"),
            "a supplementary plane character"
        );
        assert!(!covers(&full, "A"));
        // Ranges are merged, so a coverage test is a handful of comparisons rather than one per code.
        let ranges = char_ranges(&full).unwrap();
        assert_eq!(ranges, vec![(0x10000, 0x1000F)]);
    }
}
