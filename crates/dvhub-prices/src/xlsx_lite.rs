//! Schlanker XLSX-Leser (erstes Blatt als Zeilen) (Node `services/tariff-provider/xlsx-lite.js` @84694cce).
//!
//! ZIP über das Zentralverzeichnis, deflate mit Grenze je Eintrag (ZIP-Bomben) und CRC-Prüfung, dazu die paar
//! XML-Teile einer Arbeitsmappe. Formeln, Formate und Datumsstile werden nicht ausgewertet.

use crate::common::{TariffProviderError, TpResult};
use regex_lite::Regex;
use serde_json::Value;
use std::io::Read;
use std::sync::OnceLock;

const EOCD_SIG: u32 = 0x0605_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const LOCAL_SIG: u32 = 0x0403_4b50;
pub const DEFAULT_MAX_ENTRY_BYTES: usize = 32 * 1024 * 1024;
/// Excel kennt höchstens so viele Zeilen/Spalten; größere Adressen sind kaputt (Schutz vor Riesen-Listen).
const MAX_ROWS: usize = 1_048_576;
const MAX_COLS: usize = 16_384;
/// Höchstzahl angelegter Zellen je Tabelle (Befund 16 P1: eine einzige Zelle weit rechts legt sonst eine ganze Zeile an).
const MAX_CELLS: usize = 2_000_000;

fn fail(msg: impl std::fmt::Display) -> TariffProviderError {
    TariffProviderError::new("format", format!("XLSX nicht lesbar: {msg}"))
}

fn u16le(b: &[u8], i: usize) -> usize {
    usize::from(u16::from_le_bytes([b[i], b[i + 1]]))
}
fn u32le(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

/// `readZipEntries(buf, {maxEntryBytes})`: Name → Inhalt (Einfügereihenfolge).
pub fn read_zip_entries(buf: &[u8], max_entry_bytes: usize) -> TpResult<Vec<(String, Vec<u8>)>> {
    if buf.len() < 22 {
        return Err(fail("keine ZIP-Datei"));
    }
    let lo = buf.len().saturating_sub(22 + 0xffff);
    let eocd = (lo..=buf.len() - 22).rev().find(|&i| u32le(buf, i) == EOCD_SIG).ok_or_else(|| fail("keine ZIP-Datei"))?;
    let count = u16le(buf, eocd + 10);
    let mut p = u32le(buf, eocd + 16) as usize;
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    for _ in 0..count {
        // Geprüfte Addition: auf 32-Bit-Zielen (ARMv7) darf ein Offset wie 0xFFFFFFFF nicht überlaufen (panic = abort).
        if p.saturating_add(46) > buf.len() || u32le(buf, p) != CENTRAL_SIG {
            return Err(fail("Zentralverzeichnis beschädigt"));
        }
        let method = u16le(buf, p + 10);
        let crc = u32le(buf, p + 16);
        let comp = u32le(buf, p + 20) as usize;
        let size = u32le(buf, p + 24) as usize;
        let name_len = u16le(buf, p + 28);
        let extra_len = u16le(buf, p + 30);
        let comment_len = u16le(buf, p + 32);
        let local = u32le(buf, p + 42) as usize;
        let name_end = p.saturating_add(46 + name_len).min(buf.len());
        let name = String::from_utf8_lossy(&buf[p + 46..name_end]).into_owned();
        p = p.saturating_add(46 + name_len + extra_len + comment_len);
        if name.ends_with('/') {
            continue;
        }
        if size > max_entry_bytes {
            return Err(fail(format!("Eintrag {name} zu groß")));
        }
        if local.saturating_add(30) > buf.len() || u32le(buf, local) != LOCAL_SIG {
            return Err(fail("Eintrag beschädigt"));
        }
        let start = local + 30 + u16le(buf, local + 26) + u16le(buf, local + 28);
        let raw = buf.get(start.min(buf.len())..start.saturating_add(comp).min(buf.len())).unwrap_or(&[]);
        if raw.len() != comp {
            return Err(fail("Eintrag abgeschnitten"));
        }
        let data = match method {
            0 => raw.to_vec(),
            8 => {
                let mut d = flate2::read::DeflateDecoder::new(raw).take(max_entry_bytes as u64 + 1);
                let mut v = Vec::new();
                if d.read_to_end(&mut v).is_err() || v.len() > max_entry_bytes {
                    return Err(fail(format!("Eintrag {name} nicht entpackbar oder zu groß")));
                }
                v
            }
            m => return Err(fail(format!("Kompression {m} nicht unterstützt"))),
        };
        if data.len() != size {
            return Err(fail(format!("Eintrag {name} hat die falsche Länge")));
        }
        if crc32fast::hash(&data) != crc {
            return Err(fail(format!("Prüfsumme von {name} falsch")));
        }
        match out.iter_mut().find(|(n, _)| *n == name) {
            Some(e) => e.1 = data,
            None => out.push((name, data)),
        }
    }
    Ok(out)
}

fn re(cell: &'static OnceLock<Regex>, p: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(p).unwrap_or_else(|_| Regex::new("$^").unwrap_or_else(|_| unreachable!())))
}

/// `decodeXml`.
pub fn decode_xml(s: &str) -> String {
    static HEX: OnceLock<Regex> = OnceLock::new();
    static DEC: OnceLock<Regex> = OnceLock::new();
    let s = re(&HEX, "&#x([0-9a-fA-F]+);").replace_all(s, |c: &regex_lite::Captures<'_>| {
        u32::from_str_radix(&c[1], 16).ok().and_then(char::from_u32).map_or_else(|| c[0].to_string(), String::from)
    });
    let s = re(&DEC, "&#([0-9]+);").replace_all(&s, |c: &regex_lite::Captures<'_>| {
        c[1].parse::<u32>().ok().and_then(char::from_u32).map_or_else(|| c[0].to_string(), String::from)
    });
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

fn text_of(xml: &str) -> String {
    static T: OnceLock<Regex> = OnceLock::new();
    let r = re(&T, r"<t(?:\s[^>]*)?>([\s\S]*?)</t>|<t(?:\s[^>]*)?/>");
    let mut out = String::new();
    for c in r.captures_iter(xml) {
        if let Some(m) = c.get(1).filter(|m| !m.as_str().is_empty()) {
            out.push_str(&decode_xml(m.as_str()));
        }
    }
    out
}

/// `attr(tag, name)`: `\s<name>\s*=\s*(["'])(.*?)\1` ohne Rückbezug.
fn attr(tag: &str, name: &str) -> Option<String> {
    let b = tag.as_bytes();
    let mut from = 0;
    while let Some(off) = tag[from..].find(name) {
        let i = from + off;
        from = i + 1;
        if i == 0 || !(b[i - 1] as char).is_whitespace() {
            continue;
        }
        let mut j = i + name.len();
        while j < b.len() && (b[j] as char).is_whitespace() {
            j += 1;
        }
        if b.get(j) != Some(&b'=') {
            continue;
        }
        j += 1;
        while j < b.len() && (b[j] as char).is_whitespace() {
            j += 1;
        }
        let Some(&q) = b.get(j).filter(|q| **q == b'"' || **q == b'\'') else { continue };
        // (.*?) ohne Zeilenumbruch bis zum gleichen Anführungszeichen
        let rest = &tag[j + 1..];
        if let Some(end) = rest.find(char::from(q))
            && !rest[..end].contains('\n')
        {
            return Some(decode_xml(&rest[..end]));
        }
    }
    None
}

fn col_index(r: Option<&str>) -> Option<usize> {
    let s = r?;
    let letters: String = s.chars().take_while(char::is_ascii_uppercase).collect();
    if letters.is_empty() {
        return None;
    }
    let mut n: usize = 0;
    for ch in letters.bytes() {
        n = n.saturating_mul(26).saturating_add(usize::from(ch - 64));
    }
    Some(n - 1)
}

fn first_sheet_path(entries: &[(String, Vec<u8>)]) -> TpResult<String> {
    let get = |k: &str| entries.iter().find(|(n, _)| n == k).map(|(_, v)| String::from_utf8_lossy(v).into_owned()).unwrap_or_default();
    let has = |k: &str| entries.iter().any(|(n, _)| n == k);
    let wb = get("xl/workbook.xml");
    let rels = get("xl/_rels/workbook.xml.rels");
    static SHEET: OnceLock<Regex> = OnceLock::new();
    static REL: OnceLock<Regex> = OnceLock::new();
    let sheet_tag = re(&SHEET, r"<sheet\b[^>]*>").find(&wb).map(|m| m.as_str().to_string());
    let rid = sheet_tag.and_then(|t| attr(&t, "r:id").or_else(|| attr(&t, "id")));
    if let Some(rid) = rid.filter(|r| !r.is_empty()) {
        for rel in re(&REL, r"<Relationship\b[^>]*>").find_iter(&rels) {
            if attr(rel.as_str(), "Id").as_deref() != Some(rid.as_str()) {
                continue;
            }
            let target = attr(rel.as_str(), "Target").unwrap_or_default();
            let resolved = match target.strip_prefix('/') {
                Some(t) => t.to_string(),
                None => format!("xl/{target}"),
            };
            if has(&resolved) {
                return Ok(resolved);
            }
        }
    }
    if has("xl/worksheets/sheet1.xml") {
        return Ok("xl/worksheets/sheet1.xml".into());
    }
    entries
        .iter()
        .map(|(n, _)| n)
        .find(|k| k.strip_prefix("xl/worksheets/").is_some_and(|r| r.ends_with(".xml") && r.len() > 4 && !r[..r.len() - 4].contains('/')))
        .cloned()
        .ok_or_else(|| fail("kein Arbeitsblatt"))
}

/// `readXlsxRows(buf)`: erstes Arbeitsblatt als Zeilen (Lücken = null).
pub fn read_xlsx_rows(buf: &[u8], max_entry_bytes: usize) -> TpResult<Vec<Vec<Value>>> {
    let entries = read_zip_entries(buf, max_entry_bytes)?;
    let get = |k: &str| entries.iter().find(|(n, _)| n == k).map(|(_, v)| String::from_utf8_lossy(v).into_owned());
    let shared_xml = get("xl/sharedStrings.xml").unwrap_or_default();
    static SI: OnceLock<Regex> = OnceLock::new();
    static ROW: OnceLock<Regex> = OnceLock::new();
    static CELL: OnceLock<Regex> = OnceLock::new();
    static V: OnceLock<Regex> = OnceLock::new();
    static IS: OnceLock<Regex> = OnceLock::new();
    let shared: Vec<String> = re(&SI, r"<si\b[^>]*>([\s\S]*?)</si>").captures_iter(&shared_xml).map(|c| text_of(&c[1])).collect();
    let sheet = get(&first_sheet_path(&entries)?).unwrap_or_default();
    let mut rows: Vec<Option<Vec<Value>>> = Vec::new();
    let mut next_row: Option<usize> = Some(0);
    let mut allocated = 0usize;
    for rm in re(&ROW, r"<row\b([^>]*)>([\s\S]*?)</row>|<row\b([^>]*)/>").captures_iter(&sheet) {
        let a = rm.get(1).or_else(|| rm.get(3)).map_or("", |m| m.as_str());
        let r_attr = attr(&format!("<row{a}>"), "r").filter(|r| !r.is_empty());
        let row_idx: Option<usize> = match r_attr {
            Some(r) => {
                let n = crate::js::string_to_number(&r) - 1.0;
                (n >= 0.0 && n.fract() == 0.0 && (n as usize) < MAX_ROWS).then_some(n as usize)
            }
            None => next_row,
        };
        next_row = row_idx.map(|r| r + 1);
        let mut cells: Vec<Option<Value>> = Vec::new();
        let mut next_col = 0usize;
        let inner_row = rm.get(2).map_or("", |m| m.as_str());
        for cm in re(&CELL, r"<c\b([^>]*?)(?:/>|>([\s\S]*?)</c>)").captures_iter(inner_row) {
            let tag = format!("<c{}>", &cm[1]);
            let col = col_index(attr(&tag, "r").as_deref()).unwrap_or(next_col);
            next_col = col + 1;
            if col >= MAX_COLS {
                continue;
            }
            let inner = cm.get(2).map_or("", |m| m.as_str());
            let ty = attr(&tag, "t");
            let v = re(&V, r"<v>([\s\S]*?)</v>").captures(inner).map(|c| c[1].to_string());
            let value = match ty.as_deref() {
                Some("s") => v.and_then(|v| {
                    let n = crate::js::string_to_number(&v);
                    (n >= 0.0 && n.fract() == 0.0).then(|| shared.get(n as usize).cloned()).flatten().map(Value::from)
                }),
                Some("inlineStr") => Some(Value::from(text_of(
                    &re(&IS, r"<is>([\s\S]*?)</is>").captures(inner).map(|c| c[1].to_string()).unwrap_or_default(),
                ))),
                Some("str") | Some("e") => v.map(|v| Value::from(decode_xml(&v))),
                Some("b") => v.map(|v| Value::Bool(v.trim() == "1")),
                _ => match v {
                    Some(v) if !v.trim().is_empty() => {
                        let n = crate::js::string_to_number(&v);
                        Some(if n.is_finite() { crate::js::jnum(n) } else { Value::from(decode_xml(&v)) })
                    }
                    _ => None,
                },
            };
            if cells.len() <= col {
                allocated = allocated.saturating_add(col + 1 - cells.len());
                if allocated > MAX_CELLS {
                    return Err(fail("Tabelle zu groß"));
                }
                cells.resize(col + 1, None);
            }
            cells[col] = Some(value.unwrap_or(Value::Null));
        }
        let cells: Vec<Value> = cells.into_iter().map(|c| c.unwrap_or(Value::Null)).collect();
        if let Some(i) = row_idx {
            if rows.len() <= i {
                allocated = allocated.saturating_add(i + 1 - rows.len());
                if allocated > MAX_CELLS {
                    return Err(fail("Tabelle zu groß"));
                }
                rows.resize(i + 1, None);
            }
            rows[i] = Some(cells);
        }
    }
    Ok(rows.into_iter().map(Option::unwrap_or_default).collect())
}

#[cfg(test)]
mod grenzen_tests {
    /// Ein ZIP mit einem unkomprimierten Eintrag (von Hand gebaut).
    fn zip_mit(name: &str, data: &[u8]) -> Vec<u8> {
        let crc = crc32fast::hash(data);
        let mut z = Vec::new();
        let u16b = |v: u16| v.to_le_bytes();
        let u32b = |v: u32| v.to_le_bytes();
        z.extend(u32b(0x0403_4b50));
        z.extend([20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend(u32b(crc));
        z.extend(u32b(data.len() as u32));
        z.extend(u32b(data.len() as u32));
        z.extend(u16b(name.len() as u16));
        z.extend(u16b(0));
        z.extend(name.as_bytes());
        z.extend(data);
        let cd = z.len();
        z.extend(u32b(0x0201_4b50));
        z.extend([20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend(u32b(crc));
        z.extend(u32b(data.len() as u32));
        z.extend(u32b(data.len() as u32));
        z.extend(u16b(name.len() as u16));
        z.extend([0; 12]);
        z.extend(u32b(0));
        z.extend(name.as_bytes());
        let cd_len = z.len() - cd;
        z.extend(u32b(0x0605_4b50));
        z.extend([0; 4]);
        z.extend(u16b(1));
        z.extend(u16b(1));
        z.extend(u32b(cd_len as u32));
        z.extend(u32b(cd as u32));
        z.extend([0; 2]);
        z
    }

    /// Befund 16 P1: je Zeile eine Zelle ganz rechts legt nicht Millionen Zellen an.
    #[test]
    fn zellbudget_begrenzt_den_speicher() {
        let mut sheet = String::from("<sheetData>");
        for r in 1..=400 {
            sheet.push_str(&format!("<row r=\"{r}\"><c r=\"XFD{r}\"><v>1</v></c></row>"));
        }
        sheet.push_str("</sheetData>");
        let xlsx = zip_mit("xl/worksheets/sheet1.xml", sheet.as_bytes());
        assert!(super::read_xlsx_rows(&xlsx, 10_000_000).is_err(), "400 Zeilen x 16384 Spalten sind zu groß");
        let klein = zip_mit("xl/worksheets/sheet1.xml", b"<sheetData><row r=\"1\"><c r=\"B1\"><v>2</v></c></row></sheetData>");
        assert_eq!(super::read_xlsx_rows(&klein, 10_000_000).expect("kleine Tabelle")[0].len(), 2);
    }
}
