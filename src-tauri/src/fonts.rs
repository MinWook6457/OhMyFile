//! Installed font families, for the appearance settings.

use std::collections::HashMap;
use std::sync::OnceLock;

use fontdb::{Database, Language};
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct FontFamily {
    /// Family name to put in CSS `font-family` (English name when the font has one).
    pub name: String,
    /// Name shown to the user (the Korean name when the font has one).
    pub label: String,
    /// Has Hangul glyphs.
    pub hangul: bool,
    pub mono: bool,
}

/// All installed families, scanned once per process (a few hundred ms on a busy system).
pub fn families() -> &'static [FontFamily] {
    static CACHE: OnceLock<Vec<FontFamily>> = OnceLock::new();
    CACHE.get_or_init(scan)
}

fn scan() -> Vec<FontFamily> {
    let mut db = Database::new();
    db.load_system_fonts();

    let mut by_name: HashMap<String, (FontFamily, fontdb::ID)> = HashMap::new();
    for face in db.faces() {
        let pick = |lang: Language| face.families.iter().find(|(_, l)| *l == lang).map(|(n, _)| n.trim());
        let Some(name) = pick(Language::English_UnitedStates).or_else(|| face.families.first().map(|(n, _)| n.trim())) else {
            continue;
        };
        // '.'-prefixed families are macOS private system fonts; '@' are vertical-writing aliases.
        if name.is_empty() || name.starts_with('.') || name.starts_with('@') {
            continue;
        }
        let label = pick(Language::Korean_Korea).filter(|n| !n.is_empty()).unwrap_or(name);
        by_name.entry(name.to_lowercase()).or_insert_with(|| {
            let fam = FontFamily { name: name.to_string(), label: label.to_string(), hangul: false, mono: face.monospaced };
            (fam, face.id)
        });
    }

    let mut out: Vec<FontFamily> = by_name
        .into_values()
        .map(|(mut fam, id)| {
            fam.hangul = db
                .with_face_data(id, |data, index| {
                    ttf_parser::Face::parse(data, index).map(|f| f.glyph_index('한').is_some() && f.glyph_index('글').is_some()).unwrap_or(false)
                })
                .unwrap_or(false);
            fam
        })
        .collect();
    out.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()));
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn lists_some_fonts() {
        let list = super::families();
        // CI images may have no fonts at all; only check consistency.
        assert!(list.iter().all(|f| !f.name.is_empty() && !f.name.starts_with('.')));
        if cfg!(windows) {
            assert!(list.iter().any(|f| f.name.eq_ignore_ascii_case("Segoe UI")), "Segoe UI should be installed");
        }
    }
}
