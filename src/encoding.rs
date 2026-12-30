//! Encodings of text files: recognizing them, reading and writing.
use crate::look::pal;
use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use eframe::egui::{self, RichText};
use encoding_rs as rs;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Encoding {
    kind: &'static rs::Encoding,
    /// The file begins with a mark that tells the encoding.
    bom: bool,
}

pub const UTF8: Encoding = Encoding { kind: rs::UTF_8, bom: false };

/// What can be chosen, in this order.
const ALL: [(&str, &rs::Encoding, bool); 26] = [
    ("UTF-8", rs::UTF_8, false), ("UTF-8 with BOM", rs::UTF_8, true), ("UTF-16 LE", rs::UTF_16LE, true), ("UTF-16 BE", rs::UTF_16BE, true),
    ("Cyrillic (Windows-1251)", rs::WINDOWS_1251, false), ("Cyrillic (DOS, CP866)", rs::IBM866, false), ("Cyrillic (KOI8-R)", rs::KOI8_R, false),
    ("Cyrillic (KOI8-U)", rs::KOI8_U, false), ("Cyrillic (ISO 8859-5)", rs::ISO_8859_5, false), ("Western (Windows-1252)", rs::WINDOWS_1252, false),
    ("Western (ISO 8859-15)", rs::ISO_8859_15, false), ("Central European (Windows-1250)", rs::WINDOWS_1250, false), ("Central European (ISO 8859-2)", rs::ISO_8859_2, false),
    ("Greek (Windows-1253)", rs::WINDOWS_1253, false), ("Turkish (Windows-1254)", rs::WINDOWS_1254, false), ("Hebrew (Windows-1255)", rs::WINDOWS_1255, false),
    ("Arabic (Windows-1256)", rs::WINDOWS_1256, false), ("Baltic (Windows-1257)", rs::WINDOWS_1257, false), ("Vietnamese (Windows-1258)", rs::WINDOWS_1258, false),
    ("Thai (Windows-874)", rs::WINDOWS_874, false), ("Japanese (Shift JIS)", rs::SHIFT_JIS, false), ("Japanese (EUC-JP)", rs::EUC_JP, false),
    ("Simplified Chinese (GBK)", rs::GBK, false), ("Simplified Chinese (GB18030)", rs::GB18030, false), ("Traditional Chinese (Big5)", rs::BIG5, false), ("Korean (EUC-KR)", rs::EUC_KR, false),
];

impl Encoding {
    fn wide(self) -> bool {
        self.kind == rs::UTF_16LE || self.kind == rs::UTF_16BE
    }

    fn mark(self) -> &'static [u8] {
        match self.kind {
            k if k == rs::UTF_8 => b"\xef\xbb\xbf",
            k if k == rs::UTF_16LE => b"\xff\xfe",
            k if k == rs::UTF_16BE => b"\xfe\xff",
            _ => b"",
        }
    }

    pub fn name(self) -> String {
        match ALL.iter().find(|a| a.1 == self.kind && (a.2 == self.bom || self.wide())) {
            Some(a) if self.wide() && !self.bom => format!("{} without BOM", a.0),
            Some(a) => a.0.into(),
            None => self.kind.name().into(),
        }
    }

    /// The bytes as they are in a file; otherwise the first place that this
    /// encoding has no sign for.
    pub fn encode(self, text: &str) -> Result<Vec<u8>, usize> {
        let mut out = if self.bom { self.mark().to_vec() } else { vec![] };
        if self.wide() {
            let little = self.kind == rs::UTF_16LE;
            out.extend(text.encode_utf16().flat_map(|u| if little { u.to_le_bytes() } else { u.to_be_bytes() }));
            return Ok(out);
        }
        let (data, _, bad) = self.kind.encode(text);
        if bad {
            return Err(text.char_indices().find(|(_, c)| self.kind.encode(c.encode_utf8(&mut [0; 4])).2).map_or(0, |c| c.0));
        }
        out.extend_from_slice(&data);
        Ok(out)
    }
}

pub struct Decoded {
    pub text: String,
    /// None: it isn't a text at all.
    pub encoding: Option<Encoding>,
    /// Some bytes have no meaning in this encoding.
    pub damaged: bool,
    /// Writing the text gives the same bytes again, so it can be edited.
    /// Not looked at in files that are too large for this.
    pub exact: bool,
}

impl Decoded {
    pub fn name(&self) -> String {
        match self.encoding {
            None => "not a text file".into(),
            Some(e) if self.damaged => format!("{} with errors", e.name()),
            Some(e) => e.name(),
        }
    }
}

/// Reads bytes as a text, in the encoding that was chosen or that fits best.
pub fn decode(mut data: Vec<u8>, chosen: Option<Encoding>) -> Decoded {
    let Some(mut e) = chosen.or_else(|| detect(&data)) else {
        // Without taking more memory; the readable parts can still be found.
        data.iter_mut().filter(|b| !matches!(b, b'\n' | b'\t' | b' '..=b'~')).for_each(|b| *b = b'.');
        return Decoded { text: String::from_utf8(data).unwrap_or_default(), encoding: None, damaged: false, exact: false };
    };
    // Whether there is a mark is up to the file, not to who chooses.
    e.bom = !e.mark().is_empty() && data.starts_with(e.mark());
    if e.kind == rs::UTF_8 {
        if e.bom {
            data.drain(..3);
        }
        return match String::from_utf8(data) {
            Ok(text) => Decoded { text, encoding: Some(e), damaged: false, exact: true },
            Err(b) => Decoded { text: String::from_utf8_lossy(b.as_bytes()).into_owned(), encoding: Some(e), damaged: true, exact: false },
        };
    }
    let (text, damaged) = e.kind.decode_without_bom_handling(&data[if e.bom { 2 } else { 0 }..]);
    let text = text.into_owned();
    let exact = !damaged && data.len() as u64 <= crate::editor::LIMIT && e.encode(&text).is_ok_and(|d| d == data);
    Decoded { text, encoding: Some(e), damaged, exact }
}

/// None for files that are not text.
fn detect(data: &[u8]) -> Option<Encoding> {
    for kind in [rs::UTF_8, rs::UTF_16LE, rs::UTF_16BE] {
        let e = Encoding { kind, bom: true };
        if data.starts_with(e.mark()) {
            return Some(e);
        }
    }
    if memchr::memchr(0, data).is_some() {
        // Latin text in UTF-16 has a zero in every other place.
        let part = &data[..data.len().min(1 << 16)];
        let zeros = |odd| part.iter().skip(odd).step_by(2).filter(|b| **b == 0).count();
        let (even, odd, enough) = (zeros(0), zeros(1), part.len() / 4);
        return match data.len() % 2 {
            0 if even == 0 && odd > enough => Some(Encoding { kind: rs::UTF_16LE, bom: false }),
            0 if odd == 0 && even > enough => Some(Encoding { kind: rs::UTF_16BE, bom: false }),
            _ => None,
        };
    }
    let Err(error) = std::str::from_utf8(data) else { return Some(UTF8) };
    // A log with a few broken places, or another encoding?
    let (mut good, mut bad) = (0, 0);
    for c in data[error.valid_up_to().saturating_sub(1 << 20)..].utf8_chunks() {
        good += c.valid().chars().filter(|c| !c.is_ascii()).count();
        bad += usize::from(!c.invalid().is_empty());
    }
    if good > bad {
        return Some(UTF8);
    }
    // Only what isn't English tells something.
    let from = data.iter().position(|b| *b >= 0x80).unwrap_or(0).saturating_sub(1000);
    let mut d = EncodingDetector::new(Iso2022JpDetection::Deny);
    d.feed(&data[from..data.len().min(from + (1 << 20))], true);
    let mut kind = d.guess(country(), Utf8Detection::Deny);
    // The two differ only in eight places.
    if kind == rs::KOI8_U && !data.iter().any(|b| b"\xa4\xa6\xa7\xad\xb4\xb6\xb7\xbd".contains(b)) {
        kind = rs::KOI8_R;
    }
    Some(Encoding { kind, bom: false })
}

/// For short texts it helps to know where the computer is used.
#[cfg(windows)]
fn country() -> Option<&'static [u8]> {
    Some(match unsafe { windows_sys::Win32::Globalization::GetACP() } {
        1251 => b"ru",
        1250 => b"pl",
        1253 => b"gr",
        1254 => b"tr",
        1255 => b"il",
        1257 => b"lt",
        874 => b"th",
        932 => b"jp",
        936 => b"cn",
        949 => b"kr",
        950 => b"tw",
        _ => return None,
    })
}

#[cfg(not(windows))]
fn country() -> Option<&'static [u8]> {
    None
}

/// A menu with all encodings; returns what was clicked.
pub fn choose(ui: &mut egui::Ui, now: Option<Encoding>) -> Option<Encoding> {
    let mut out = None;
    egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
        ui.set_min_width(250.0);
        for (name, kind, bom) in ALL {
            let e = Encoding { kind, bom };
            if ui.selectable_label(now == Some(e), name).clicked() {
                out = Some(e);
                ui.close();
            }
        }
    });
    out
}

/// Small text below a file that opens a menu.
pub fn button(ui: &mut egui::Ui, text: &str, hint: &str, content: impl FnOnce(&mut egui::Ui)) {
    ui.spacing_mut().button_padding = egui::vec2(6.0, 0.0);
    let b = egui::Button::new(RichText::new(text).color(pal().muted).size(12.0)).min_size(egui::vec2(0.0, 18.0));
    let (resp, _) = egui::containers::menu::MenuButton::from_button(b).ui(ui, content);
    resp.on_hover_text(hint);
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUSSIAN: &str = "# Настройки сервера\nпорт = 8080\nИмя = Главный сервер в подвале\n";

    fn kind(d: &[u8]) -> Option<&'static rs::Encoding> {
        detect(d).map(|e| e.kind)
    }

    #[test]
    fn recognizes_russian_files() {
        for k in [rs::WINDOWS_1251, rs::IBM866, rs::KOI8_R, rs::UTF_16LE, rs::UTF_16BE, rs::UTF_8] {
            let e = Encoding { kind: k, bom: k == rs::UTF_16LE || k == rs::UTF_16BE };
            let data = e.encode(RUSSIAN).unwrap();
            let d = decode(data.clone(), None);
            assert_eq!((d.text.as_str(), d.encoding, d.exact, d.damaged), (RUSSIAN, Some(e), true, false));
        }
    }

    #[test]
    fn every_choice_gives_the_same_bytes() {
        for (name, kind, bom) in ALL {
            let e = Encoding { kind, bom };
            assert_eq!(e.name(), name);
            let data = e.encode("plain = 1\r\n").unwrap();
            let d = decode(data.clone(), Some(e));
            assert_eq!((d.text.as_str(), d.encoding, d.exact), ("plain = 1\r\n", Some(e), true), "{name}");
        }
    }

    #[test]
    fn nothing_gets_lost_silently() {
        let e = Encoding { kind: rs::WINDOWS_1251, bom: false };
        assert_eq!(e.encode("цена ≈ 5"), Err("цена ".len()));
        assert_eq!(e.encode("цена 5 €").unwrap().len(), 8);
        // Half a character at the end.
        let d = decode(b"\xff\xfea\0b".to_vec(), None);
        assert!(d.damaged && !d.exact);
        let d = decode(b"\xd0\xb6\xd0\xb6 \xff".to_vec(), None);
        assert_eq!((d.text.as_str(), d.name().as_str(), d.exact), ("жж \u{fffd}", "UTF-8 with errors", false));
        assert_eq!(decode(vec![], None).encoding, Some(UTF8));
    }

    #[test]
    fn other_files() {
        let d = decode(b"ELF\0\xff\n".to_vec(), None);
        assert_eq!((d.text.as_str(), d.encoding, d.exact), ("ELF..\n", None, false));
        assert_eq!(kind(b"a\0b\0c\0 \0"), Some(rs::UTF_16LE));
        assert_eq!(kind(b"\0a\0b\0c\0 "), Some(rs::UTF_16BE));
        assert_eq!(decode(b"\0a\0b".to_vec(), None).name(), "UTF-16 BE without BOM");
        assert_eq!(kind("Größe und Länge, schön für alle".chars().map(|c| c as u8).collect::<Vec<_>>().as_slice()), Some(rs::WINDOWS_1252));
        // The first broken place of a long text decides nothing alone.
        let mut long = "ж".repeat(3000).into_bytes();
        long.push(0xff);
        long.extend("ж".repeat(10).bytes());
        assert_eq!(kind(&long), Some(rs::UTF_8));
    }
}
